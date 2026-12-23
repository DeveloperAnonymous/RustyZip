use std::io::{Seek, SeekFrom, Write};
use std::mem;

use rustyzip_lzma::{Cancelled, Packed, Piece, StreamSettings as LzmaSettings, Supply, dictionary_for};

use crate::error::{Error, Result};
use crate::lzma2::{Workload, dictionary_size, stream_settings};
use crate::streams::StreamSettings;
use crate::streams::read_ahead::ChunkReader;
use crate::streams::tally::Tally;

use super::checksum::{ChecksumKind, crc64};
use super::container::{BlockRecord, BlockSizes, block_end, block_header, stream_end, stream_header};

/// Of a level that never starts over, which makes a single block.
const NO_LIMIT: usize = usize::MAX;
const CHECKSUM: ChecksumKind = ChecksumKind::Crc64;

pub(crate) fn encode<W: Write + Seek>(data: ChunkReader, output: W, settings: StreamSettings) -> Result<()> {
    let StreamSettings { level, threads, .. } = settings;
    let dictionary_size = settings.dictionary_size.unwrap_or_else(|| dictionary_size(level));
    let size = data.expected_size.max(1);
    let lzma = stream_settings(Workload { level, dictionary_size, threads, size, largest_stream: size });

    encode_blocks(data, output, lzma)
}

/// Each part that the encoder would start over for makes a block of its own.
fn encode_blocks<W: Write + Seek>(data: ChunkReader, output: W, settings: LzmaSettings) -> Result<()> {
    let block_size = settings.block;
    let lzma = LzmaSettings { block: NO_LIMIT, ..settings };
    let (dictionary_code, _) = dictionary_for(lzma.reach as u64);

    let tally = data.tally;
    let mut file = XzWriter {
        output,
        tally,
        dictionary_code,
        tells_sizes: block_size != NO_LIMIT,
        block: None,
        records: Vec::new(),
    };
    file.output.write_all(&stream_header(CHECKSUM.flags()))?;

    let supply = BlockSupply { data, block_size, block: DataBlock::default() };
    let report = |bytes: usize| {
        tally.add_encoded(bytes as u64);

        if tally.progress.is_cancelled() { Err(Cancelled) } else { Ok(()) }
    };
    rustyzip_lzma::encode(&lzma, supply, &report, |packed| file.write(packed))?;

    file.finish()
}

/// Cuts the data into the blocks of the file. Every block ends with the CRC64 of its data.
struct BlockSupply<'a> {
    data: ChunkReader<'a>,
    block_size: usize,
    block: DataBlock,
}

/// What the current block holds so far.
#[derive(Default)]
struct DataBlock {
    size: usize,
    checksum: u64,
}

impl DataBlock {
    fn add(&mut self, data: &[u8]) {
        self.size += data.len();
        self.checksum = crc64(data, self.checksum);
    }

    /// Ends the block and starts a new one. Returns the checksum.
    fn end(&mut self) -> u64 {
        mem::take(self).checksum
    }
}

impl Supply for BlockSupply<'_> {
    type Note = u64;
    type Error = Error;

    fn fill(&mut self, space: &mut [u8]) -> Result<Vec<Piece<u64>>> {
        let filled = self.data.fill(space)?;
        let is_end_of_data = filled < space.len();
        let mut pieces = Vec::new();

        let mut rest = &space[..filled];
        while !rest.is_empty() {
            let room = self.block_size - self.block.size;
            let (part, after) = rest.split_at(room.min(rest.len()));
            self.block.add(part);
            let ending = (self.block.size == self.block_size).then(|| self.block.end());
            pieces.push(Piece { length: part.len(), ending });
            rest = after;
        }

        if is_end_of_data && self.block.size > 0 {
            let ending = Some(self.block.end());
            match pieces.last_mut() {
                Some(last) => last.ending = ending,
                None => pieces.push(Piece { length: 0, ending }),
            }
        }

        Ok(pieces)
    }
}

struct XzWriter<'a, W> {
    output: W,
    tally: &'a Tally<'a>,
    dictionary_code: u8,
    /// Only blocks that tell their sizes can be unpacked side by side.
    tells_sizes: bool,
    block: Option<PackedBlock>,
    records: Vec<BlockRecord>,
}

