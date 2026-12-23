use std::io::{self, Cursor, Read};

use rustyzip_lzma::Lzma2Decoder;

use super::block_header::BlockHeader;
use super::checksum::{Checksum, ChecksumKind};
use super::container::{BlockRecord, BlockSizes, block_end};
use super::damaged;
use super::source::Source;
use crate::filters::Restored;

#[derive(Debug)]
pub(super) struct Block {
    pub header: BlockHeader,
    pub checksum: ChecksumKind,
}

/// A block that can be unpacked without the rest of the file.
pub(in crate::streams) struct PackedBlock {
    pub(super) block: Block,
    pub(super) sizes: BlockSizes,
    pub(super) bytes: Vec<u8>,
}

impl PackedBlock {
    /// Gives what can be unpacked, and whether that is the whole block.
    pub fn unpack(self) -> (Vec<u8>, io::Result<()>) {
        let mut data = Vec::new();
        let unpacked = self.unpack_into(&mut data);

        (data, unpacked)
    }

    fn unpack_into(self, data: &mut Vec<u8>) -> io::Result<()> {
        data.try_reserve_exact(self.sizes.unpacked as usize)?;
        let mut block = BlockReader::new(self.block, Source::new(Cursor::new(self.bytes)))?;
        let one_too_many = self.sizes.unpacked + 1;
        block.by_ref().take(one_too_many).read_to_end(data)?;
        block.finish()?;

        Ok(())
    }
}

/// The data of a block.
pub(super) struct BlockReader<'r, R> {
    block: Block,
    source: Source<R>,
    start: u64,
    data: Box<dyn Read + 'r>,
    size: u64,
    checksum: Checksum,
}

impl<'r, R: Read + 'r> BlockReader<'r, R> {
    pub fn new(block: Block, source: Source<R>) -> io::Result<Self> {
        let decoder = Lzma2Decoder::new(source.clone(), block.header.window_size() as usize)?;
        let filters = block.header.filters.iter();
        let data = filters
            .fold(Box::new(decoder) as Box<dyn Read + 'r>, |data, &filter| Box::new(Restored::new(data, Some(filter))));
        let checksum = Checksum::new(block.checksum);

        Ok(Self { start: source.position(), block, source, data, size: 0, checksum })
    }
}

impl<R: Read> BlockReader<'_, R> {
    /// Compares the data, all of which must have been read, with what the file says about it.
    pub fn finish(mut self) -> io::Result<BlockRecord> {
        let Block { header, checksum } = &self.block;
        let sizes = BlockSizes { packed: self.source.position() - self.start, unpacked: self.size };
        let is_as_told = header.packed.is_none_or(|size| size == sizes.packed)
            && header.unpacked.is_none_or(|size| size == sizes.unpacked);

        if !is_as_told {
            return Err(damaged());
        }

        self.source.expect(&block_end(sizes.packed, &self.checksum.into_bytes()))?;

        Ok(BlockRecord::new(header.size, sizes, *checksum))
    }
}

impl<R> Read for BlockReader<'_, R> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        let size = self.data.read(space)?;
        self.checksum.add(&space[..size]);
        self.size += size as u64;

        Ok(size)
    }
}
