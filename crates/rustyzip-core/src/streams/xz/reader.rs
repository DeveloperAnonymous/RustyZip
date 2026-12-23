use std::io::{self, BufRead, Cursor, Read};

use super::block::{Block, BlockReader, PackedBlock};
use super::blocks::Blocks;
use crate::streams::pieces::{Failure, Pieces, Unpacked};

/// How much memory a block may take that is unpacked next to others.
const LARGEST_PIECE: u64 = 1 << 30;

/// An .xz file. Its blocks are pieces if they tell their sizes and are not too large. From the
/// first one that is no piece on, the file is unpacked in order.
pub(in crate::streams) struct XzFile<R> {
    blocks: Blocks<R>,
    next: Option<Block>,
}

impl<R: BufRead> XzFile<R> {
    pub fn new(file: R) -> io::Result<Self> {
        Ok(Self { blocks: Blocks::new(file)?, next: None })
    }

    /// Unpacks all blocks on the thread that reads them.
    pub fn in_order<'r>(self) -> io::Result<impl Read + 'r>
    where
        R: 'r,
    {
        let mut data = InOrder { blocks: self.blocks, current: None };
        data.current = data.next_block()?;

        Ok(data)
    }
}

impl<R: BufRead> Pieces for XzFile<R> {
    type Piece = PackedBlock;

    fn next_piece(&mut self) -> io::Result<Option<PackedBlock>> {
        let Some(block) = self.blocks.next_block()? else {
            return Ok(None);
        };

        match block.header.sizes().filter(|_| block.header.memory() <= LARGEST_PIECE) {
            Some(sizes) => self.blocks.load(block, sizes).map(Some),
            None => {
                self.next = Some(block);

                Ok(None)
            }
        }
    }

    fn memory(piece: &PackedBlock) -> u64 {
        piece.block.header.memory()
    }

    fn data_size(piece: &PackedBlock) -> u64 {
        piece.sizes.unpacked
    }

    fn unpack(piece: PackedBlock) -> Unpacked {
        match piece.unpack() {
            (data, Ok(())) => Box::new(Cursor::new(data)),
            (data, Err(error)) => Box::new(Cursor::new(data).chain(Failure::new(error))),
        }
    }

    fn unpack_rest<'r>(self) -> io::Result<Option<Box<dyn Read + 'r>>>
    where
        Self: 'r,
    {
        let Some(block) = self.next else {
            return Ok(None);
        };

        let current = Some(self.blocks.open(block)?);

        Ok(Some(Box::new(InOrder { blocks: self.blocks, current })))
    }
}

/// Unpacks a block while it is read, and then the next.
struct InOrder<'r, R> {
    blocks: Blocks<R>,
    /// `None` at the end, and after an error.
    current: Option<BlockReader<'r, R>>,
}

impl<'r, R: BufRead + 'r> InOrder<'r, R> {
    fn next_block(&mut self) -> io::Result<Option<BlockReader<'r, R>>> {
        self.blocks.next_block()?.map(|block| self.blocks.open(block)).transpose()
    }
}

