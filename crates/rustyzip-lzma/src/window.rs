use std::alloc::{Layout, alloc_zeroed};
use std::io::{self, Read};
use std::ptr;

use crate::Damaged;
use crate::length::LONGEST_MATCH;

/// The most that may be added to a window before what is in it is taken out.
pub(crate) const LARGEST_RUN: usize = 1 << 21;

/// Copies move this many bytes at a time, and may go that far past their end.
const WIDE: usize = 32;
/// Data of the last lap that is this close to the end of the new data may be overwritten.
const MARGIN: usize = LONGEST_MATCH + WIDE;
/// The byte before is the last one of the lap before, or zero in the first lap.
const LAP_START: usize = 1;

/// The unpacked data that copies may still refer to. It is written in laps: at the end of the
/// space, the oldest data gets overwritten from the start.
pub(crate) struct Window {
    bytes: Box<[u8]>,
    reach: usize,
    place: Place,
    unfinished: Copied,
    /// Where the data starts that was not taken out yet.
    taken: usize,
}

/// A repetition of what is `distance` bytes back.
#[derive(Clone, Copy)]
struct Copied {
    distance: usize,
    length: usize,
}

const NOTHING: Copied = Copied { distance: 0, length: 0 };

/// Where the next byte goes.
#[derive(Clone, Copy)]
struct Place {
    position: usize,
    /// The difference between a position in this lap and one in the stream.
    lap_offset: usize,
    /// Zero in the first lap.
    end_of_last_lap: usize,
}

const START: Place = Place { position: LAP_START, lap_offset: 0usize.wrapping_sub(LAP_START), end_of_last_lap: 0 };

impl Window {
    /// For copies that come from at most `reach` bytes before.
    pub fn new(reach: usize) -> io::Result<Self> {
        let size = LAP_START + reach + MARGIN + LARGEST_RUN + WIDE;

        Ok(Self { bytes: zeroed(size)?, reach, place: START, unfinished: NOTHING, taken: LAP_START })
    }

    /// Forgets all data.
    pub fn clear(&mut self) {
        self.bytes[LAP_START - 1] = 0;
        self.place = START;
        self.unfinished = NOTHING;
        self.taken = LAP_START;
    }

    /// Makes room for the next run. All data must be taken out by now.
    pub fn prepare_run(&mut self) {
        let Place { position, lap_offset, .. } = self.place;

        let has_room = position + LARGEST_RUN + WIDE <= self.bytes.len();
        if has_room {
            return;
        }

        self.bytes[LAP_START - 1] = self.bytes[position - 1];
        self.place = Place {
            position: LAP_START,
            lap_offset: lap_offset.wrapping_add(position - LAP_START),
            end_of_last_lap: position,
        };
        self.taken = LAP_START;
    }

    /// Adds `size` bytes that are not packed.
    pub fn add_from(&mut self, source: &mut impl Read, size: usize) -> io::Result<()> {
        let start = self.place.position;
        source.read_exact(&mut self.bytes[start..start + size])?;
        self.place.position += size;

        Ok(())
    }

    /// Moves data out into `space`, and returns how much.
    pub fn take(&mut self, space: &mut [u8]) -> usize {
        let waiting = &self.bytes[self.taken..self.place.position];
        let size = waiting.len().min(space.len());
        space[..size].copy_from_slice(&waiting[..size]);
        self.taken += size;

        size
    }

    /// For the next `size` bytes, which are at most [`LARGEST_RUN`].
    pub fn writer(&mut self, size: usize) -> WindowWriter<'_> {
        WindowWriter {
            bytes: &mut self.bytes,
            reach: self.reach,
            place: self.place,
            end: self.place.position + size,
            unfinished: self.unfinished,
        }
    }

    /// Keeps what a writer has added up to `mark`.
    pub fn keep(&mut self, mark: Mark) {
        self.place = mark.place;
        self.unfinished = mark.unfinished;
    }

    /// Whether the last copy did not fit into its run.
    pub fn has_unfinished_copy(&self) -> bool {
        self.unfinished.length > 0
    }
}

/// How far a [`WindowWriter`] got.
pub(crate) struct Mark {
    place: Place,
    unfinished: Copied,
}

/// Memory that the system hands out page by page once it is used.
fn zeroed(size: usize) -> io::Result<Box<[u8]>> {
    let layout = Layout::array::<u8>(size).map_err(io::Error::other)?;
    assert!(layout.size() > 0, "a window is never empty");

    // SAFETY: the layout has a size.
    let start = unsafe { alloc_zeroed(layout) };
    if start.is_null() {
        return Err(io::ErrorKind::OutOfMemory.into());
    }

    // SAFETY: the memory was just allocated as `size` bytes that are all zero, for nobody else.
    Ok(unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(start, size)) })
}

