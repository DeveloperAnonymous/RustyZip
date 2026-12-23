use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::arena::Arena;
use crate::repeats::Repeat;
use crate::stretch::{Stretch, split_at_noise};
use crate::trees::{Found, Ground, HASHED_BYTES, Links, Roots, SearchLimits, Walker, tree_key};

pub(crate) const SHARE_BITS: u32 = 6;
const PLACE_BITS: u32 = u32::BITS - SHARE_BITS;
const NO_MATCHES: u32 = 0;
/// Up to this share of a section, noise is likely to be tables of checksums and the like, which
/// other data may refer to. More of it is packed data, where a search only takes time.
const SEARCHED_NOISE_SHARE: f64 = 0.25;

/// Where a section lies.
#[derive(Clone)]
pub(crate) struct Site {
    pub arena: Arc<Arena>,
    /// The part of the arena the section may look at: its history, itself and what follows. It
    /// starts at a multiple of 16 bytes into its block, as statistics depend on the position.
    pub window: Range<usize>,
    /// The section itself, within the window.
    pub range: Range<usize>,
    /// The position of the window's first byte among all data that goes into the same trees.
    pub position: u64,
    /// Whether the block ends with the window, or is only cut off there.
    pub is_window_complete: bool,
}

/// A part of a block that one thread encodes, though it may refer back to all the data before
/// it. Its matches are found first, by any number of threads.
pub(crate) struct Section {
    pub site: Site,
    /// The far repeats inside the section, relative to the window.
    pub repeats: Vec<Repeat>,
    findings: OnceLock<Findings>,
}

/// What is learned about a section before it is encoded.
struct Findings {
    stretches: Vec<Stretch>,
    shares: Vec<Share>,
    /// For each position, the share that has its matches and where they start there.
    places: Vec<AtomicU32>,
}

/// The positions whose strings belong to one share of the trees, and then their matches.
#[derive(Default)]
struct Share {
    positions: Mutex<Vec<u32>>,
    found: OnceLock<Found>,
}

impl Section {
    pub fn new(site: Site, repeats: Vec<Repeat>) -> Self {
        Self { site, repeats, findings: OnceLock::new() }
    }

    pub fn window(&self) -> &[u8] {
        &self.site.arena[self.site.window.clone()]
    }

    /// Tells noise from data worth encoding.
    pub fn split(&self) -> Vec<Stretch> {
        split_at_noise(self.window(), self.site.range.clone(), &self.repeats)
    }

    pub fn is_indexed(&self) -> bool {
        self.findings.get().is_some()
    }

    /// Deals out the positions to search from to `1 << share_bits` shares.
    pub fn index(&self, nice_length: usize, share_bits: u32) {
        let stretches = self.split();
        let searched_to = self.searched_to(nice_length);
        let expected = self.site.range.len() >> share_bits;
        let mut dealt: Vec<Vec<u32>> = (0..1 << share_bits).map(|_| Vec::with_capacity(expected)).collect();

        let searches_noise = self.has_little_noise(&stretches);
        for stretch in stretches.iter().filter(|stretch| searches_noise || !stretch.is_noise) {
            deal(self.window(), stretch.range.start..stretch.range.end.min(searched_to), &mut dealt);
        }

        let shares = dealt.into_iter().map(|positions| Share { positions: Mutex::new(positions), ..Share::default() });
        let places = self.site.range.clone().map(|_| AtomicU32::new(NO_MATCHES)).collect();
        let findings = Findings { stretches, shares: shares.collect(), places };
        assert!(self.findings.set(findings).is_ok(), "a section is indexed once");
    }

    fn has_little_noise(&self, stretches: &[Stretch]) -> bool {
        let noise: usize = stretches.iter().filter(|stretch| stretch.is_noise).map(|stretch| stretch.range.len()).sum();

        noise as f64 <= SEARCHED_NOISE_SHARE * self.site.range.len() as f64
    }

    /// Strings in a tree must all be compared to the same length, or its order breaks. So the
    /// last ones have to be left out, except where the block ends and no others follow.
    fn searched_to(&self, nice_length: usize) -> usize {
        let compared = if self.site.is_window_complete { HASHED_BYTES } else { nice_length };

        (self.site.window.len() + 1).saturating_sub(compared)
    }

    fn findings(&self) -> &Findings {
        self.findings.get().expect("a section is indexed before anything else")
    }

    /// Finds the matches of one share, whose sections must be walked in order.
    pub fn walk(&self, share: usize, roots: &mut Roots, (links, limits): (&Links, SearchLimits)) {
        let Findings { shares, places, .. } = self.findings();
        let positions = std::mem::take(&mut *shares[share].positions.lock().expect("no walk panicked"));
        let ground = Ground { window: self.window(), position: self.site.position };
        let walker = Walker { ground, links, limits, takes_turns: links.outgrow_cache() };
        let mut found = Found::default();
        roots.sweep(self.site.position + self.site.range.start as u64, limits.reach);
        walker.walk(&positions, (roots, &mut found), |position, first| {
            places[position - self.site.range.start].store(pack_place(share, first), Ordering::Relaxed);
        });

        assert!(shares[share].found.set(found).is_ok(), "a share is walked once");
    }

    pub fn stretches(&self) -> &[Stretch] {
        &self.findings().stretches
    }

