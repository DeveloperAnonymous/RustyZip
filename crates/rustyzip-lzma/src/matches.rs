use std::ops::Range;

use crate::bytes::{common_length, load_u32, prefetch};
use crate::length::{LONGEST_MATCH, SHORTEST_MATCH};
use crate::repeats::UpcomingRepeats;
use crate::section::Section;
use crate::stretch::Stretch;
use crate::trees::{HASHED_BYTES, Match};

const PAIR_TABLE_BITS: u32 = 10;
const TRIPLE_TABLE_BITS: u32 = 16;
const PAIR_BYTES: u32 = 0xFFFF;
const TRIPLE_BYTES: u32 = 0xFF_FFFF;
const HASH_FACTOR: u32 = 0x9E37_79B1;
const BLOCK_SIZE: usize = 1 << 13;
/// How much of the history is searched for pairs and triples before a section starts.
const SHORT_HISTORY: usize = 1 << 16;
const SHORTEST_USEFUL_REPEAT: usize = 8;
/// How many positions ahead matches are fetched from memory. Each share keeps its own, so they
/// come from many places at once.
const MATCHES_AHEAD: usize = 24;
/// And how many positions ahead the bytes that follow the matches at their sources.
const SOURCES_AHEAD: usize = 12;

/// All matches of a section, one position at a time: nearby pairs and triples, the matches
/// from the trees, and the far repeats.
pub(crate) struct MatchSource<'a> {
    section: &'a Section,
    window: &'a [u8],
    stretches: std::slice::Iter<'a, Stretch>,
    limit: usize,
    repeats: UpcomingRepeats<'a>,
    short: ShortStrings,
    matches: Vec<Match>,
}

impl<'a> MatchSource<'a> {
    pub fn new(section: &'a Section, reach: usize) -> Self {
        let window = section.window();
        let start = section.site.range.start;
        let mut short = ShortStrings::new(reach);
        short.learn(window, start.saturating_sub(SHORT_HISTORY)..start);

        Self {
            section,
            window,
            stretches: section.stretches().iter(),
            limit: start,
            repeats: UpcomingRepeats::new(&section.repeats),
            short,
            matches: Vec::new(),
        }
    }

    pub fn window(&self) -> &'a [u8] {
        self.window
    }

    /// The end of the stretch that `position` belongs to; no match reaches past it.
    #[inline(always)]
    pub fn limit(&mut self, position: usize) -> usize {
        while position >= self.limit {
            let stretch = self.stretches.next().expect("every position of a section is in some stretch");
            self.limit = stretch.range.end;
            self.short.skip_to(stretch.range.start);
        }

        self.limit
    }

    /// The matches at `position`, each longer and farther than the one before.
    #[inline]
    pub fn at(&mut self, position: usize) -> &[Match] {
        let room = (self.limit(position) - position).min(LONGEST_MATCH);
        self.matches.clear();

        if room >= SHORTEST_MATCH {
            self.add_short(position, room);
            self.add_from_trees(position, room);
            self.add_repeat(position, room);
        }

        &self.matches
    }

    /// What `at` last returned.
    #[inline(always)]
    pub fn current(&self) -> &[Match] {
        &self.matches
    }

    #[inline(always)]
    fn longest(&self) -> usize {
        self.matches.last().map_or(SHORTEST_MATCH - 1, |last| last.length as usize)
    }

    #[inline(always)]
    fn add_short(&mut self, position: usize, room: usize) {
        let [pair, triple] = self.short.at(self.window, position, self.limit);
        self.add_if_longer(position, pair, room);

        if triple != pair && self.longest() < HASHED_BYTES {
            self.add_if_longer(position, triple, room);
        }
    }

    #[inline(always)]
    fn add_if_longer(&mut self, position: usize, distance: u32, room: usize) {
        if distance == 0 {
            return;
        }

        let length = common_length(self.window, (position - distance as usize, position), 0..room);
        if length > self.longest() {
            self.matches.push(Match { length: length as u32, distance });
        }
    }

    /// Gets the bytes that follow the matches at `position` where they came from. The parser looks at
    /// them to see whether the same distance fits again.
    #[inline(always)]
    fn fetch_sources(&self, position: usize) {
        let Some((found, first)) = self.section.matches_at(position) else {
            return;
        };

        for Match { length, distance } in found.from(first) {
            prefetch(self.window, position + length as usize - distance as usize);
        }
    }

    /// The trees know nothing of where stretches end, so their matches may have to be cut.
    #[inline(always)]
    fn add_from_trees(&mut self, position: usize, room: usize) {
        if let Some((found, first)) = self.section.matches_at(position + MATCHES_AHEAD) {
            found.prefetch(first);
        }

        self.fetch_sources(position + SOURCES_AHEAD);

        let Some((found, first)) = self.section.matches_at(position) else {
            return;
        };

        let mut longest = self.longest();

        for Match { length, distance } in found.from(first) {
            let length = (length as usize).min(room);
            if length > longest {
                longest = length;
                self.matches.push(Match { length: length as u32, distance });
            }
        }
    }

    #[inline(always)]
    fn add_repeat(&mut self, position: usize, room: usize) {
        let shortest = SHORTEST_USEFUL_REPEAT.max(self.longest() + 1);

        if let Some(found) = self.repeats.at(position, room).filter(|found| found.length as usize >= shortest) {
            self.matches.push(found);
        }
    }
}

