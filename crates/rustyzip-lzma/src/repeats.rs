use std::ops::Range;

use crate::bytes::{common_length, prefetch};
use crate::trees::Match;

/// A long run of bytes that also occurs `distance` bytes earlier.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Repeat {
    pub start: usize,
    pub length: usize,
    pub distance: usize,
}

impl Repeat {
    pub fn end(&self) -> usize {
        self.start + self.length
    }

    /// The part of the repeat inside `start..end`, if any.
    pub fn within(&self, start: usize, end: usize) -> Option<Repeat> {
        let from = self.start.max(start);
        let to = self.end().min(end);

        (from < to).then(|| Repeat { start: from, length: to - from, distance: self.distance })
    }
}

/// The repeats of a section, for a parser that goes through it from start to end.
pub(crate) struct UpcomingRepeats<'a>(&'a [Repeat]);

impl<'a> UpcomingRepeats<'a> {
    pub fn new(repeats: &'a [Repeat]) -> Self {
        Self(repeats)
    }

    /// What is left of the repeat around `position`, but no more than `room` bytes.
    #[inline(always)]
    pub fn at(&mut self, position: usize, room: usize) -> Option<Match> {
        while self.0.first().is_some_and(|repeat| repeat.end() <= position) {
            self.0 = &self.0[1..];
        }

        let repeat = self.0.first().filter(|repeat| repeat.start <= position)?;
        let length = (repeat.end() - position).min(room);

        Some(Match { length: length as u32, distance: repeat.distance as u32 })
    }
}

/// How finely far repeats are searched for.
#[derive(Clone, Copy, Debug)]
pub struct RepeatSearch {
    /// Only repeats of at least this many bytes count, at most 64.
    pub shortest: usize,
    /// One position in `1 << sparsity` is remembered.
    pub sparsity: u32,
}

const WAYS: usize = 4;
const HASH_WINDOW: usize = 64;
const HASH_FACTOR: u64 = 0x9E37_79B9_7F4A_7C15;
/// Anchors are collected in pieces of this size, by several threads at once.
const PIECE: usize = 1 << 22;
const ENTRIES_AHEAD: usize = 8;
const SMALLEST_TABLE_BITS: u32 = 8;
const LARGEST_TABLE_BITS: u32 = 26;

/// A remembered position, told apart from others in its bucket by a second hash. Positions wrap
/// around at 4 GiB; a stale one is caught when its bytes are compared.
#[derive(Clone, Copy, Default)]
struct Entry {
    check: u32,
    position: u32,
}

/// Finds repeats at any distance in one quick pass. Which positions it remembers depends only
/// on the bytes before them, so both copies of a run remember the same ones.
pub(crate) struct RepeatFinder {
    search: RepeatSearch,
    /// How far back a repeat may lie.
    reach: usize,
    buckets: Vec<[Entry; WAYS]>,
    threads: usize,
}

#[derive(Clone, Copy)]
struct Anchor {
    position: usize,
    key: u64,
}

impl Anchor {
    fn bucket(self, count: usize) -> usize {
        (self.key >> (u64::BITS - count.ilog2())) as usize
    }
}

impl RepeatFinder {
    /// `window` is the most data one search will look at; it decides how much to remember.
    pub fn new(search: RepeatSearch, (reach, window): (usize, usize), threads: usize) -> Self {
        let buckets = vec![[Entry::default(); WAYS]; bucket_count(search, reach.min(window))];

        Self { search, reach, buckets, threads }
    }

    /// The size of what `new` allocates.
    pub fn memory(search: RepeatSearch, (reach, window): (usize, usize)) -> usize {
        bucket_count(search, reach.min(window)) * size_of::<[Entry; WAYS]>()
    }