/// The block that is being written.
struct PackedBlock {
    start: u64,
    header_size: u64,
    sizes: BlockSizes,
}

impl<W: Write + Seek> XzWriter<'_, W> {
    fn write(&mut self, packed: Packed<u64>) -> Result<()> {
        let mut block = match self.block.take() {
            Some(block) => block,
            None => self.start_block()?,
        };
        let size = packed.source.length as u64;
        self.output.write_all(&packed.bytes)?;
        block.sizes.packed += packed.bytes.len() as u64;
        block.sizes.unpacked += size;
        self.tally.add_packed(size);

        match packed.source.ending {
            Some(checksum) => self.end_block(block, checksum),
            None => {
                self.block = Some(block);

                Ok(())
            }
        }
    }

    fn start_block(&mut self) -> Result<PackedBlock> {
        let start = self.output.stream_position()?;
        let header = self.header(BlockSizes::default());
        self.output.write_all(&header)?;

        Ok(PackedBlock { start, header_size: header.len() as u64, sizes: BlockSizes::default() })
    }

    fn header(&self, sizes: BlockSizes) -> Vec<u8> {
        block_header(self.dictionary_code, self.tells_sizes.then_some(sizes))
    }

    fn end_block(&mut self, block: PackedBlock, checksum: u64) -> Result<()> {
        let PackedBlock { start, header_size, sizes } = block;
        self.output.write_all(&block_end(sizes.packed, &checksum.to_le_bytes()))?;
        self.records.push(BlockRecord::new(header_size, sizes, CHECKSUM));

        if self.tells_sizes {
            let end = self.output.stream_position()?;
            self.output.seek(SeekFrom::Start(start))?;
            self.output.write_all(&self.header(sizes))?;
            self.output.seek(SeekFrom::Start(end))?;
        }

        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.output.write_all(&stream_end(CHECKSUM.flags(), &self.records))?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use liblzma::read::XzDecoder;
    use liblzma::stream::{MtStreamBuilder, Stream};

    use super::*;
    use crate::streams::read_ahead::with_chunks;

    const BLOCK_SIZE: usize = 100_000;
    const DICTIONARY_SIZE: u32 = 1 << 20;

    fn sample(size: usize) -> Vec<u8> {
        (0..size).map(|index| (index / 7 % 251) as u8 ^ (index % 11) as u8).collect()
    }

    fn pack(data: &[u8], block: usize) -> Vec<u8> {
        let size = data.len().max(1) as u64;
        let workload = Workload { level: 1, dictionary_size: DICTIONARY_SIZE, threads: 4, size, largest_stream: size };
        let settings = LzmaSettings { block, ..stream_settings(workload) };
        let mut file = Cursor::new(Vec::new());
        with_chunks(data, |chunks| encode_blocks(chunks, &mut file, settings)).unwrap();

        file.into_inner()
    }

    fn unpack(file: &[u8], stream: Stream) -> Vec<u8> {
        let mut data = Vec::new();
        XzDecoder::new_stream(file, stream).read_to_end(&mut data).unwrap();

        data
    }

    #[test]
    fn liblzma_reads_every_number_of_blocks() {
        for size in [0, 1, BLOCK_SIZE - 1, BLOCK_SIZE, BLOCK_SIZE + 1, 5 * BLOCK_SIZE, 40 * BLOCK_SIZE + 3] {
            let data = sample(size);

            for block in [BLOCK_SIZE, NO_LIMIT] {
                let file = pack(&data, block);
                let one_thread = Stream::new_stream_decoder(u64::MAX, 0).unwrap();
                let many_threads = MtStreamBuilder::new()
                    .threads(4)
                    .memlimit_threading(u64::MAX)
                    .memlimit_stop(u64::MAX)
                    .decoder()
                    .unwrap();

                assert!(unpack(&file, one_thread) == data, "{size} bytes in blocks of {block}");
                assert!(unpack(&file, many_threads) == data, "{size} bytes in blocks of {block}, on many threads");
            }
        }
    }

    #[test]
    fn blocks_tell_their_sizes_unless_there_is_only_one() {
        let has_both_sizes = |file: &[u8]| file[13] == 0xC0;

        assert!(has_both_sizes(&pack(&sample(10), BLOCK_SIZE)));
        assert!(!has_both_sizes(&pack(&sample(10), NO_LIMIT)));
    }
}
