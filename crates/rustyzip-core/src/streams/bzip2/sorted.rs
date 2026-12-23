//! A block holds its bytes sorted by what comes behind them. This puts them back in order.

use std::iter;

/// How many bytes a block holds, not counting those that its runs stand for.
pub(super) const MOST_BYTES: usize = 900_000;
/// A power of two, for which it is quick to tell that a place is one of them.
const PLACE_COUNT: usize = 1 << 20;
const BYTE_VALUES: usize = 256;

/// Marks the places where a segment starts.
const START: u32 = 1 << 31;
/// About how long a segment is.
const SEGMENT_SIZE: usize = 8 << 10;
/// Nearly all the time goes into waiting for memory, which the processor does for several
/// segments at once.
const SEGMENTS_AT_ONCE: usize = 12;

/// For each place its byte, and above that the place of the byte behind it.
type Links = [u32; PLACE_COUNT];

pub(super) struct SortedBytes {
    links: Box<Links>,
    size: usize,
    counts: [u32; BYTE_VALUES],
}

impl SortedBytes {
    pub fn new() -> Self {
        let links = vec![0; PLACE_COUNT].into_boxed_slice().try_into().expect("the size is right");

        Self { links, size: 0, counts: [0; BYTE_VALUES] }
    }

    pub fn clear(&mut self) {
        self.size = 0;
        self.counts.fill(0);
    }

    /// Adds the same byte `count` times, unless that is more than a block holds.
    #[inline(always)]
    pub fn push(&mut self, byte: u8, count: usize) -> Option<()> {
        let end = self.size + count;
        if end > MOST_BYTES {
            return None;
        }

        self.links[self.size..end].fill(u32::from(byte));
        self.counts[usize::from(byte)] += count as u32;
        self.size = end;

        Some(())
    }

    /// The bytes in order. The link at the place `origin` leads to the first one.
    pub fn restore(&mut self, origin: usize) -> Option<Vec<u8>> {
        if origin >= self.size {
            return None;
        }

        self.link();
        let first = next_place(self.links[origin]);

        Some(join(&self.follow(first), first, self.size))
    }

    /// The bytes behind the sorted ones are sorted too, and equal bytes are in the same order here
    /// and there.
    fn link(&mut self) {
        let mut next_places = [0; BYTE_VALUES];
        let mut sum = 0;

        for (next, count) in next_places.iter_mut().zip(self.counts) {
            *next = sum;
            sum += count as usize;
        }

        for place in 0..self.size {
            let byte = self.links[place % PLACE_COUNT] as u8;
            let next = &mut next_places[usize::from(byte)];
            self.links[*next % PLACE_COUNT] |= (place as u32) << u8::BITS;
            *next += 1;
        }
    }

    /// Follows the links from `first` on and from many other places, each up to the next of them.
    fn follow(&mut self, first: usize) -> Vec<Segment> {
        let others = (SEGMENT_SIZE..self.size).step_by(SEGMENT_SIZE).filter(|start| *start != first);

        let starts: Vec<usize> = iter::once(first).chain(others).collect();
        for start in &starts {
            self.links[*start] |= START;
        }

        let links = &*self.links;
        let mut waiting = starts.into_iter().map(|start| Segment::new(start, links));
        let mut growing: Vec<Segment> = waiting.by_ref().take(SEGMENTS_AT_ONCE).collect();
        let mut finished = Vec::new();

        while !growing.is_empty() {
            grow_until_one_ends(&mut growing, links);
            finished.extend(growing.extract_if(.., |segment| segment.has_ended(links)));
            growing.extend(waiting.by_ref().take(SEGMENTS_AT_ONCE - growing.len()));
        }

        finished
    }
}

fn next_place(link: u32) -> usize {
    (link >> u8::BITS) as usize % PLACE_COUNT
}

/// The bytes from one start to the next.
struct Segment {
    start: usize,
    bytes: Vec<u8>,
    next: usize,
}

impl Segment {
    fn new(start: usize, links: &Links) -> Self {
        let link = links[start];

        Self { start, bytes: vec![link as u8], next: next_place(link) }
    }

    fn has_ended(&self, links: &Links) -> bool {
        links[self.next] & START != 0
    }

    /// Adds the next byte, unless another segment starts there. Returns whether it did.
    #[inline(always)]
    fn grow(&mut self, links: &Links) -> bool {
        let link = links[self.next % PLACE_COUNT];
        if link & START != 0 {
            return false;
        }

        self.bytes.push(link as u8);
        self.next = next_place(link);

        true
    }
}

fn grow_until_one_ends(segments: &mut [Segment], links: &Links) {
    let mut have_all_grown = true;
    while have_all_grown {
        for segment in &mut *segments {
            have_all_grown &= segment.grow(links);
        }
    }
}

/// Joins the segments from the one at `first` on, until there are `size` bytes. If they repeat
/// themselves, that goes round in circles.
fn join(segments: &[Segment], first: usize, size: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(size);
    let mut next = first;

    while bytes.len() < size {
        let segment = segments.iter().find(|segment| segment.start == next).expect("a segment ends at a start");
        bytes.extend_from_slice(&segment.bytes);
        next = segment.next;
    }

    bytes
}
