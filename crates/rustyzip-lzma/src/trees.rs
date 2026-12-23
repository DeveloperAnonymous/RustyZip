use std::sync::atomic::{AtomicU32, Ordering};

use crate::bytes::{common_length, load_u32, prefetch};

/// An earlier copy of the bytes at some position.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Match {
    pub length: u32,
    pub distance: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SearchLimits {
    /// A match this long is good enough to take at once.
    pub nice_length: usize,
    /// How many earlier strings are compared before giving up on a better one.
    pub depth: u32,
    /// The longest distance a match may have.
    pub reach: usize,
}

/// Strings are indexed by a hash of this many bytes.
pub(crate) const HASHED_BYTES: usize = size_of::<u32>();
const HASH_FACTOR: u32 = 0x9E37_79B1;

#[inline(always)]
pub(crate) fn hash_at(data: &[u8], position: usize) -> u32 {
    load_u32(data, position).wrapping_mul(HASH_FACTOR)
}

/// Runs of one byte are told apart by their length, up to this many bytes.
const LONGEST_RUN: usize = size_of::<u128>();
const AFTER_RUN: usize = size_of::<u16>();
const EVERY_BYTE: u128 = u128::MAX / u8::MAX as u128;
/// Keeps the keys of runs apart from those of other strings.
const RUN_MARK: u32 = 0x5A00_0000;

/// Decides which tree the string at `position` belongs to. All strings that start with the
/// same four bytes share one, except for runs of a single byte. Those would fill a few huge
/// trees, so their length and what follows them counts as well. Strings from the middle of a
/// long run get no tree at all, since nothing there beats going on with the run.
#[inline(always)]
pub(crate) fn tree_key(window: &[u8], position: usize) -> Option<u32> {
    let word = load_u32(window, position);

    let is_run = word == word.rotate_left(u8::BITS);
    if !is_run || position + LONGEST_RUN + AFTER_RUN > window.len() {
        return Some(word.wrapping_mul(HASH_FACTOR));
    }

    run_key(window, position)
}

#[inline]
fn run_key(window: &[u8], position: usize) -> Option<u32> {
    let byte = window[position];
    let bytes = window[position..].first_chunk().expect("the caller made sure that there is room");
    let difference = u128::from_le_bytes(*bytes) ^ (u128::from(byte) * EVERY_BYTE);
    let length = (difference.trailing_zeros() / u8::BITS) as usize;

    let is_inside = position > 0 && window[position - 1] == byte;
    if length == LONGEST_RUN && is_inside {
        return None;
    }

    let after = &window[position + length..][..AFTER_RUN];
    let key = u32::from_le_bytes([byte, length as u8, after[0], after[1]]);

    Some((key ^ RUN_MARK).wrapping_mul(HASH_FACTOR))
}

/// Farther than any match may reach, so a link this far back leads nowhere.
const NOWHERE: u32 = 1 << 31;
/// Nodes are numbered from here, so that a link of 0 leads nowhere from the first ones.
const FIRST_NODE: u32 = NOWHERE;
pub(crate) const SWEEP_INTERVAL: u64 = 1 << 30;

/// The number of the node for a stream position. Numbers wrap around, which is fine as long as
/// only links to recent nodes are followed.
#[inline(always)]
fn node_at(position: u64) -> u32 {
    (position as u32).wrapping_add(FIRST_NODE)
}

/// A link that is out of reach for `node` and all that come within the next gigabyte.
#[inline(always)]
fn nowhere_from(node: u32) -> u32 {
    node.wrapping_sub(NOWHERE)
}

/// Two links for every node: to the strings that sort before its own, and after it. Only the
/// most recent nodes keep their links.
pub(crate) struct Links {
    ring: Vec<AtomicU32>,
    mask: u32,
}

impl Links {
    pub const BYTES_PER_NODE: usize = 2 * size_of::<u32>();

    /// Links for the last `1 << bits` nodes.
    pub fn new(bits: u32) -> Self {
        Self { ring: zeroed_atomics(2 << bits), mask: (1 << bits) - 1 }
    }