    /// The tree matches at `position`, and where they start.
    #[inline(always)]
    pub fn matches_at(&self, position: usize) -> Option<(&Found, usize)> {
        let findings = self.findings();

        let place = findings.places.get(position - self.site.range.start)?.load(Ordering::Relaxed);
        if place == NO_MATCHES {
            return None;
        }

        let first = (place & ((1 << PLACE_BITS) - 1)) as usize - 1;

        findings.shares[(place >> PLACE_BITS) as usize].found.get().map(|found| (found, first))
    }
}

/// Matches past what a place can hold are lost, which costs some size but nothing else.
fn pack_place(share: usize, first: usize) -> u32 {
    let start = first + 1;
    if start >> PLACE_BITS != 0 {
        return NO_MATCHES;
    }

    (share as u32) << PLACE_BITS | start as u32
}

/// Gives each position to the share that has its string's tree.
fn deal(window: &[u8], positions: Range<usize>, dealt: &mut [Vec<u32>]) {
    let share_bits = dealt.len().ilog2();

    for position in positions {
        if let Some(key) = tree_key(window, position) {
            dealt[(u64::from(key) >> (u32::BITS - share_bits)) as usize].push(position as u32);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::arena::ArenaPool;
    use crate::bytes::common_length;
    use crate::trees::{Match, SWEEP_INTERVAL};

    const LIMITS: SearchLimits = SearchLimits { nice_length: 32, depth: 1000, reach: 1 << 20 };
    const LINK_BITS: u32 = 16;

    /// A section that covers all of `data`.
    pub fn section_of(data: &[u8]) -> Section {
        let site = Site {
            arena: Arc::new(ArenaPool::new(1, 0).seal(data.to_vec())),
            window: 0..data.len(),
            range: 0..data.len(),
            position: 0,
            is_window_complete: true,
        };

        Section::new(site, Vec::new())
    }

    fn sample(len: usize) -> Vec<u8> {
        let mut state = 7u32;

        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                b"abcd"[(state >> 16) as usize % 4]
            })
            .collect()
    }

    /// The matches of all positions, after walking `sections` with shared trees.
    fn walk_all(sections: &[Section], share_bits: u32) -> Vec<Vec<Match>> {
        let links = Links::new(LINK_BITS);

        for section in sections {
            section.index(LIMITS.nice_length, share_bits);
        }

        for share in 0..1 << share_bits {
            let mut roots = Roots::new(LINK_BITS, share_bits);

            for section in sections {
                section.walk(share, &mut roots, (&links, LIMITS));
            }
        }

        let matches_of = |section: &Section, position| {
            section.matches_at(position).map_or(Vec::new(), |(found, first)| found.from(first).collect())
        };

        sections
            .iter()
            .flat_map(|section| section.site.range.clone().map(move |position| matches_of(section, position)))
            .collect()
    }

    #[test]
    fn the_longest_and_nearest_match_is_found_everywhere() {
        let data = sample(12_000);
        let found = walk_all(&[section_of(&data)], 0);

        for position in (0..data.len() - 4).step_by(97) {
            let limit = (data.len() - position).min(LIMITS.nice_length);
            let best = (0..position)
                .rev()
                .map(|earlier| (common_length(&data, (earlier, position), 0..limit), position - earlier))
                .fold((0, 0), |best, next| if next.0 > best.0 { next } else { best });
            let last = found[position].last().map_or((0, 0), |last| (last.length as usize, last.distance as usize));

            let is_run = data[position..position + 4].iter().all(|byte| *byte == data[position]);
            if best.0 >= HASHED_BYTES && !is_run {
                assert_eq!(last, best, "at {position}");
            }
        }
    }

    #[test]
    fn matches_do_not_depend_on_shares_or_sections() {
        let data = sample(20_000);
        let whole = section_of(&data);
        let halves =
            [0..9_000, 9_000..20_000].map(|range| Section::new(Site { range, ..whole.site.clone() }, Vec::new()));
        let expected = walk_all(&[whole], 0);

        assert_eq!(walk_all(&[section_of(&data)], SHARE_BITS), expected);
        assert_eq!(walk_all(&halves, 2), expected);
    }

    /// Checks that a window of the second half of the data has the matches that it has within the
    /// whole of it, where the trees have grown to `position` before.
    fn check_next_window(position: u64) {
        let mut data = sample(20_000);
        // The last strings of an unfinished window stay out of the trees, so no other string
        // here should resemble them.
        data[11_960..12_000].fill(b'x');
        let expected = walk_all(&[section_of(&data)], 0);
        let whole = Site { position, ..section_of(&data).site };
        let first = Site { window: 0..12_000, range: 0..12_000, is_window_complete: false, ..whole.clone() };
        let second = Site { window: 4_000..20_000, range: 8_000..16_000, position: position + 4_000, ..whole };
        let found = walk_all(&[Section::new(first, Vec::new()), Section::new(second, Vec::new())], 2);

        for position in 12_000..19_990 {
            let nearest = expected[position].first().copied();
            if nearest.is_some_and(|nearest| position - nearest.distance as usize >= 4_000) {
                assert_eq!(found[position].first().copied(), nearest, "at {position}");
            }
        }
    }

    #[test]
    fn trees_go_on_in_the_next_window() {
        check_next_window(0);
    }

    #[test]
    fn a_sweep_leaves_recent_trees_alone() {
        check_next_window(SWEEP_INTERVAL - 4_000);
    }

    #[test]
    fn the_middle_of_a_long_run_is_not_searched() {
        let mut data = sample(100);
        data.extend([7; 1000]);
        data.extend(sample(100));
        let found = walk_all(&[section_of(&data)], 0);

        assert!(found[200..1000].iter().all(Vec::is_empty));
    }
}
