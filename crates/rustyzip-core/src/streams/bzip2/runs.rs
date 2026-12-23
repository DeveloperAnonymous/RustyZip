//! Data in which a count follows every four equal bytes, to say how many more of them there are.

use std::io::{self, ErrorKind, Read};

use crc32fast::Hasher;

const COUNTED_BYTES: usize = 4;

/// Gives the data without the counts, and fails at its end if it has another checksum.
pub(super) struct CountedRuns {
    coded: Vec<u8>,
    /// How much of the coded data was read, and where the next count is.
    position: usize,
    next_count: usize,
    /// How often the last byte is still to be repeated.
    repeats: usize,
    checksum: Checksum,
    expected_checksum: u32,
}

impl CountedRuns {
    pub fn new(coded: Vec<u8>, expected_checksum: u32) -> Self {
        let next_count = find_count(&coded, 0);

        Self { coded, position: 0, next_count, repeats: 0, checksum: Checksum::default(), expected_checksum }
    }

    /// Fills the start of `space` with the rest of a run or with what comes before the next count.
    fn read_part(&mut self, space: &mut [u8]) -> usize {
        if self.repeats == 0 && self.position == self.next_count {
            self.read_count();
        }

        if self.repeats > 0 {
            let size = self.repeats.min(space.len());
            space[..size].fill(self.coded[self.position - 2]);
            self.repeats -= size;

            return size;
        }

        let size = space.len().min(self.next_count - self.position);
        space[..size].copy_from_slice(&self.coded[self.position..][..size]);
        self.position += size;

        size
    }

    fn read_count(&mut self) {
        if let Some(count) = self.coded.get(self.position) {
            self.repeats = usize::from(*count);
            self.position += 1;
            self.next_count = find_count(&self.coded, self.position);
        }
    }
}

/// Where the first count behind `start` is, or the end if there is none.
fn find_count(coded: &[u8], start: usize) -> usize {
    let run = coded[start..].windows(COUNTED_BYTES).position(|bytes| {
        let bytes = u32::from_ne_bytes(bytes.try_into().expect("a window is four bytes long"));

        bytes == bytes.rotate_left(u8::BITS)
    });

    run.map_or(coded.len(), |run| start + run + COUNTED_BYTES)
}

impl Read for CountedRuns {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;

        loop {
            let size = self.read_part(&mut space[filled..]);
            if size == 0 {
                break;
            }

            filled += size;
        }

        self.checksum.add(&space[..filled]);

        let is_at_end = filled == 0 && !space.is_empty();
        if is_at_end && self.checksum.value() != self.expected_checksum {
            return Err(ErrorKind::InvalidData.into());
        }

        Ok(filled)
    }
}

/// It is that of zip files, but takes the bits of each byte in the opposite order.
#[derive(Default)]
struct Checksum(Hasher);

impl Checksum {
    fn add(&mut self, data: &[u8]) {
        let mut reversed = [0; 4 << 10];
        for part in data.chunks(reversed.len()) {
            for (target, byte) in reversed.iter_mut().zip(part) {
                *target = byte.reverse_bits();
            }

            self.0.update(&reversed[..part.len()]);
        }
    }

    fn value(&self) -> u32 {
        self.0.clone().finalize().reverse_bits()
    }
}

#[cfg(test)]
mod tests {
    use super::super::bits::bits_at;
    use super::super::{CHECKSUM_BITS, MAGIC_BITS, STREAM_START_BITS, pack_block};
    use super::*;

    const CODED: [u8; 27] = [1, 1, 1, 1, 0, 2, 2, 2, 2, 3, 5, 6, 6, 6, 6, 255, 6, 6, 6, 6, 1, 7, 7, 7, 8, 8, 8];

    fn data() -> Vec<u8> {
        [vec![1; 4], vec![2; 7], vec![5], vec![6; 264], vec![7; 3], vec![8; 3]].concat()
    }

    fn checksum(data: &[u8]) -> u32 {
        bits_at(&pack_block(data, 5).unwrap(), STREAM_START_BITS + MAGIC_BITS, CHECKSUM_BITS) as u32
    }

    #[test]
    fn counts_become_runs_however_much_is_read() {
        let data = data();

        for size in [1, 2, 3, 100, 1000] {
            let mut runs = CountedRuns::new(CODED.to_vec(), checksum(&data));
            let mut space = vec![0; size];
            let mut unpacked = Vec::new();

            while let count @ 1.. = runs.read(&mut space).unwrap() {
                unpacked.extend_from_slice(&space[..count]);
            }

            assert_eq!(unpacked, data, "{size} bytes at a time");
        }
    }

    #[test]
    fn a_wrong_checksum_comes_after_the_data() {
        let mut runs = CountedRuns::new(CODED.to_vec(), checksum(&data()) ^ 1);
        let mut unpacked = Vec::new();
        let failure = runs.read_to_end(&mut unpacked).unwrap_err();

        assert_eq!(failure.kind(), ErrorKind::InvalidData);
        assert_eq!(unpacked, data());
    }
}