    /// Whether there are so many that most of them are not in the cache.
    pub fn outgrow_cache(&self) -> bool {
        const MOST_NODES_IN_CACHE: u32 = 1 << 25;

        self.mask >= MOST_NODES_IN_CACHE
    }

    #[inline(always)]
    fn below(&self, node: u32) -> usize {
        2 * (node & self.mask) as usize
    }

    #[inline(always)]
    fn above(&self, node: u32) -> usize {
        self.below(node) + 1
    }

    /// The node that has `link`, seen from a later one.
    #[inline(always)]
    fn owner(&self, link: usize, later: u32) -> u32 {
        later.wrapping_sub(later.wrapping_sub((link / 2) as u32) & self.mask)
    }

    #[inline(always)]
    fn follow(&self, link: usize) -> u32 {
        self.ring[link].load(Ordering::Relaxed)
    }

    #[inline(always)]
    fn set(&self, link: usize, node: u32) {
        self.ring[link].store(node, Ordering::Relaxed);
    }
}

/// Zeros that take no memory until they are first touched, which matters for gigabytes.
fn zeroed_atomics(count: usize) -> Vec<AtomicU32> {
    let mut plain = std::mem::ManuallyDrop::new(vec![0u32; count]);

    // SAFETY: `AtomicU32` has the size, alignment and valid values of `u32`, and `plain` gives
    // up its allocation.
    unsafe { Vec::from_raw_parts(plain.as_mut_ptr().cast(), plain.len(), plain.capacity()) }
}

/// The newest node of each tree in one share of them: the trees of all strings whose hash
/// starts with the same bits. Shares never touch each other's nodes, so threads can work on
/// different shares of the same data.
pub(crate) struct Roots {
    newest: Vec<u32>,
    /// How far the hash is shifted down to leave the bits that tell trees and shares apart.
    shift: u32,
    swept_at: u64,
}

impl Roots {
    pub const BYTES_PER_TREE: usize = size_of::<u32>();

    /// One of `1 << share_bits` shares, which together have `1 << tree_bits` trees.
    pub fn new(tree_bits: u32, share_bits: u32) -> Self {
        Self { newest: vec![0; 1 << (tree_bits - share_bits)], shift: u32::BITS - tree_bits, swept_at: 0 }
    }

    /// The place of the tree for a string that has one.
    #[inline(always)]
    fn place_at(&self, window: &[u8], position: usize) -> usize {
        let key = tree_key(window, position).unwrap_or_default();

        (key >> self.shift) as usize & (self.newest.len() - 1)
    }

    /// Drops links so old that their numbers would soon look recent again. This has to be called
    /// for every section, with the `position` where it starts.
    pub fn sweep(&mut self, position: u64, reach: usize) {
        if position - self.swept_at < SWEEP_INTERVAL {
            return;
        }

        let node = node_at(position);

        for root in &mut self.newest {
            if node.wrapping_sub(*root) as usize > reach {
                *root = nowhere_from(node);
            }
        }

        self.swept_at = position;
    }
}

/// A position to search from, and the newest node of the tree its string belongs to.
#[derive(Clone, Copy, Default)]
struct Planted {
    position: u32,
    root: u32,
}

/// The matches of one share of the strings. The last match of each position is marked, so one
/// number per position is enough to find them.
#[derive(Default)]
pub(crate) struct Found {
    matches: Vec<PackedMatch>,
}

#[derive(Clone, Copy)]
struct PackedMatch {
    distance: u32,
    length: u16,
    is_last: bool,
}

impl Found {
    /// The matches that start at `first`, each longer and farther than the one before.
    #[inline(always)]
    pub fn from(&self, first: usize) -> impl Iterator<Item = Match> {
        let mut is_done = false;

        self.matches[first..].iter().map_while(move |packed| {
            let was_done = std::mem::replace(&mut is_done, packed.is_last);

            (!was_done).then_some(Match { length: u32::from(packed.length), distance: packed.distance })
        })
    }