/// Adds data to a window. Its position is a copy, so that it can stay in a register.
pub(crate) struct WindowWriter<'w> {
    bytes: &'w mut [u8],
    reach: usize,
    place: Place,
    end: usize,
    unfinished: Copied,
}

impl WindowWriter<'_> {
    #[inline(always)]
    pub fn room(&self) -> usize {
        self.end - self.place.position
    }

    /// How much data there was since the stream started over.
    #[inline(always)]
    pub fn position_in_stream(&self) -> usize {
        self.place.position.wrapping_add(self.place.lap_offset)
    }

    pub fn mark(&self) -> Mark {
        Mark { place: self.place, unfinished: self.unfinished }
    }

    /// The last byte, or zero if there is none.
    #[inline(always)]
    pub fn previous(&self) -> u8 {
        self.bytes[self.place.position - 1]
    }

    /// The byte `distance` bytes back, from where something was copied before.
    #[inline(always)]
    pub fn byte_at(&self, distance: usize) -> u8 {
        let Place { position, end_of_last_lap, .. } = self.place;
        let lap = if distance < position { 0 } else { end_of_last_lap - LAP_START };

        self.bytes[lap + position - distance]
    }

    #[inline(always)]
    pub fn push(&mut self, byte: u8) {
        self.bytes[self.place.position] = byte;
        self.place.position += 1;
    }

    /// Goes on with a copy that the last writer had no room for.
    pub fn finish_copy(&mut self) -> Result<(), Damaged> {
        let Copied { distance, length } = std::mem::replace(&mut self.unfinished, NOTHING);
        if length == 0 {
            return Ok(());
        }

        self.copy(distance, length)
    }

    /// Repeats what is `distance` bytes back, as far as there is room.
    #[inline(always)]
    pub fn copy(&mut self, distance: usize, length: usize) -> Result<(), Damaged> {
        let room = self.room();
        if length > room {
            self.unfinished = Copied { distance, length: length - room };
        }

        self.copy_fitting(distance, length.min(room))
    }

    #[inline(always)]
    fn copy_fitting(&mut self, distance: usize, length: usize) -> Result<(), Damaged> {
        if distance > self.reach {
            return Err(Damaged);
        }

        let is_in_this_lap = distance.wrapping_sub(1) < self.place.position - LAP_START;
        if !is_in_this_lap {
            return self.copy_from_last_lap(distance, length);
        }

        self.copy_from_this_lap(distance, length);

        Ok(())
    }

    #[inline(always)]
    fn copy_from_this_lap(&mut self, distance: usize, length: usize) {
        let end = self.place.position + length;

        if distance >= WIDE {
            self.copy_widely(distance, end);
        } else if length <= WIDE {
            self.copy_bytes(distance, end);
        } else {
            self.copy_doubling(distance, end);
        }

        self.place.position = end;
    }

    #[inline(always)]
    fn copy_widely(&mut self, distance: usize, end: usize) {
        let mut target = self.place.position;
        while target < end {
            let source = target - distance;
            self.bytes.copy_within(source..source + WIDE, target);
            target += WIDE;
        }
    }

    #[inline(always)]
    fn copy_bytes(&mut self, distance: usize, end: usize) {
        for target in self.place.position..end {
            self.bytes[target] = self.bytes[target - distance];
        }
    }

    /// Fills a long stretch from a short pattern, twice as much of it each time.
    fn copy_doubling(&mut self, distance: usize, end: usize) {
        let mut target = self.place.position;
        let pattern = target - distance;

        while target < end {
            let size = (target - pattern).min(end - target);
            self.bytes.copy_within(pattern..pattern + size, target);
            target += size;
        }
    }

    #[inline(never)]
    fn copy_from_last_lap(&mut self, distance: usize, length: usize) -> Result<(), Damaged> {
        let Place { position, end_of_last_lap, .. } = self.place;

        let is_first_lap = end_of_last_lap == 0;
        if distance == 0 || is_first_lap {
            return Err(Damaged);
        }

        let before_lap = distance - (position - LAP_START);
        let source = end_of_last_lap - before_lap;
        let size = length.min(before_lap);
        self.bytes.copy_within(source..source + size, position);
        self.place.position += size;
        self.copy_from_this_lap(distance, length - size);

        Ok(())
    }
}
