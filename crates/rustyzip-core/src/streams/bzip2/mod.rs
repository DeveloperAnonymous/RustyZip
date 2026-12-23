//! A bzip2 file holds streams, and a stream holds blocks. All blocks are packed on their own, so
//! that they can be packed and unpacked side by side, but they may start at any bit.

mod bits;
mod blocks;
mod codes;
mod cutter;
mod decoder;
mod runs;
mod sorted;

use std::io::{self, BufReader, Read, Write};
use std::ops::Range;

use bzip2::Compression;
use bzip2::write::BzEncoder;

use crate::error::Result;
use crate::levels::bzip2_level;

use bits::{BitWriter, bits_at};
pub(super) use blocks::Blocks;
use cutter::BlockCutter;

use super::StreamSettings;
use super::pieces::{PieceCodec, Pieces, Unpacked, pack_pieces};
use super::read_ahead::ChunkReader;

/// A digit follows, which says how large the blocks are.
const STREAM_MAGIC: &[u8; 3] = b"BZh";
const STREAM_START_BITS: usize = 32;
/// The digits of pi. A checksum of the data follows.
const BLOCK_MAGIC: u64 = 0x3141_5926_5359;
/// The digits of the square root of pi. A checksum of the checksums follows.
const END_MAGIC: u64 = 0x1772_4538_5090;
const MAGIC_BITS: usize = 48;
const CHECKSUM_BITS: usize = 32;

/// The checksum of a stream, after another block with the checksum `block`.
fn combined(stream: u32, block: u32) -> u32 {
    stream.rotate_left(1) ^ block
}

fn stream_start(block_size: u8) -> [u8; 4] {
    let [first, second, third] = *STREAM_MAGIC;

    [first, second, third, b'0' + block_size]
}

pub(super) fn encode<W: Write>(data: ChunkReader, output: W, settings: StreamSettings) -> Result<()> {
    let StreamSettings { level, threads, .. } = settings;
    let block_size = bzip2_level(level) as u8;
    let mut cutter = BlockCutter::new(block_size);
    let mut stream = StreamWriter::new(output, block_size);
    let codec = PieceCodec { level, threads, pack: pack_block };
    pack_pieces(data, codec, (|data| cutter.next_block(data), |packed| stream.add(&packed)))?;

    Ok(stream.finish()?)
}

/// Gives a stream with a single block, or with none if there is no data.
fn pack_block(data: &[u8], level: u8) -> io::Result<Vec<u8>> {
    let mut encoder = BzEncoder::new(Vec::new(), Compression::new(bzip2_level(level)));
    encoder.write_all(data)?;

    encoder.finish()
}

/// Unpacks one block after another, on the thread that reads the data.
pub(crate) struct Bzip2Reader<R> {
    blocks: Blocks<BufReader<R>>,
    current: Unpacked,
}

impl<R: Read> Bzip2Reader<R> {
    pub fn new(packed: R) -> Self {
        Self { blocks: Blocks::new(BufReader::new(packed)), current: Box::new(io::empty()) }
    }
}

impl<R: Read> Read for Bzip2Reader<R> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        loop {
            let read = self.current.read(space)?;
            if read > 0 || space.is_empty() {
                return Ok(read);
            }

            let Some(block) = self.blocks.next_piece()? else {
                return Ok(0);
            };
            self.current = Blocks::<BufReader<R>>::unpack(block);
        }
    }
}

/// Puts the blocks of many streams into a single one.
struct StreamWriter<W> {
    output: W,
    bits: BitWriter,
    checksum: u32,
}

impl<W: Write> StreamWriter<W> {
    fn new(output: W, block_size: u8) -> Self {
        Self { output, bits: BitWriter::after(&stream_start(block_size)), checksum: 0 }
    }

    fn add(&mut self, stream: &[u8]) -> io::Result<()> {
        let block = only_block(stream);
        if !block.is_empty() {
            let checksum = bits_at(stream, block.start + MAGIC_BITS, CHECKSUM_BITS) as u32;
            self.checksum = combined(self.checksum, checksum);
            self.bits.copy(stream, block);
        }

        self.output.write_all(&self.bits.take_bytes())
    }

    fn finish(mut self) -> io::Result<()> {
        self.bits.end_stream(self.checksum);

        self.output.write_all(&self.bits.take_bytes())
    }
}

/// Where the block of a stream lies, in bits.
fn only_block(stream: &[u8]) -> Range<usize> {
    let end = (0..u8::BITS as usize)
        .map(|padding| stream.len() * 8 - padding - CHECKSUM_BITS - MAGIC_BITS)
        .find(|end| bits_at(stream, *end, MAGIC_BITS) == END_MAGIC)
        .expect("a stream has an end");

    let checksum = |position| bits_at(stream, position + MAGIC_BITS, CHECKSUM_BITS);
    let is_single = end == STREAM_START_BITS || checksum(STREAM_START_BITS) == checksum(end);
    assert!(is_single, "the data of a stream fits into one block");

    STREAM_START_BITS..end
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use bzip2::read::BzDecoder;

    use super::super::read_ahead::with_chunks;
    use super::*;
    use crate::progress::Progress;
    use crate::test_data::noise;

    fn packed(data: &[u8], level: u8) -> Vec<u8> {
        let progress = Progress::default();
        let settings = StreamSettings { level, threads: 4, dictionary_size: None, progress: &progress };
        let mut output = Vec::new();
        with_chunks(data, |chunks| encode(chunks, &mut output, settings)).unwrap();

        output
    }

    #[test]
    fn all_blocks_come_in_one_stream() {
        let runs: Vec<u8> = (0..400_000u32).map(|index| (index / (1 + index % 7)) as u8).collect();
        let data = [&noise(250_000)[..], &vec![0; 30_000_000], &runs, b"the end"].concat();

        for level in [1, 5] {
            let mut unpacked = Vec::new();
            BzDecoder::new(&packed(&data, level)[..]).read_to_end(&mut unpacked).unwrap();

            assert!(unpacked == data, "level {level}");
        }
    }

    #[test]
    fn blocks_are_read_one_after_another() {
        let data = noise(300_000);
        let mut unpacked = Vec::new();
        Bzip2Reader::new(&packed(&data, 1)[..]).read_to_end(&mut unpacked).unwrap();

        assert!(unpacked == data);
    }

    #[test]
    fn no_data_makes_an_empty_stream() {
        assert_eq!(packed(b"", 5), pack_block(b"", 5).unwrap());
    }
}