    #[inline(always)]
    pub fn prefetch(&self, first: usize) {
        prefetch(&self.matches, first);
    }
}

const BATCH_SIZE: usize = 1 << 12;
const ROOTS_AHEAD: usize = 24;
const NODES_AHEAD: usize = 12;
/// When the links outgrow the cache, nearly all the time goes into waiting for memory. The processor
/// can do that for several searches at once.
const SEARCHES_AT_ONCE: usize = 8;
/// Nodes this close are likely to be in the cache still, so a search goes on with them at once.
const NEAR: usize = 1 << 20;

/// The data that strings are compared in, and where it lies in the stream.
#[derive(Clone, Copy)]
pub(crate) struct Ground<'a> {
    pub window: &'a [u8],
    /// The stream position of the window's first byte.
    pub position: u64,
}

/// Inserts strings into binary search trees, the newest at the root, and notes the matches met
/// on the way.
pub(crate) struct Walker<'a> {
    pub ground: Ground<'a>,
    pub links: &'a Links,
    pub limits: SearchLimits,
    /// Whether searches make room for others while they wait for memory.
    pub takes_turns: bool,
}

/// The last match that ran to its limit. The next position usually continues it, and then its
/// bytes need no second comparison.
#[derive(Default)]
struct LongRun {
    distance: usize,
    start: usize,
    end: usize,
}

impl LongRun {
    #[inline(always)]
    fn known_length(&self, position: usize, distance: usize) -> usize {
        let is_inside = distance == self.distance && position >= self.start;

        if is_inside { self.end.saturating_sub(position) } else { 0 }
    }
}

/// A string on its way down its tree, which it splits in two. Others may follow it down the same
/// tree. While it waits, the links that it has yet to set lead back to the nodes they belong to,
/// which tells the others to wait as well.
#[derive(Clone, Copy, Default)]
struct Search {
    position: usize,
    node: u32,
    /// How long a match may get, and how far back it may start.
    limit: usize,
    reach: usize,
    split: Split,
    is_done: bool,
}

/// How far a string has split its tree.
#[derive(Clone, Copy, Default)]
struct Split {
    /// The node to compare with next, and how many bytes are known to be the same there.
    candidate: u32,
    known: usize,
    steps_left: u32,
    longest: usize,
    /// The links that wait for the next node that sorts before the string, or after it.
    open_below: usize,
    open_above: usize,
    /// How many bytes the string shares with all that is left on either side.
    common_below: usize,
    common_above: usize,
}

/// Room for a search that others take turns with.
struct Lane {
    search: Search,
    /// Ever longer ones, as they were met on the way.
    matches: Vec<PackedMatch>,
}

impl Lane {
    fn new() -> Self {
        Self { search: Search { is_done: true, ..Search::default() }, matches: Vec::new() }
    }
}