    /// Finds the repeats in `data[from..]`, in order and without overlaps. `offset` is where
    /// `data` starts among all data; every call must continue where the last one ended.
    pub fn find(&mut self, data: &[u8], from: usize, offset: u64) -> Vec<Repeat> {
        let mut repeats = Vec::new();
        let mut taken = from;

        for start in (from..data.len()).step_by(self.threads * PIECE) {
            let round = start..data.len().min(start + self.threads * PIECE);
            for anchors in collect_in_parallel(data, round, self.search) {
                taken = self.follow(data, (&anchors, taken), (offset, &mut repeats));
            }
        }

        repeats
    }

    /// Looks up and then remembers each anchor. `taken` is where the last repeat ended.
    fn follow(
        &mut self,
        data: &[u8],
        (anchors, taken): (&[Anchor], usize),
        (offset, repeats): (u64, &mut Vec<Repeat>),
    ) -> usize {
        let mut taken = taken;

        for (index, anchor) in anchors.iter().enumerate() {
            if let Some(later) = anchors.get(index + ENTRIES_AHEAD) {
                prefetch(&self.buckets, later.bucket(self.buckets.len()));
            }

            if anchor.position >= taken
                && let Some(repeat) = self.longest_repeat(data, (*anchor, taken), offset)
            {
                taken = repeat.end();
                repeats.push(repeat);
            }

            self.remember(*anchor, offset);
        }

        taken
    }

    fn longest_repeat(&self, data: &[u8], (anchor, taken): (Anchor, usize), offset: u64) -> Option<Repeat> {
        let position = anchor.position;
        let bucket = &self.buckets[anchor.bucket(self.buckets.len())];
        let most_distant = self.reach.min(position);

        bucket
            .iter()
            .filter(|entry| entry.check == anchor.key as u32)
            .map(|entry| (wrapped(offset, position).wrapping_sub(entry.position)) as usize)
            .filter(|distance| (1..=most_distant).contains(distance))
            .map(|distance| repeat_around(data, (position, distance), taken))
            .filter(|repeat| repeat.length >= self.search.shortest)
            .max_by_key(|repeat| repeat.length)
    }

    fn remember(&mut self, anchor: Anchor, offset: u64) {
        let index = anchor.bucket(self.buckets.len());
        let bucket = &mut self.buckets[index];
        bucket.copy_within(0..WAYS - 1, 1);
        bucket[0] = Entry { check: anchor.key as u32, position: wrapped(offset, anchor.position) };
    }
}

fn bucket_count(search: RepeatSearch, searched: usize) -> usize {
    let remembered = searched >> search.sparsity;
    let bits = (2 * remembered / WAYS).max(1).ilog2().clamp(SMALLEST_TABLE_BITS, LARGEST_TABLE_BITS);

    1 << bits
}

fn collect_in_parallel(data: &[u8], range: Range<usize>, search: RepeatSearch) -> Vec<Vec<Anchor>> {
    if range.len() <= PIECE {
        return vec![collect_anchors(data, range, search)];
    }

    std::thread::scope(|scope| {
        let pieces = range.clone().step_by(PIECE).map(|start| start..range.end.min(start + PIECE));
        let running: Vec<_> = pieces.map(|piece| scope.spawn(move || collect_anchors(data, piece, search))).collect();

        running.into_iter().map(|thread| thread.join().expect("collecting anchors never panics")).collect()
    })
}

/// Lists the positions to remember: those where a rolling hash of the bytes before is rare.
fn collect_anchors(data: &[u8], range: Range<usize>, search: RepeatSearch) -> Vec<Anchor> {
    let RepeatSearch { shortest, sparsity } = search;
    // Bit `n` of the hash depends on the last `n + 1` bytes, so these look `shortest` back.
    let mask = ((1u64 << sparsity) - 1) << (shortest as u32 - sparsity);
    let roll = |hash: u64, byte: &u8| (hash << 1).wrapping_add(GEAR[usize::from(*byte)]);
    let mut hash = data[range.start.saturating_sub(HASH_WINDOW)..range.start].iter().fold(0, roll);
    let mut anchors = Vec::with_capacity((range.len() >> sparsity) * 5 / 4);

    for (index, byte) in data[range.clone()].iter().enumerate() {
        hash = roll(hash, byte);

        if hash & mask == 0 {
            anchors.push(Anchor { position: range.start + index + 1, key: 0 });
        }
    }

    anchors.retain(|anchor| anchor.position >= shortest);

    for anchor in &mut anchors {
        anchor.key = hash_bytes(&data[anchor.position - shortest..anchor.position]);
    }

    anchors
}

