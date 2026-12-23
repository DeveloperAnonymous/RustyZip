//! Data that is made of bits, the highest bit of each byte first.

use std::mem;
use std::ops::Range;

use super::{CHECKSUM_BITS, END_MAGIC, MAGIC_BITS};

const COPIED_AT_ONCE: usize = 48;

/// The `count` bits of `data` from `position` on, at most 57. Those behind its end are zeros.
pub(super) fn bits_at(data: &[u8], position: usize, count: usize) -> u64 {
    word_at(data, position / 8) << (position % 8) >> (64 - count)
}

/// The eight bytes from `start` on. Those behind the end of `data` are zeros.
#[inline(always)]
fn word_at(data: &[u8], start: usize) -> u64 {
    let rest = data.get(start..).unwrap_or_default();
    let bytes = rest.first_chunk().copied().unwrap_or_else(|| {
        let mut bytes = [0; 8];
        bytes[..rest.len()].copy_from_slice(rest);

        bytes
    });

    u64::from_be_bytes(bytes)
}

/// How many bits can be read at once.
const LONGEST_NUMBER: u32 = 24;

/// Reads data bit by bit. Behind its end there are zeros.
pub(super) struct BitReader<'d> {
    data: &'d [u8],
    /// The byte to load next.
    next: usize,
    /// The next bits, from the highest one on. There may be more of them than are counted.
    window: u64,
    count: u32,
}

impl<'d> BitReader<'d> {
    pub fn new(data: &'d [u8], position: usize) -> Self {
        let mut reader = Self { data, next: position / 8, window: 0, count: 0 };
        reader.refill();
        reader.skip((position % 8) as u32);

        reader
    }

    /// Makes sure that the longest number can be read.
    #[inline(always)]
    pub fn refill(&mut self) {
        if self.count >= LONGEST_NUMBER {
            return;
        }

        self.window |= word_at(self.data, self.next) >> self.count;
        let loaded_bytes = (u64::BITS - 1 - self.count) / 8;
        self.next += loaded_bytes as usize;
        self.count += 8 * loaded_bytes;
    }

    /// The next `count` bits, of which there must be as many.
    #[inline(always)]
    pub fn peek(&self, count: u32) -> usize {
        (self.window >> (u64::BITS - count)) as usize
    }

    #[inline(always)]
    pub fn skip(&mut self, count: u32) {
        self.window <<= count;
        self.count -= count;
    }

    /// Reads a number of `count` bits, at least one and at most 24.
    #[inline(always)]
    pub fn number(&mut self, count: u32) -> usize {
        self.refill();
        let number = self.peek(count);
        self.skip(count);

        number
    }

    /// How many bits lie before the next one.
    pub fn position(&self) -> usize {
        8 * self.next - self.count as usize
    }
}

#[derive(Default)]
pub(super) struct BitWriter {
    bytes: Vec<u8>,
    /// The bits that do not fill a byte yet.
    started: u64,
    started_count: usize,
}

impl BitWriter {
    pub fn after(bytes: &[u8]) -> Self {
        Self { bytes: bytes.to_vec(), ..Self::default() }
    }

    /// Adds the lowest `count` bits of `value`, at least one and at most 56.
    pub fn push(&mut self, value: u64, count: usize) {
        let bits = self.started << count | value;
        let bit_count = self.started_count + count;
        let from_the_top = bits << (64 - bit_count);
        self.bytes.extend_from_slice(&from_the_top.to_be_bytes()[..bit_count / 8]);
        self.started_count = bit_count % 8;
        self.started = bits & ((1 << self.started_count) - 1);
    }

    /// Adds the bits of `data` that lie in `range`.
    pub fn copy(&mut self, data: &[u8], range: Range<usize>) {
        for position in range.clone().step_by(COPIED_AT_ONCE) {
            let count = COPIED_AT_ONCE.min(range.end - position);
            self.push(bits_at(data, position, count), count);
        }
    }

    /// Adds the end of a stream with the given checksum, and fills the last byte with zeros.
    pub fn end_stream(&mut self, checksum: u32) {
        self.push(END_MAGIC, MAGIC_BITS);
        self.push(u64::from(checksum), CHECKSUM_BITS);

        if self.started_count > 0 {
            self.push(0, 8 - self.started_count);
        }
    }

    /// The bytes that are complete.
    pub fn take_bytes(&mut self) -> Vec<u8> {
        mem::take(&mut self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_are_copied_from_any_place_to_any_place() {
        let data: Vec<u8> = (0..100u32).map(|index| (index * 77 / 8) as u8).collect();

        for (skipped, start, length) in [(0, 0, 800), (3, 0, 797), (1, 13, 500), (7, 8, 57), (5, 791, 9), (2, 9, 0)] {
            let mut writer = BitWriter::default();
            writer.push(1, skipped + 1);
            writer.copy(&data, start..start + length);
            writer.push(1, 1);
            writer.push(0, 16);
            let bytes = writer.take_bytes();

            assert_eq!(bits_at(&bytes, 0, skipped + 1), 1);

            for bit in 0..length {
                assert_eq!(bits_at(&bytes, skipped + 1 + bit, 1), bits_at(&data, start + bit, 1), "bit {bit}");
            }

            assert_eq!(bits_at(&bytes, skipped + 1 + length, 1), 1);
        }
    }
}