impl Walker<'_> {
    /// Inserts the strings at `positions`, which must continue where the last walk with these
    /// roots ended. `note` gets each position that has matches, and where they start in `found`.
    pub fn walk(
        &self,
        positions: &[u32],
        (roots, found): (&mut Roots, &mut Found),
        mut note: impl FnMut(usize, usize),
    ) {
        let mut batch = [Planted::default(); BATCH_SIZE];
        let mut run = LongRun::default();
        let mut lanes: [Lane; SEARCHES_AT_ONCE] = std::array::from_fn(|_| Lane::new());

        for positions in positions.chunks(BATCH_SIZE) {
            let batch = &mut batch[..positions.len()];
            self.plant(positions, batch, roots);

            if self.takes_turns {
                self.search_in_turns(batch, (&mut lanes, &mut run), (&mut found.matches, &mut note));
            } else {
                self.search_one_by_one(batch, &mut run, (&mut found.matches, &mut note));
            }
        }
    }

    #[inline(always)]
    fn search_one_by_one(
        &self,
        batch: &[Planted],
        run: &mut LongRun,
        (found, note): (&mut Vec<PackedMatch>, &mut impl FnMut(usize, usize)),
    ) {
        for (index, planted) in batch.iter().enumerate() {
            if let Some(later) = batch.get(index + NODES_AHEAD) {
                self.fetch(*later);
            }

            let first = found.len();

            let mut search = self.start(*planted);
            if !search.is_done {
                self.go_on::<false>(&mut search, (run, found));
            }

            if let Some(last) = found[first..].last_mut() {
                last.is_last = true;
                note(search.position, first);
            }
        }
    }

    #[inline(always)]
    fn search_in_turns(
        &self,
        batch: &[Planted],
        (lanes, run): (&mut [Lane; SEARCHES_AT_ONCE], &mut LongRun),
        (found, note): (&mut Vec<PackedMatch>, &mut impl FnMut(usize, usize)),
    ) {
        let mut waiting = batch.iter();
        let mut under_way = 0;

        while waiting.len() > 0 || under_way > 0 {
            for Lane { search, matches } in &mut *lanes {
                if search.is_done {
                    let Some(planted) = waiting.next() else {
                        continue;
                    };

                    if let Some(later) = waiting.as_slice().get(NODES_AHEAD) {
                        self.fetch(*later);
                    }

                    *search = self.start(*planted);
                    under_way += 1;
                }

                if !search.is_done {
                    self.go_on::<true>(search, (run, matches));
                }

                if !search.is_done {
                    continue;
                }

                under_way -= 1;

                if let Some(last) = matches.last_mut() {
                    last.is_last = true;
                    note(search.position, found.len());
                    found.append(matches);
                }
            }
        }
    }

    /// Makes every string the root of its tree, and lists it with the old root.
    fn plant(&self, positions: &[u32], batch: &mut [Planted], roots: &mut Roots) {
        let window = self.ground.window;

        for (index, planted) in batch.iter_mut().enumerate() {
            let position = positions[index];

            if let Some(later) = positions.get(index + ROOTS_AHEAD) {
                prefetch(&roots.newest, roots.place_at(window, *later as usize));
            }

            let place = roots.place_at(window, position as usize);
            let root = std::mem::replace(&mut roots.newest[place], self.node(position as usize));
            *planted = Planted { position, root };
        }
    }

    #[inline(always)]
    fn node(&self, position: usize) -> u32 {
        node_at(self.ground.position + position as u64)
    }

    #[inline(always)]
    fn fetch(&self, planted: Planted) {
        let position = planted.position as usize;
        let node = self.node(position);
        prefetch(&self.links.ring, self.links.below(node));

        let distance = node.wrapping_sub(planted.root) as usize;
        if distance <= position {
            self.fetch_node(planted.root, position - distance);
        }
    }

    #[inline(always)]
    fn fetch_node(&self, node: u32, position: usize) {
        prefetch(&self.links.ring, self.links.below(node));
        prefetch(self.ground.window, position);
    }

    /// Gets ready to begin at the root that the string just planted has replaced, if there is one
    /// within reach.
    #[inline(always)]
    fn start(&self, planted: Planted) -> Search {
        let position = planted.position as usize;
        let node = self.node(position);
        let split = Split {
            candidate: planted.root,
            steps_left: self.limits.depth,
            open_below: self.links.below(node),
            open_above: self.links.above(node),
            ..Split::default()
        };
        let limit = (self.ground.window.len() - position).min(self.limits.nice_length);
        let reach = self.limits.reach.min(position);

        let is_done = node.wrapping_sub(planted.root) as usize > reach;
        if is_done {
            self.close(split, node);
        }

        Search { position, node, limit, reach, split, is_done }
    }

    /// Nothing more comes on either side of `node`.
    #[inline(always)]
    fn close(&self, split: Split, node: u32) {
        self.links.set(split.open_below, nowhere_from(node));
        self.links.set(split.open_above, nowhere_from(node));
    }

    /// Splits the tree around the string just planted, which becomes the new root, and collects
    /// the ever longer matches met on the way down. That ends once `is_done` is set. Before, it
    /// stops where the memory has to be fetched, or an earlier search has yet to make room.
    #[inline(always)]
    fn go_on<const IN_TURNS: bool>(&self, search: &mut Search, (run, matches): (&mut LongRun, &mut Vec<PackedMatch>)) {
        let (window, links) = (self.ground.window, self.links);
        let Search { position, node, limit, reach, mut split, .. } = *search;
        let mut distance = node.wrapping_sub(split.candidate) as usize;

        let is_first = split.steps_left == self.limits.depth;
        if is_first {
            split.known = run.known_length(position, distance).min(limit);
        }

        loop {
            let candidate = split.candidate;
            let earlier = position - distance;

            let length = common_length(window, (earlier, position), split.known..limit);
            if length > split.longest {
                split.longest = length;
                matches.push(PackedMatch { distance: distance as u32, length: length as u16, is_last: false });
            }

            if length == limit {
                search.is_done = self.replace::<IN_TURNS>(candidate, split, node);

                if search.is_done {
                    *run = LongRun { distance, start: position, end: position + limit };

                    return;
                }

                break;
            }

            let next = if window[earlier + length] < window[position + length] {
                split.common_below = length;

                self.pass::<IN_TURNS>(candidate, (&mut split.open_below, links.above(candidate)))
            } else {
                split.common_above = length;

                self.pass::<IN_TURNS>(candidate, (&mut split.open_above, links.below(candidate)))
            };
            let Some(next) = next else {
                break;
            };

            split.candidate = next;
            split.steps_left -= 1;
            split.known = split.common_below.min(split.common_above);
            distance = node.wrapping_sub(next) as usize;

            if distance > reach || split.steps_left == 0 {
                self.close(split, node);
                search.is_done = true;

                return;
            }

            if IN_TURNS && distance >= NEAR {
                self.fetch_node(next, position - distance);
                break;
            }
        }

        links.set(split.open_below, links.owner(split.open_below, node));
        links.set(split.open_above, links.owner(split.open_above, node));
        search.split = split;
    }

    /// Leaves `candidate` on its side of the string: `open` leads there now, and `link` is open in its
    /// place. Gives the node that `link` led to, unless that is still open for an earlier search.
    #[inline(always)]
    fn pass<const IN_TURNS: bool>(&self, candidate: u32, (open, link): (&mut usize, usize)) -> Option<u32> {
        let next = self.links.follow(link);
        if IN_TURNS && next == candidate {
            return None;
        }

        self.links.set(*open, candidate);
        *open = link;

        Some(next)
    }

    /// Puts `node` in the place of `candidate`, whose string is the same as far as it matters.
    /// Returns whether that is possible already.
    #[inline(always)]
    fn replace<const IN_TURNS: bool>(&self, candidate: u32, split: Split, node: u32) -> bool {
        let (below, above) = (self.links.below(candidate), self.links.above(candidate));

        let is_open = self.links.follow(below) == candidate || self.links.follow(above) == candidate;
        if IN_TURNS && is_open {
            return false;
        }

        self.links.set(split.open_below, self.hand_on(below, node));
        self.links.set(split.open_above, self.hand_on(above, node));

        true
    }

    /// Where `link` leads, for `node` to take it over. A link that leads nowhere is made anew,
    /// because an old one would look recent after being handed on for gigabytes.
    #[inline(always)]
    fn hand_on(&self, link: usize, node: u32) -> u32 {
        let target = self.links.follow(link);
        let is_within_reach = node.wrapping_sub(target) as usize <= self.limits.reach;

        if is_within_reach { target } else { nowhere_from(node) }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const LAP: usize = 3 << 14;
    const LIMITS: SearchLimits = SearchLimits { nice_length: 32, depth: 100, reach: 2 * LAP };

    const LOW: &[u8; 32] = b"abcdA...........................";
    const HIGH: &[u8; 32] = b"abcdZ...........................";
    const BETWEEN: &[u8; 32] = b"abcdMiddle......................";
    const UNRELATED: &[u8; 32] = b"wxyzMiddle......................";

    /// The longest match of each string that has one, after inserting those at `positions`.
    fn longest_matches(ground: Ground, positions: &[u32], (roots, links): (&mut Roots, &Links)) -> Vec<u32> {
        let mut found = Found::default();
        Walker { ground, links, limits: LIMITS, takes_turns: false }.walk(positions, (roots, &mut found), |_, _| ());

        found.matches.iter().filter(|packed| packed.is_last).map(|packed| u32::from(packed.length)).collect()
    }

    /// The matches at each position, and all links after the walk.
    fn walk_all(window: &[u8], positions: &[u32], takes_turns: bool) -> (BTreeMap<usize, Vec<Match>>, Vec<u32>) {
        let (mut roots, links) = (Roots::new(16, 0), Links::new(NEAR.ilog2() + 1));
        let ground = Ground { window, position: 0 };
        let limits = SearchLimits { reach: 2 * NEAR, ..LIMITS };
        let mut found = Found::default();
        let mut places = Vec::new();
        Walker { ground, links: &links, limits, takes_turns }.walk(
            positions,
            (&mut roots, &mut found),
            |position, first| places.push((position, first)),
        );
        let matches = places.into_iter().map(|(position, first)| (position, found.from(first).collect())).collect();

        (matches, links.ring.into_iter().map(AtomicU32::into_inner).collect())
    }

    /// The strings of the second half are far from all that they resemble, so every search has to
    /// wait again and again, while others follow it down the same tree.
    #[test]
    fn searches_that_take_turns_do_what_they_do_one_by_one() {
        const HALF: usize = 80_000;

        let mut state = 7u32;
        let mut random = |below: usize| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);

            (state >> 16) as usize % below
        };
        let mut window: Vec<u8> = (0..HALF).map(|_| b"abc"[random(3)]).collect();
        window.resize(NEAR + HALF, 0);

        while window.len() < NEAR + 2 * HALF {
            let start = random(HALF - 200);

            for length in [random(8), random(200)] {
                window.extend_from_within(start..start + length);
                window.push(b"abc"[random(3)]);
            }
        }

        let second_half = NEAR + HALF..window.len() - LIMITS.nice_length;
        let positions: Vec<u32> = (0..HALF).chain(second_half).map(|position| position as u32).collect();
        let (matches, links) = walk_all(&window, &positions, true);
        let (expected_matches, expected_links) = walk_all(&window, &positions, false);

        assert!(matches == expected_matches && links == expected_links);
        assert!(matches[&(NEAR + HALF + 1000)].iter().any(|found| found.distance as usize >= NEAR));
    }

    /// Two strings that come back in every lap hand on that there is nothing between them. After
    /// 2 GiB, the number that says so belongs to a recent string.
    #[test]
    fn links_that_are_handed_on_for_long_stay_correct() {
        let high = LAP + LOW.len();
        let recent = high + NOWHERE as usize % LAP;
        let between = recent + UNRELATED.len();
        let mut window = vec![0; 3 * LAP];

        for (position, string) in [(LAP, LOW), (high, HIGH), (recent, UNRELATED), (between, BETWEEN)] {
            window[position..][..string.len()].copy_from_slice(string);
        }

        let last_lap = window[LAP..high + HIGH.len()].to_vec();
        window[..last_lap.len()].copy_from_slice(&last_lap);

        let (mut roots, links) = (Roots::new(16, 0), Links::new(18));
        let mut last_position = 0;

        for position in (0..=u64::from(NOWHERE)).step_by(LAP) {
            longest_matches(Ground { window: &window, position }, &[LAP as u32, high as u32], (&mut roots, &links));
            last_position = position;
        }

        let ground = Ground { window: &window, position: last_position };

        assert_eq!(longest_matches(ground, &[between as u32], (&mut roots, &links)), [4]);
    }
}
