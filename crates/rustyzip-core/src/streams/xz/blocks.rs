use std::io::{self, BufRead, Read};

use super::block::{Block, BlockReader, PackedBlock};
use super::block_header::BlockHeader;
use super::checksum::ChecksumKind;
use super::container::{
    ALIGNMENT, BlockRecord, BlockSizes, LIST_OF_BLOCKS, STREAM_HEADER_SIZE, padding, stream_end, stream_header,
};
use super::source::{AfterPadding, Source};
use super::{damaged, not_supported};

/// Finds the blocks of a file, and checks what stands around them.
pub(super) struct Blocks<R> {
    source: Source<R>,
    /// The part of the file that the next block is in.
    stream: Stream,
}

/// A file may consist of several of these.
struct Stream {
    checksum: ChecksumKind,
    /// The blocks so far. The end of the stream has to list the same.
    blocks: Vec<BlockRecord>,
}

impl Stream {
    fn start(source: &mut Source<impl Read>) -> io::Result<Self> {
        let header = source.read_bytes(STREAM_HEADER_SIZE)?;

        let flags = [header[6], header[7]];
        if header != stream_header(flags) {
            return Err(damaged());
        }

        let checksum = ChecksumKind::from_flags(flags).ok_or_else(not_supported)?;

        Ok(Self { checksum, blocks: Vec::new() })
    }

    fn end(&self) -> Vec<u8> {
        stream_end(self.checksum.flags(), &self.blocks)
    }
}

impl<R: BufRead> Blocks<R> {
    pub fn new(file: R) -> io::Result<Self> {
        let mut source = Source::new(file);
        let stream = Stream::start(&mut source)?;

        Ok(Self { source, stream })
    }

    /// Passes over everything up to the data of the next block. There is none at the end of the
    /// file.
    pub fn next_block(&mut self) -> io::Result<Option<Block>> {
        loop {
            let size_code = self.source.peek()?;
            if size_code != LIST_OF_BLOCKS {
                let header = self.source.read_bytes((usize::from(size_code) + 1) * ALIGNMENT)?;

                return Ok(Some(Block { header: BlockHeader::parse(&header)?, checksum: self.stream.checksum }));
            }

            self.source.expect(&self.stream.end())?;

            if self.source.skip_padding()? == AfterPadding::End {
                return Ok(None);
            }

            self.stream = Stream::start(&mut self.source)?;
        }
    }

    /// Reads a whole block, or what there is of it if the file ends too early.
    pub fn load(&mut self, block: Block, sizes: BlockSizes) -> io::Result<PackedBlock> {
        let size = sizes.packed + padding(sizes.packed) as u64 + block.checksum.size();
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size as usize)?;
        self.source.by_ref().take(size).read_to_end(&mut bytes)?;
        self.stream.blocks.push(BlockRecord::new(block.header.size, sizes, block.checksum));

        Ok(PackedBlock { block, sizes, bytes })
    }

    pub fn open<'r>(&self, block: Block) -> io::Result<BlockReader<'r, R>>
    where
        R: 'r,
    {
        BlockReader::new(block, self.source.clone())
    }

    /// Ends a block whose data was read.
    pub fn close(&mut self, block: BlockReader<R>) -> io::Result<()> {
        self.stream.blocks.push(block.finish()?);

        Ok(())
    }
}