/// The newest place of every pair and triple of bytes, too short for the trees to index.
struct ShortStrings {
    pairs: Vec<u32>,
    triples: Vec<u32>,
    reach: u32,
    /// The positions that `distances` is about.
    block: Range<usize>,
    distances: Vec<[u32; 2]>,
}

impl ShortStrings {
    fn new(reach: usize) -> Self {
        Self {
            pairs: vec![0; 1 << PAIR_TABLE_BITS],
            triples: vec![0; 1 << TRIPLE_TABLE_BITS],
            reach: u32::try_from(reach).unwrap_or(u32::MAX),
            block: 0..0,
            distances: Vec::with_capacity(BLOCK_SIZE),
        }
    }

    fn learn(&mut self, window: &[u8], history: Range<usize>) {
        self.skip_to(history.start);

        while self.block.end < history.end {
            self.load_next_block(window, history.end);
        }
    }

    fn skip_to(&mut self, position: usize) {
        self.block = position..position;
    }

    /// How far back the pair and the triple at `position` came last, or 0.
    #[inline(always)]
    fn at(&mut self, window: &[u8], position: usize, limit: usize) -> [u32; 2] {
        while position >= self.block.end {
            self.load_next_block(window, limit);
        }

        self.distances[position - self.block.start]
    }

    fn load_next_block(&mut self, window: &[u8], limit: usize) {
        self.block = self.block.end..limit.min(self.block.end + BLOCK_SIZE);
        self.distances.clear();

        for position in self.block.clone() {
            if position + HASHED_BYTES > window.len() {
                self.distances.push([0, 0]);
                continue;
            }

            let word = load_u32(window, position);
            let place = position as u32 + 1;
            let pair = &mut self.pairs[table_index(word & PAIR_BYTES, PAIR_TABLE_BITS)];
            let triple = &mut self.triples[table_index(word & TRIPLE_BYTES, TRIPLE_TABLE_BITS)];
            self.distances.push([distance_since(pair, place, self.reach), distance_since(triple, place, self.reach)]);
        }
    }
}

#[inline(always)]
fn table_index(bytes: u32, bits: u32) -> usize {
    (bytes.wrapping_mul(HASH_FACTOR) >> (u32::BITS - bits)) as usize
}

#[inline(always)]
fn distance_since(newest: &mut u32, place: u32, reach: u32) -> u32 {
    let last = std::mem::replace(newest, place);
    let distance = place - last;

    if last == 0 || distance > reach { 0 } else { distance }
}
