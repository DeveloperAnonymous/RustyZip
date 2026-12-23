//! BCJ2, a filter that takes the targets of calls and jumps out of x86 programs. They pack
//! better in streams of their own than among the other instructions.

use std::ops::Range;

use rustyzip_lzma::{EVEN_ODDS, Piece, Probability, Properties, RangeEncoder, Supply};

use super::recipe::{Coder, PackedFile};
use crate::error::{Error, Result};

const CALL: u8 = 0xE8;
const JUMP: u8 = 0xE9;
/// With this byte before it, any from 0x80 to 0x8F is a jump that depends on a condition.
const LONG_OPCODE: u8 = 0x0F;
const TARGET_SIZE: usize = 4;
const BRANCH_SIZE: usize = 1 + TARGET_SIZE;
/// Hardly any branch goes farther. What seems to is not one.
const LONGEST_JUMP: u32 = 64 << 20;

/// Targets are numbers of four bytes.
pub(crate) const TARGET_PROPERTIES: Properties =
    Properties { literal_context_bits: 0, literal_position_bits: 2, position_bits: 2 };

/// Puts the four streams together again.
pub(crate) fn coder() -> Coder {
    Coder { id: &[0x03, 0x03, 0x01, 0x1B], properties: Vec::new(), inputs: 4 }
}

/// What was taken out of the programs of a folder.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Branches {
    pub calls: Vec<u8>,
    pub jumps: Vec<u8>,
    /// Says for all that looks like a branch whether its target was taken out.
    pub decisions: Vec<u8>,
}

impl Branches {
    /// How much smaller the programs are without their targets.
    pub fn size(&self) -> u64 {
        (self.calls.len() + self.jumps.len()) as u64
    }
}

/// A folder of programs without the targets of their branches.
#[derive(Debug)]
pub(crate) struct SplitFolder {
    pub files: Vec<PackedFile>,
    pub branches: Branches,
}

/// Passes on the programs that another supply has, and keeps the targets of their branches
/// until the end of each folder.
pub(crate) struct BranchSplitter<S> {
    supply: S,
    /// The sizes of the files in the folders after this one.
    file_sizes: std::vec::IntoIter<Vec<u64>>,
    splitter: Splitter,
    /// The start of a branch that goes on in the next data.
    held: Vec<u8>,
}

impl<S> BranchSplitter<S> {
    /// `file_sizes` are those of the files in each folder. Wrong ones only make the filter find
    /// fewer branches.
    pub fn new(supply: S, file_sizes: Vec<Vec<u64>>) -> Self {
        let mut file_sizes = file_sizes.into_iter();
        let splitter = Splitter::new(file_sizes.next().unwrap_or_default());

        Self { supply, file_sizes, splitter, held: Vec::new() }
    }

    fn end_folder(&mut self, files: Vec<PackedFile>) -> SplitFolder {
        let next = Splitter::new(self.file_sizes.next().unwrap_or_default());
        let branches = std::mem::replace(&mut self.splitter, next).finish();

        SplitFolder { files, branches }
    }
}

impl<S: Supply<Note = Vec<PackedFile>, Error = Error>> Supply for BranchSplitter<S> {
    type Note = SplitFolder;
    type Error = Error;

    fn fill(&mut self, space: &mut [u8]) -> Result<Vec<Piece<SplitFolder>>> {
        let held = std::mem::take(&mut self.held);
        space[..held.len()].copy_from_slice(&held);
        let pieces = self.supply.fill(&mut space[held.len()..])?;
        let mut split = Vec::with_capacity(pieces.len());
        let mut cursor = Cursor { data: space, read: 0, written: 0 };
        let mut end = held.len();

        for Piece { length, ending } in pieces {
            end += length;
            let start = cursor.written;
            self.splitter.split(&mut cursor, end);
            let ending = ending.map(|files| {
                self.splitter.copy_rest(&mut cursor, end);

                self.end_folder(files)
            });
            split.push(Piece { length: cursor.written - start, ending });
        }

        self.held = cursor.data[cursor.read..end].to_vec();

        Ok(split)
    }
}

/// Data that is replaced by what is left of it, which is never more than was read.
struct Cursor<'d> {
    data: &'d mut [u8],
    read: usize,
    written: usize,
}

/// One for the jumps with a condition, one for those without, and one for calls after each
/// possible byte.
const CONTEXTS: usize = 2 + 256;

struct Splitter {
    encoder: RangeEncoder,
    odds: [Probability; CONTEXTS],
    calls: Vec<u8>,
    jumps: Vec<u8>,
    previous: u8,
    /// How much of the folder was read, and where in it the current file is.
    position: u64,
    file: Range<u64>,
    sizes: std::vec::IntoIter<u64>,
}

