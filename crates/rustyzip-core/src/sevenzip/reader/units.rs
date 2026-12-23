//! Finds the places where an LZMA2 stream starts over, so that several threads can unpack it.

use std::io::{self, Read, Seek};
use std::ops::Range;

use super::decryption::PackedData;

/// A stream that does not start over within this many bytes most likely never does, so it is
/// not cut any further.
pub(super) const LONGEST_UNIT: u64 = 1 << 30;

const STORED_AFTER_RESET: u8 = 0x01;
const STORED: u8 = 0x02;
const LZMA: u8 = 0x80;
const LZMA_WITH_PROPERTIES: u8 = 0xC0;
const LZMA_AFTER_RESET: u8 = 0xE0;
const UNPACKED_HIGH_BITS: u8 = 0x1F;

const HEADER_SIZE: usize = 5;
const STORED_HEADER_SIZE: u64 = 3;

/// A part of a block that can be unpacked without the parts before it: where it is in the
/// archive, and where its data is in the unpacked block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Unit {
    pub packed: Range<u64>,
    pub unpacked: Range<u64>,
}

impl Unit {
    pub fn unpacked_size(&self) -> u64 {
        self.unpacked.end - self.unpacked.start
    }
}

struct Chunk {
    starts_over: bool,
    packed_size: u64,
    unpacked_size: u64,
}