impl<'r, R: BufRead + 'r> Read for InOrder<'r, R> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        if space.is_empty() {
            return Ok(0);
        }

        while let Some(mut block) = self.current.take() {
            let size = block.read(space)?;
            if size > 0 {
                self.current = Some(block);

                return Ok(size);
            }

            self.blocks.close(block)?;
            self.current = self.next_block()?;
        }

        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use liblzma::stream::{Check, Filters, LzmaOptions, MtStreamBuilder, Stream};
    use liblzma::write::XzEncoder;

    use super::super::container::{BlockSizes, block_header};
    use super::*;
    use crate::format::StreamCodec;
    use crate::progress::Progress;
    use crate::streams::loaded::Loaded;
    use crate::streams::pieces::PieceReader;
    use crate::streams::{DecoderSettings, decoder};

    const BLOCK_SIZE: usize = 100_000;
    const HEADER_OF_STREAM: usize = 12;

    /// Calls and small steps, so that every filter has something to change.
    fn sample(size: usize) -> Vec<u8> {
        let instruction = |number: u32| [0xE8, number as u8, (number >> 8) as u8 & 3, 0, 0x94, 0x90, 0x4B, 0x7F];

        (0..).flat_map(instruction).take(size).collect()
    }

    fn lzma2() -> Filters {
        let mut filters = Filters::new();
        filters.lzma2(&LzmaOptions::new_preset(1).unwrap());

        filters
    }

    fn packed_by(encoder: Stream, data: &[u8]) -> Vec<u8> {
        let mut writer = XzEncoder::new_stream(Vec::new(), encoder);
        io::Write::write_all(&mut writer, data).unwrap();

        writer.finish().unwrap()
    }

    /// A single block that does not tell its size.
    fn in_one_block(data: &[u8], check: Check) -> Vec<u8> {
        packed_by(Stream::new_stream_encoder(&lzma2(), check).unwrap(), data)
    }

    /// Blocks that tell their sizes.
    fn in_blocks(data: &[u8], check: Check) -> Vec<u8> {
        let mut builder = MtStreamBuilder::new();
        builder.threads(2).block_size(BLOCK_SIZE as u64).filters(lzma2()).check(check);

        packed_by(builder.encoder().unwrap(), data)
    }

    /// Unpacks as much as possible.
    fn unpack(file: &[u8]) -> (Vec<u8>, io::Result<()>) {
        let mut data = Vec::new();
        let progress = Progress::default();
        let settings = DecoderSettings { threads: 4, progress: &progress };
        let read = XzFile::new(file)
            .and_then(|file| PieceReader::new(file, (settings, Loaded::default())).unwrap().read_to_end(&mut data))
            .map(drop);

        (data, read)
    }

    fn assert_unpacks(file: &[u8], data: &[u8], what: &str) {
        let (unpacked, read) = unpack(file);

        assert!(read.is_ok(), "{what}: {read:?}");
        assert!(unpacked == data, "{what}");
    }

    const CHECKS: [Check; 4] = [Check::None, Check::Crc32, Check::Crc64, Check::Sha256];

    #[test]
    fn every_checksum_is_known() {
        let data = sample(3 * BLOCK_SIZE + 1);

        for check in CHECKS {
            assert_unpacks(&in_one_block(&data, check), &data, &format!("{check:?} in one block"));
            assert_unpacks(&in_blocks(&data, check), &data, &format!("{check:?} in blocks"));
        }
    }

    #[test]
    fn every_filter_is_undone() {
        type AddFilter = fn(&mut Filters) -> &mut Filters;
        let filters: [(&str, AddFilter); 10] = [
            ("x86", Filters::x86),
            ("PowerPC", Filters::powerpc),
            ("IA-64", Filters::ia64),
            ("ARM", Filters::arm),
            ("ARM Thumb", Filters::arm_thumb),
            ("ARM64", Filters::arm64),
            ("RISC-V", Filters::riscv),
            ("SPARC", Filters::sparc),
            ("delta", |filters| filters.delta_properties(&[3]).unwrap()),
            ("three", |filters| filters.delta_properties(&[1]).unwrap().x86().delta_properties(&[255]).unwrap()),
        ];
        let data = sample(BLOCK_SIZE + 3);

        for (name, add) in filters {
            let mut chain = Filters::new();
            add(&mut chain).lzma2(&LzmaOptions::new_preset(1).unwrap());
            let file = packed_by(Stream::new_stream_encoder(&chain, Check::Crc64).unwrap(), &data);

            assert_unpacks(&file, &data, name);
        }
    }

    #[test]
    fn streams_of_all_kinds_follow_each_other() {
        let data = sample(5 * BLOCK_SIZE);
        let (first, rest) = data.split_at(2 * BLOCK_SIZE + 5);
        let (second, third) = rest.split_at(BLOCK_SIZE);
        let file = [
            in_blocks(first, Check::Sha256),
            vec![0; 4],
            in_one_block(second, Check::None),
            in_blocks(&[], Check::Crc32),
            in_blocks(third, Check::Crc64),
            vec![0; 8],
        ];

        assert_unpacks(&file.concat(), &data, "five streams");
    }

    #[test]
    fn all_data_before_damage_comes_out() {
        let data = sample(8 * BLOCK_SIZE);
        let file = in_blocks(&data, Check::Crc64);
        let mut damaged = file.clone();
        damaged[file.len() / 2] ^= 1;

        for (name, file) in [("cut off", &file[..file.len() / 2]), ("damaged", &damaged)] {
            let (unpacked, read) = unpack(file);

            assert!(read.is_err(), "{name}");
            assert!(unpacked.len() >= 3 * BLOCK_SIZE, "{name}: only {} bytes", unpacked.len());
            assert!(data.starts_with(&unpacked[..3 * BLOCK_SIZE]), "{name}");
        }
    }

    #[test]
    fn blocks_that_are_read_ahead_do_not_count_yet() {
        const BLOCKS: u64 = 8;
        let data = sample(BLOCKS as usize * BLOCK_SIZE);
        let file = in_blocks(&data, Check::Crc32);
        let size = file.len() as u64;
        let progress = Progress::default();
        let settings = DecoderSettings { threads: 4, progress: &progress };
        let mut unpacked = decoder(StreamCodec::Xz, &file[..], settings).unwrap();

        io::copy(&mut unpacked.by_ref().take(data.len() as u64 / 2), &mut io::sink()).unwrap();
        assert!(progress.done().abs_diff(size / 2) < size / BLOCKS, "{} of {size}", progress.done());

        io::copy(&mut unpacked, &mut io::sink()).unwrap();
        assert_eq!(progress.done(), size);
    }

    #[test]
    fn blocks_have_to_be_as_large_as_they_say() {
        const DATA: usize = 1000;
        const DICTIONARY_CODE: u8 = 16;
        let packed = |header: Vec<u8>| {
            let file = in_one_block(&sample(DATA), Check::None);
            let size_of_header = (usize::from(file[HEADER_OF_STREAM]) + 1) * 4;

            [&file[..HEADER_OF_STREAM], &header, &file[HEADER_OF_STREAM + size_of_header..]].concat()
        };
        let largest = BlockSizes { packed: 1 << 62, unpacked: 1 << 62 };
        let smallest = BlockSizes { packed: 1, unpacked: 1 };

        for sizes in [largest, smallest] {
            let (_, read) = unpack(&packed(block_header(DICTIONARY_CODE, Some(sizes))));
            let error = read.unwrap_err();

            assert!(matches!(error.kind(), ErrorKind::InvalidData | ErrorKind::UnexpectedEof), "{sizes:?}: {error}");
        }
    }
}
