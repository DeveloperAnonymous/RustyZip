use std::ops::Range;

use crate::bytes::common_length;
use crate::copies::{expected_byte, longest_recent};
use crate::length::{LONGEST_MATCH, SHORTEST_MATCH};
use crate::model::{Model, Recent, Step};
use crate::parser::Parser;
use crate::repeats::UpcomingRepeats;
use crate::section::Section;
use crate::stretch::Stretch;
use crate::trees::{HASHED_BYTES, Match, hash_at};

const NO_PLACE: u32 = 0;
/// How much of the history is searched for matches as well.
const HISTORY: usize = 1 << 20;
const SMALLEST_TABLE_BITS: u32 = 12;
const LARGEST_TABLE_BITS: u32 = 18;
const GOOD_LENGTH: usize = 48;
const SHORTEST_USEFUL_REPEAT: u32 = 16;
/// A distance this many times larger costs about one more byte of match to make up for.
const FARTHER_BY: u32 = 7;
const FAR: u32 = 1 << 9;
const VERY_FAR: u32 = 1 << 15;

/// Takes the first good match it meets, looking just one byte ahead for a better one.
pub(crate) struct QuickParser<'a> {
    data: &'a [u8],
    stretches: std::slice::Iter<'a, Stretch>,
    limit: usize,
    chains: Chains<'a>,
    repeats: UpcomingRepeats<'a>,
    ahead: Option<(usize, Option<Match>)>,
    step: [Step; 1],
}

impl<'a> QuickParser<'a> {
    pub fn new(section: &'a Section, stretches: &'a [Stretch], (reach, depth): (usize, u32)) -> Self {
        let data = section.window();
        let range = section.site.range.clone();

        Self {
            data,
            stretches: stretches.iter(),
            limit: range.start,
            chains: Chains::new(data, range.start.saturating_sub(HISTORY)..range.end, (reach, depth)),
            repeats: UpcomingRepeats::new(&section.repeats),
            ahead: None,
            step: [Step::Literal],
        }
    }

    fn choose(&mut self, model: &Model, position: usize) -> Step {
        let room = (self.limit - position).min(LONGEST_MATCH);

        let repeat = longest_recent(self.data, model.recent, (position, room));
        if repeat.1 >= GOOD_LENGTH {
            return Step::Repeat { index: repeat.0, length: repeat.1 };
        }

        let found = self.find(position, room);
        if repeat.1 >= SHORTEST_MATCH && found.is_none_or(|found| is_repeat_better(repeat.1, found)) {
            return Step::Repeat { index: repeat.0, length: repeat.1 };
        }

        let Some(found) = found.filter(|found| !self.is_better_next(model.recent, (position + 1, *found))) else {
            return self.single_byte(model, position);
        };

        Step::Match { distance: found.distance, length: found.length as usize }
    }

    fn single_byte(&self, model: &Model, position: usize) -> Step {
        let continues = expected_byte(self.data, position, model.recent) == Some(self.data[position]);

        if continues && model.state.follows_literal() { Step::ShortRepeat } else { Step::Literal }
    }

    /// Whether waiting one byte gives a match that makes up for it.
    fn is_better_next(&mut self, recent: Recent, (position, found): (usize, Match)) -> bool {
        let length = found.length as usize;

        let room = self.limit.saturating_sub(position).min(LONGEST_MATCH);
        if length >= GOOD_LENGTH || room < SHORTEST_MATCH {
            return false;
        }

        let next = self.find(position, room);
        self.ahead = Some((position, next));

        next.is_some_and(|next| is_worth_waiting_for(next, found))
            || longest_recent(self.data, recent, (position, room)).1 >= (length - 1).max(SHORTEST_MATCH)
    }

    fn find(&mut self, position: usize, room: usize) -> Option<Match> {
        if let Some((_, found)) = self.ahead.take_if(|ahead| ahead.0 == position) {
            return found;
        }

        let found = self.chains.longest(position, room);
        let repeat = self.repeats.at(position, room).filter(|repeat| repeat.length >= SHORTEST_USEFUL_REPEAT);

        match (found, repeat) {
            (Some(found), Some(repeat)) if found.length >= repeat.length => Some(found),
            (found, repeat) => repeat.or(found),
        }
    }