impl Chunk {
    /// `None` for what is not the start of a chunk, which the end of the stream is not either.
    fn parse([control, size_high, size_low, packed_high, packed_low]: [u8; HEADER_SIZE]) -> Option<Self> {
        let size = u64::from(u16::from_be_bytes([size_high, size_low])) + 1;
        let lzma_size = u64::from(u16::from_be_bytes([packed_high, packed_low])) + 1;

        match control {
            STORED_AFTER_RESET | STORED => Some(Self {
                starts_over: control == STORED_AFTER_RESET,
                packed_size: STORED_HEADER_SIZE + size,
                unpacked_size: size,
            }),
            LZMA.. => Some(Self {
                starts_over: control >= LZMA_AFTER_RESET,
                packed_size: HEADER_SIZE as u64 + u64::from(control >= LZMA_WITH_PROPERTIES) + lzma_size,
                unpacked_size: (u64::from(control & UNPACKED_HIGH_BITS) << 16) + size,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct Place {
    packed: u64,
    unpacked: u64,
}

/// Cuts an LZMA2 stream into units by reading nothing but the headers of its chunks. What
/// comes after a damaged header is one last unit, whose decoder will report the damage.
pub(super) struct UnitFinder<S> {
    packed: PackedData<S>,
    rest: Unit,
    smallest: u64,
}

impl<S: Read + Seek> UnitFinder<S> {
    pub fn new(packed: PackedData<S>, stream: Unit, smallest: u64) -> Self {
        Self { packed, rest: stream, smallest }
    }

    /// The first place at least `smallest` bytes further on where the stream starts over.
    fn next_start(&mut self) -> Option<Place> {
        let Unit { packed, unpacked } = self.rest.clone();
        let farthest = unpacked.end.min(unpacked.start + LONGEST_UNIT + 1);

        let mut place = Place { packed: packed.start, unpacked: unpacked.start };
        while place.packed < packed.end && place.unpacked < farthest {
            let chunk = self.read_chunk(place.packed).ok()??;
            if chunk.starts_over && place.unpacked - unpacked.start >= self.smallest {
                return Some(place);
            }

            place.packed += chunk.packed_size;
            place.unpacked += chunk.unpacked_size;
        }

        None
    }

    fn read_chunk(&mut self, position: u64) -> io::Result<Option<Chunk>> {
        self.packed.go_to(position)?;
        let mut header = [0; HEADER_SIZE];
        self.packed.read_exact(&mut header)?;

        Ok(Chunk::parse(header))
    }
}

impl<S: Read + Seek> Iterator for UnitFinder<S> {
    type Item = Unit;

    fn next(&mut self) -> Option<Unit> {
        if self.rest.unpacked.is_empty() {
            return None;
        }

        let end = self.next_start().unwrap_or(Place { packed: self.rest.packed.end, unpacked: self.rest.unpacked.end });
        let unit =
            Unit { packed: self.rest.packed.start..end.packed, unpacked: self.rest.unpacked.start..end.unpacked };
        self.rest = Unit { packed: end.packed..self.rest.packed.end, unpacked: end.unpacked..self.rest.unpacked.end };

        Some(unit)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    const LARGE_CHUNK: u64 = 2 << 20;
    const SMALLEST_UNIT: u64 = 4 * LARGE_CHUNK;

    /// The header and the packed data of a chunk that unpacks to [`LARGE_CHUNK`] bytes.
    const FIRST_IN_UNIT: [u8; 7] = [0xFF, 0xFF, 0xFF, 0, 0, 0x5D, 0];
    const NEXT_IN_UNIT: [u8; 6] = [0x9F, 0xFF, 0xFF, 0, 0, 0];

    fn stream_of(chunks_per_unit: &[usize]) -> Vec<u8> {
        let unit = |&chunks: &usize| [FIRST_IN_UNIT.to_vec(), NEXT_IN_UNIT.repeat(chunks - 1)].concat();

        chunks_per_unit.iter().flat_map(unit).chain([0]).collect()
    }

    fn find_units(stream: &[u8], chunks: usize) -> Vec<Unit> {
        let packed = PackedData::Plain(Cursor::new(stream));
        let whole = Unit { packed: 0..stream.len() as u64, unpacked: 0..chunks as u64 * LARGE_CHUNK };

        UnitFinder::new(packed, whole, SMALLEST_UNIT).collect()
    }

    fn chunks_per_found_unit(stream: &[u8], chunks: usize) -> Vec<u64> {
        find_units(stream, chunks).iter().map(|unit| unit.unpacked_size() / LARGE_CHUNK).collect()
    }

    #[test]
    fn units_start_where_the_stream_starts_over() {
        let units = find_units(&stream_of(&[4, 5]), 9);
        let first_packed = (FIRST_IN_UNIT.len() + 3 * NEXT_IN_UNIT.len()) as u64;

        assert_eq!(units[0], Unit { packed: 0..first_packed, unpacked: 0..4 * LARGE_CHUNK });
        assert_eq!(units[1].packed.start, first_packed);
        assert_eq!(units[1].unpacked, 4 * LARGE_CHUNK..9 * LARGE_CHUNK);
        assert_eq!(units.len(), 2);
    }

    #[test]
    fn short_units_are_joined() {
        assert_eq!(chunks_per_found_unit(&stream_of(&[1; 9]), 9), [4, 4, 1]);
        assert_eq!(chunks_per_found_unit(&stream_of(&[3, 3, 3]), 9), [6, 3]);
    }

    #[test]
    fn the_search_for_a_start_ends_after_the_longest_unit() {
        let longest = (LONGEST_UNIT / LARGE_CHUNK) as usize;
        let too_long = longest + 1;

        assert_eq!(chunks_per_found_unit(&stream_of(&[longest, 4]), too_long + 3), [longest as u64, 4]);
        assert_eq!(chunks_per_found_unit(&stream_of(&[too_long, 4, 4]), too_long + 8), [too_long as u64 + 8]);
    }

    #[test]
    fn nothing_is_cut_after_a_damaged_header() {
        const INVALID_CONTROL: u8 = 0x03;
        let mut stream = stream_of(&[4, 4, 4]);
        let second_unit = stream_of(&[4]).len() - 1;
        stream[second_unit + FIRST_IN_UNIT.len()] = INVALID_CONTROL;

        assert_eq!(chunks_per_found_unit(&stream, 12), [4, 8]);
    }

    #[test]
    fn nothing_is_looked_for_behind_the_packed_data() {
        let stream = stream_of(&[4, 4]);
        let first_unit = stream_of(&[4]).len() as u64 - 1;
        let cut_off = Unit { packed: 0..first_unit - 1, unpacked: 0..8 * LARGE_CHUNK };
        let units = UnitFinder::new(PackedData::Plain(Cursor::new(&stream)), cut_off.clone(), SMALLEST_UNIT);

        assert_eq!(units.collect::<Vec<_>>(), [cut_off]);
    }

    #[test]
    fn stored_chunks_are_followed() {
        const STORED_SIZE: usize = 1 << 16;
        let chunk = |control: u8| [vec![control, 0xFF, 0xFF], vec![0; STORED_SIZE]].concat();
        let unit = [chunk(STORED_AFTER_RESET), chunk(STORED).repeat(127)].concat();
        let units = find_units(&[unit.clone(), unit, vec![0]].concat(), 8);

        assert_eq!(units.len(), 2);
        assert_eq!(units[1].unpacked.start, 128 * STORED_SIZE as u64);
    }
}
