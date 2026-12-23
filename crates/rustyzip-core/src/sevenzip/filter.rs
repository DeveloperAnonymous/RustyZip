//! Filters, which change programs and sound so that they are easier to pack.

use std::io::{self, Write};

use lzma_rust2::filter::bcj::BcjWriter;
use lzma_rust2::filter::delta::DeltaWriter;
use rustyzip_lzma::{Piece, Properties, Supply};

use super::recipe::Coder;
use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    /// Calls in x86 programs say how far away their target is. The filter puts in where it is,
    /// which looks the same in all calls of a function.
    X86,
    Arm64,
    /// Takes the byte `distance` before it from each byte, which leaves little of a sound.
    Delta {
        distance: u8,
    },
}

impl Filter {
    pub fn coder(self) -> Coder {
        match self {
            Filter::X86 => Coder::new(&[0x03, 0x03, 0x01, 0x03], Vec::new()),
            Filter::Arm64 => Coder::new(&[0x0A], Vec::new()),
            Filter::Delta { distance } => Coder::new(&[0x03], vec![distance - 1]),
        }
    }

    /// The settings for data that is made of units of four or two bytes, if this is.
    pub fn properties(self) -> Properties {
        let unit = match self {
            Filter::X86 => 1,
            Filter::Arm64 => 4,
            Filter::Delta { distance } => distance,
        };

        match unit {
            _ if unit % 4 == 0 => Properties { literal_context_bits: 1, literal_position_bits: 2, position_bits: 2 },
            _ if unit % 2 == 0 => Properties { literal_context_bits: 2, literal_position_bits: 1, position_bits: 1 },
            _ => Properties::default(),
        }
    }

    fn writer(self) -> FilterWriter {
        match self {
            Filter::X86 => FilterWriter::Branches(BcjWriter::new_x86(Vec::new(), 0)),
            Filter::Arm64 => FilterWriter::Branches(BcjWriter::new_arm64(Vec::new(), 0)),
            Filter::Delta { distance } => {
                FilterWriter::Delta(Box::new(DeltaWriter::new(Vec::new(), usize::from(distance))))
            }
        }
    }
}

enum FilterWriter {
    Branches(BcjWriter<Vec<u8>>),
    Delta(Box<DeltaWriter<Vec<u8>>>),
}

impl FilterWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<&mut Vec<u8>> {
        match self {
            FilterWriter::Branches(writer) => {
                writer.write_all(data)?;
                Ok(writer.inner_mut())
            }
            FilterWriter::Delta(writer) => {
                writer.write_all(data)?;
                Ok(writer.inner_mut())
            }
        }
    }

    fn finish(self) -> io::Result<Vec<u8>> {
        match self {
            FilterWriter::Branches(writer) => writer.finish(),
            FilterWriter::Delta(writer) => Ok(writer.into_inner()),
        }
    }
}

/// How many bytes a filter may keep until it has seen the next ones.
const LARGEST_DELAY: usize = 4;
/// Fits into the fast memory of a processor core.
const CHUNK_SIZE: usize = 64 << 10;

/// Passes on what another supply has, filtered. Each stream is filtered by itself.
pub(crate) struct Filtered<S> {
    supply: S,
    filter: Filter,
    writer: FilterWriter,
}

impl<S> Filtered<S> {
    pub fn new(supply: S, filter: Filter) -> Self {
        Self { supply, filter, writer: filter.writer() }
    }

    fn end_stream(&mut self) -> io::Result<Vec<u8>> {
        std::mem::replace(&mut self.writer, self.filter.writer()).finish()
    }
}

impl<S: Supply<Error = Error>> Supply for Filtered<S> {
    type Note = S::Note;
    type Error = Error;

    /// Reads the data a little behind the start of `space`, so that the filtered data can take
    /// its place without ever catching up with it.
    fn fill(&mut self, space: &mut [u8]) -> Result<Vec<Piece<S::Note>>> {
        let mut pieces = self.supply.fill(&mut space[LARGEST_DELAY..])?;
        let mut read = LARGEST_DELAY;
        let mut written = 0;

        for piece in &mut pieces {
            let start = written;

            let end = read + piece.length;
            while read < end {
                let chunk = read..end.min(read + CHUNK_SIZE);
                read = chunk.end;
                let filtered = self.writer.write(&space[chunk])?;
                written = put(filtered, space, written);
                filtered.clear();
            }

            if piece.ending.is_some() {
                written = put(&self.end_stream()?, space, written);
            }

            piece.length = written - start;
        }

        Ok(pieces)
    }
}

/// Copies `data` to `space`, `position` bytes after its start, and gives the position after it.
fn put(data: &[u8], space: &mut [u8], position: usize) -> usize {
    let end = position + data.len();
    space[position..end].copy_from_slice(data);

    end
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use lzma_rust2::filter::bcj::BcjReader;
    use lzma_rust2::filter::delta::DeltaReader;

    use super::*;
    use crate::sevenzip::test_supply::{branches, run_filter};

    fn undo(filter: Filter, filtered: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        match filter {
            Filter::X86 => BcjReader::new_x86(filtered, 0).read_to_end(&mut data),
            Filter::Arm64 => BcjReader::new_arm64(filtered, 0).read_to_end(&mut data),
            Filter::Delta { distance } => DeltaReader::new(filtered, usize::from(distance)).read_to_end(&mut data),
        }
        .unwrap();

        data
    }

    #[test]
    fn data_survives_however_it_is_cut() {
        let data = branches();

        for filter in [Filter::X86, Filter::Arm64, Filter::Delta { distance: 4 }, Filter::Delta { distance: 255 }] {
            for part_size in [1, 3, 1000, data.len()] {
                let (filtered, _) = run_filter(&data, part_size, |parts| Filtered::new(parts, filter));

                assert_ne!(filtered, data, "{filter:?}");
                assert_eq!(undo(filter, &filtered), data, "{filter:?} in parts of {part_size}");
            }
        }
    }
}