    fn enter_stretch(&mut self, position: usize) {
        while position >= self.limit {
            let stretch = self.stretches.next().expect("every position of a section is in some stretch");
            self.limit = stretch.range.end;
        }
    }
}

fn is_repeat_better(length: usize, found: Match) -> bool {
    let slack = match found.distance {
        VERY_FAR.. => 3,
        FAR.. => 2,
        _ => 1,
    };

    length + slack >= found.length as usize
}

/// Whether `farther` is so much farther than `nearer` that its distance costs clearly more.
fn is_much_farther(nearer: u32, farther: u32) -> bool {
    farther >> FARTHER_BY > nearer
}

fn is_worth_waiting_for(next: Match, found: Match) -> bool {
    (next.length >= found.length && next.distance < found.distance)
        || (next.length == found.length + 1 && !is_much_farther(found.distance, next.distance))
        || next.length > found.length + 1
        || (next.length + 1 >= found.length && found.length > 3 && is_much_farther(next.distance, found.distance))
}

impl Parser for QuickParser<'_> {
    fn plan(&mut self, model: &Model, position: usize) -> &[Step] {
        self.enter_stretch(position);
        self.step = [self.choose(model, position)];

        &self.step
    }

    fn planned(&self) -> &[Step] {
        &self.step
    }

    fn note_taken(&mut self, _step: Step) {}

    fn forget_prices(&mut self) {}
}

/// Links every position to the last one with the same hash of four bytes.
struct Chains<'a> {
    data: &'a [u8],
    origin: usize,
    newest: Vec<u32>,
    table_bits: u32,
    /// Empty when only the newest position of each hash is ever tried.
    previous: Vec<u32>,
    next: usize,
    reach: usize,
    depth: u32,
}

impl<'a> Chains<'a> {
    fn new(data: &'a [u8], range: Range<usize>, (reach, depth): (usize, u32)) -> Self {
        let table_bits = range.len().max(1).ilog2().clamp(SMALLEST_TABLE_BITS, LARGEST_TABLE_BITS);
        let link_count = if depth > 1 { range.len() } else { 0 };

        Self {
            data,
            origin: range.start,
            newest: vec![NO_PLACE; 1 << table_bits],
            table_bits,
            previous: vec![NO_PLACE; link_count],
            next: range.start,
            reach,
            depth,
        }
    }

    fn longest(&mut self, position: usize, room: usize) -> Option<Match> {
        if room < HASHED_BYTES {
            return None;
        }

        self.add_before(position);
        let mut place = self.add(position);
        let mut longest: Option<Match> = None;

        for _ in 0..self.depth {
            if place == NO_PLACE {
                break;
            }

            let distance = position - (self.origin + place as usize - 1);
            if distance > self.reach {
                break;
            }

            let length = self.length_beyond(longest, (position, distance), room);
            if length >= HASHED_BYTES && longest.is_none_or(|longest| length > longest.length as usize) {
                longest = Some(Match { length: length as u32, distance: distance as u32 });
            }

            if length == room || self.previous.is_empty() {
                break;
            }

            place = self.previous[place as usize - 1];
        }

        longest
    }

    /// The length of a match, or 0 if it is no longer than the best one so far.
    #[inline(always)]
    fn length_beyond(&self, longest: Option<Match>, (position, distance): (usize, usize), room: usize) -> usize {
        let earlier = position - distance;

        let deciding = longest.map_or(0, |longest| longest.length as usize).min(room - 1);
        if self.data[earlier + deciding] != self.data[position + deciding] {
            return 0;
        }

        common_length(self.data, (earlier, position), 0..room)
    }

    /// Adds the positions that were stepped over.
    fn add_before(&mut self, position: usize) {
        for skipped in self.next..position {
            if skipped + HASHED_BYTES <= self.data.len() {
                self.add(skipped);
            }
        }
    }

    #[inline(always)]
    fn add(&mut self, position: usize) -> u32 {
        let slot = (hash_at(self.data, position) >> (u32::BITS - self.table_bits)) as usize;
        let place = (position - self.origin + 1) as u32;
        let last = std::mem::replace(&mut self.newest[slot], place);

        if let Some(link) = self.previous.get_mut(position - self.origin) {
            *link = last;
        }

        self.next = position + 1;

        last
    }
}