fn wrapped(offset: u64, position: usize) -> u32 {
    (offset + position as u64) as u32
}

/// The whole run of equal bytes around `position`, going back no further than `taken`.
fn repeat_around(data: &[u8], (position, distance): (usize, usize), taken: usize) -> Repeat {
    let forward = common_length(data, (position - distance, position), 0..data.len() - position);
    let most_backward = (position - taken).min(position - distance);
    let backward =
        (0..most_backward).take_while(|back| data[position - back - 1] == data[position - distance - back - 1]).count();

    Repeat { start: position - backward, length: backward + forward, distance }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let hash = bytes.chunks(size_of::<u64>()).fold(bytes.len() as u64, |hash, chunk| {
        let mut word = [0; size_of::<u64>()];
        word[..chunk.len()].copy_from_slice(chunk);

        (hash.rotate_left(29) ^ u64::from_le_bytes(word)).wrapping_mul(HASH_FACTOR)
    });

    (hash ^ (hash >> 32)).wrapping_mul(HASH_FACTOR)
}

/// A random number for every byte value. In the rolling hash each byte moves up one bit per
/// step, and is gone after 64.
static GEAR: [u64; 256] = build_gear();

const fn build_gear() -> [u64; 256] {
    let mut gear = [0; 256];
    let mut state = HASH_FACTOR;

    let mut index = 0;
    while index < gear.len() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        gear[index] = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        index += 1;
    }

    gear
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: RepeatSearch = RepeatSearch { shortest: 32, sparsity: 4 };
    const REACH: usize = 1 << 20;

    fn noise(len: usize, seed: u64) -> Vec<u8> {
        let mut state = seed | 1;

        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn finds_a_far_copy_whole() {
        let mut data = noise(200_000, 1);
        let copy = data[5_000..9_000].to_vec();
        data.extend(&copy);
        data.extend(noise(1_000, 2));
        let repeats = RepeatFinder::new(SEARCH, (REACH, data.len()), 2).find(&data, 0, 0);

        assert_eq!(repeats, [Repeat { start: 200_000, length: 4_000, distance: 195_000 }]);
    }

    #[test]
    fn pieces_searched_side_by_side_miss_nothing() {
        let mut data = noise(2 * PIECE + 100_000, 1);
        let copy = data[PIECE - 5_000..PIECE + 5_000].to_vec();
        data[2 * PIECE - 3_000..2 * PIECE + 7_000].copy_from_slice(&copy);
        let repeats = RepeatFinder::new(SEARCH, (data.len(), data.len()), 3).find(&data, 0, 0);

        assert_eq!(repeats, [Repeat { start: 2 * PIECE - 3_000, length: 10_000, distance: PIECE + 2_000 }]);
    }

    #[test]
    fn respects_its_reach() {
        let mut data = noise(200_000, 1);
        let copy = data[5_000..9_000].to_vec();
        data.extend(&copy);

        assert_eq!(RepeatFinder::new(SEARCH, (100_000, data.len()), 2).find(&data, 0, 0), []);
    }

    #[test]
    fn continues_across_windows() {
        let first = noise(100_000, 1);
        let mut second = first[40_000..].to_vec();
        second.extend(&first[50_000..60_000]);
        let mut finder = RepeatFinder::new(SEARCH, (REACH, REACH), 2);
        assert_eq!(finder.find(&first, 0, 0), []);

        let repeats = finder.find(&second, 60_000, 40_000);
        assert_eq!(repeats, [Repeat { start: 60_000, length: 10_000, distance: 50_000 }]);
    }
}