impl Splitter {
    fn new(sizes: Vec<u64>) -> Self {
        Self {
            encoder: RangeEncoder::default(),
            odds: [EVEN_ODDS; CONTEXTS],
            calls: Vec::new(),
            jumps: Vec::new(),
            previous: 0,
            position: 0,
            file: 0..0,
            sizes: sizes.into_iter(),
        }
    }

    /// Splits the data up to `end`. A branch that is cut off there stays unread.
    fn split(&mut self, cursor: &mut Cursor, end: usize) {
        while cursor.read < end {
            let Some(context) = self.context(cursor) else {
                self.keep_byte(cursor);
                continue;
            };

            let Some(distance) = cursor.data[cursor.read + 1..end].first_chunk() else {
                return;
            };

            let distance = u32::from_le_bytes(*distance);
            let target = self.likely_target(distance);
            self.encoder.encode(&mut self.odds[context], u32::from(target.is_some()));
            self.keep_byte(cursor);

            if let Some(target) = target {
                self.take_out(target, distance);
                cursor.read += TARGET_SIZE;
            }
        }
    }

    /// Goes to the end of the folder, where whatever looks like a branch is too short for one.
    fn copy_rest(&mut self, cursor: &mut Cursor, end: usize) {
        while cursor.read < end {
            if let Some(context) = self.context(cursor) {
                self.encoder.encode(&mut self.odds[context], 0);
            }

            self.keep_byte(cursor);
        }
    }

    /// Whether the next byte looks like a branch, and which odds belong to it.
    fn context(&self, cursor: &Cursor) -> Option<usize> {
        match cursor.data[cursor.read] {
            CALL => Some(2 + usize::from(self.previous)),
            JUMP => Some(1),
            0x80..=0x8F if self.previous == LONG_OPCODE => Some(0),
            _ => None,
        }
    }

    fn keep_byte(&mut self, cursor: &mut Cursor) {
        self.previous = cursor.data[cursor.read];
        self.position += 1;
        cursor.data[cursor.written] = self.previous;
        cursor.written += 1;
        cursor.read += 1;
    }

    /// Where the next instruction leads to, unless it can hardly be a branch.
    fn likely_target(&mut self, distance: u32) -> Option<u32> {
        while self.position >= self.file.end {
            let start = self.file.end;
            self.file = start..start + self.sizes.next().unwrap_or(u64::MAX - start);
        }

        let end = self.position + BRANCH_SIZE as u64;
        let target = end.wrapping_add_signed(i64::from(distance as i32));
        let is_short = distance.wrapping_add(LONGEST_JUMP) < 2 * LONGEST_JUMP;

        (is_short && self.file.contains(&target)).then_some(target as u32)
    }

    fn take_out(&mut self, target: u32, distance: u32) {
        let targets = if self.previous == CALL { &mut self.calls } else { &mut self.jumps };
        targets.extend(target.to_be_bytes());
        self.previous = (distance >> 24) as u8;
        self.position += TARGET_SIZE as u64;
    }

    fn finish(mut self) -> Branches {
        Branches { decisions: self.encoder.finish().to_vec(), calls: self.calls, jumps: self.jumps }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use lzma_rust2::filter::bcj2::Bcj2Reader;

    use super::*;
    use crate::sevenzip::test_supply::{branches, run_filter};

    fn split(programs: &[u8], part_size: usize) -> (Vec<u8>, Branches) {
        let file_sizes = vec![vec![programs.len() as u64]];
        let (rest, folder) = run_filter(programs, part_size, |parts| BranchSplitter::new(parts, file_sizes));

        (rest, folder.branches)
    }

    fn join(rest: &[u8], branches: &Branches, size: usize) -> Vec<u8> {
        let streams = vec![rest, &branches.calls, &branches.jumps, &branches.decisions];
        let mut programs = Vec::new();
        Bcj2Reader::try_new(streams, size as u64).unwrap().read_to_end(&mut programs).unwrap();

        programs
    }

    #[test]
    fn programs_survive_however_they_are_cut() {
        let programs = branches();
        let whole = split(&programs, programs.len());
        assert!(!whole.1.calls.is_empty() && !whole.1.jumps.is_empty());

        for part_size in [1, 2, 7, 1000] {
            assert_eq!(split(&programs, part_size), whole, "parts of {part_size}");
        }

        assert_eq!(join(&whole.0, &whole.1, programs.len()), programs);
    }

    #[test]
    fn a_branch_that_is_cut_off_at_the_end_stays() {
        for length in 1..=BRANCH_SIZE {
            let program = &[CALL, 0, 0, 0, 0][..length];
            let (rest, branches) = split(program, length);

            assert_eq!(join(&rest, &branches, length), program);
        }
    }
}
