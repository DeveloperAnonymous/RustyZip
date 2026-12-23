//! Finds the blocks of a bzip2 file, so that they can be unpacked side by side.

use std::cell::RefCell;
use std::io::{self, BufRead, Cursor, ErrorKind, Read};

use super::super::pieces::{Failure, Pieces, Unpacked};
use super::bits::{BitReader, bits_at};
use super::decoder::{BlockDecoder, ORIGIN_BITS, SHUFFLE_BITS};
use super::runs::CountedRuns;
use super::sorted::MOST_BYTES;
use super::{BLOCK_MAGIC, CHECKSUM_BITS, END_MAGIC, MAGIC_BITS, STREAM_MAGIC, STREAM_START_BITS, combined};

/// Small, because what is read counts as a part of the current block.
const READ_SIZE: usize = 128 << 10;
/// More than any block needs. If there is no other after so many bytes, the file is damaged.
const LARGEST_BLOCK: usize = 4 << 20;
/// A magic and the checksum behind it.
const MARK_BITS: usize = MAGIC_BITS + CHECKSUM_BITS;
/// Blocks with long runs of equal bytes may hold many times more.
const USUAL_UNPACKED_SIZE: usize = 900_000;

thread_local! {
    /// Its tables take megabytes, which would have to be cleared for every block.
    static DECODER: RefCell<BlockDecoder> = RefCell::new(BlockDecoder::new());
}

pub(in super::super) struct Blocks<R> {
    source: R,
    buffer: Vec<u8>,
    /// Where in the buffer the next block or the end of the stream starts, in bits.
    position: usize,
    /// The checksum of the current stream so far. Outside of a stream there is none.
    stream: Option<u32>,
    found_any: bool,
}

pub(in super::super) struct Block {
    bytes: Vec<u8>,
    /// Where in the bytes it starts and ends, in bits. The file may end before the block does.
    start: usize,
    end: Option<usize>,
}

impl<R: BufRead> Blocks<R> {
    pub fn new(source: R) -> Self {
        Self { source, buffer: Vec::new(), position: 0, stream: None, found_any: false }
    }

    /// Forgets what lies before the position, and returns whether there was more to read.
    fn read_more(&mut self) -> io::Result<bool> {
        self.buffer.drain(..self.position / 8);
        self.position %= 8;
        let more = self.source.fill_buf()?;
        let size = more.len().min(READ_SIZE);
        self.buffer.extend_from_slice(&more[..size]);
        self.source.consume(size);

        Ok(size > 0)
    }

    /// Reads until there are `count` bits, or fewer at the end of the file. Gives their number.
    fn read_bits(&mut self, count: usize) -> io::Result<usize> {
        while self.unread() < count && self.read_more()? {}

        Ok(count.min(self.unread()))
    }

    /// How many bits there are behind the position.
    fn unread(&self) -> usize {
        self.buffer.len() * 8 - self.position
    }

    /// Gives the checksum of a stream without blocks. There is none at the end of the file.
    fn start_stream(&mut self) -> io::Result<Option<u32>> {
        self.position = self.position.next_multiple_of(8);

        let is_end = self.read_bits(STREAM_START_BITS)? == 0;
        if is_end && self.found_any {
            return Ok(None);
        }

        let start: [u8; 4] = *self.buffer[self.position / 8..].first_chunk().ok_or(ErrorKind::UnexpectedEof)?;

        let is_stream = start.starts_with(STREAM_MAGIC) && matches!(start[STREAM_MAGIC.len()], b'1'..=b'9');
        if !is_stream {
            return Err(ErrorKind::InvalidData.into());
        }

        self.position += STREAM_START_BITS;
        self.found_any = true;

        Ok(Some(0))
    }

    /// Takes the block that starts here. `stream` is the checksum up to its end.
    fn take_block(&mut self, stream: u32) -> io::Result<Block> {
        let size = self.size_of_block(stream)?;
        let start = self.position;
        self.position += size.unwrap_or(self.unread());

        let first_byte = start / 8;
        let bytes = self.buffer[first_byte..self.position.div_ceil(8)].to_vec();
        let start = start % 8;

        Ok(Block { bytes, start, end: size.map(|size| start + size) })
    }

    /// How far it is to the next block or to the end of the stream. Packed data can look like either
    /// by chance, so what follows should fit too. If nothing fits, the end is damaged.
    fn size_of_block(&mut self, stream: u32) -> io::Result<Option<usize>> {
        let mut damaged_end = None;

        let mut searched = MAGIC_BITS;
        while let Some(size) = self.next_magic(searched)? {
            self.read_bits(size + MARK_BITS + SHUFFLE_BITS + ORIGIN_BITS)?;

            if is_mark(&self.buffer, (self.position + size, stream)) {
                return Ok(Some(size));
            }

            damaged_end = damaged_end.or(Some(size));
            searched = size + 1;
        }

        Ok(damaged_end)
    }

    /// How far it is to the first magic that starts at least `least` bits behind the position. There
    /// may be none in the rest of the file.
    fn next_magic(&mut self, least: usize) -> io::Result<Option<usize>> {
        let mut searched = least;

        loop {
            if let Some(magic) = find_magic(&self.buffer, self.position + searched) {
                return Ok(Some(magic - self.position));
            }

            if self.unread() > LARGEST_BLOCK * 8 {
                return Err(ErrorKind::InvalidData.into());
            }

            searched = searched.max(self.unread().saturating_sub(MAGIC_BITS));

            if !self.read_more()? {
                return Ok(None);
            }
        }
    }
}

/// Whether what follows the magic at `position` fits to it. `stream` is the checksum of the stream.
fn is_mark(data: &[u8], (position, stream): (usize, u32)) -> bool {
    if bits_at(data, position, MAGIC_BITS) == END_MAGIC {
        return checksum_at(data, position) == stream;
    }

    bits_at(data, position + MARK_BITS + SHUFFLE_BITS, ORIGIN_BITS) < MOST_BYTES as u64
}

impl<R: BufRead> Pieces for Blocks<R> {
    type Piece = Block;

    fn next_piece(&mut self) -> io::Result<Option<Block>> {
        loop {
            let started = match self.stream.take() {
                Some(stream) => Some(stream),
                None => self.start_stream()?,
            };
            let Some(stream) = started else {
                return Ok(None);
            };

            if self.read_bits(MARK_BITS)? < MARK_BITS {
                return Err(ErrorKind::UnexpectedEof.into());
            }

            let checksum = checksum_at(&self.buffer, self.position);
            match bits_at(&self.buffer, self.position, MAGIC_BITS) {
                BLOCK_MAGIC => {
                    let stream = combined(stream, checksum);
                    self.stream = Some(stream);

                    return self.take_block(stream).map(Some);
                }
                END_MAGIC if checksum == stream => self.position += MARK_BITS,
                _ => return Err(ErrorKind::InvalidData.into()),
            }
        }
    }

    fn memory(block: &Block) -> u64 {
        (block.bytes.len() + 2 * USUAL_UNPACKED_SIZE) as u64
    }

    fn data_size(_: &Block) -> u64 {
        USUAL_UNPACKED_SIZE as u64
    }

    /// Unpacks as much as most blocks hold. If there is more, that is unpacked when it is read.
    fn unpack(block: Block) -> Unpacked {
        let coded = match block.decode() {
            Ok(coded) => coded,
            Err(error) => return Box::new(Failure::new(error)),
        };

        let mut data = Vec::with_capacity(coded.len());
        let mut runs = CountedRuns::new(coded, checksum_at(&block.bytes, block.start));
        let unpacked = runs.by_ref().take(USUAL_UNPACKED_SIZE as u64 + 1).read_to_end(&mut data);

        match unpacked {
            Ok(size) if size <= USUAL_UNPACKED_SIZE => Box::new(Cursor::new(data)),
            Ok(_) => Box::new(Cursor::new(data).chain(runs)),
            Err(error) => Box::new(Cursor::new(data).chain(Failure::new(error))),
        }
    }

    fn unpack_rest<'r>(self) -> io::Result<Option<Box<dyn Read + 'r>>>
    where
        Self: 'r,
    {
        Ok(None)
    }
}

impl Block {
    /// Its data, in which runs are still counted.
    fn decode(&self) -> io::Result<Vec<u8>> {
        let bits = BitReader::new(&self.bytes, self.start + MARK_BITS);
        let decoded = DECODER.with_borrow_mut(|decoder| decoder.decode(bits, self.end));

        match self.end {
            Some(_) => decoded,
            None => decoded.map_err(|_| ErrorKind::UnexpectedEof.into()),
        }
    }
}

/// The checksum behind the magic at `position`.
fn checksum_at(data: &[u8], position: usize) -> u32 {
    bits_at(data, position + MAGIC_BITS, CHECKSUM_BITS) as u32
}

/// Bits that tell for each value of a byte in which ways a magic may have it there. There are 16
/// ways: two magics, each at one of eight bits.
type Ways = [u16; 256];

/// A magic starts in the first of seven bytes and fills all of the next five.
const FRAME_BYTES: usize = 7;
const SECOND_FULL_BYTE: usize = 2;
const THIRD_FULL_BYTE: usize = 3;
const WAYS_AT_SECOND: Ways = ways_at(SECOND_FULL_BYTE);
const WAYS_AT_THIRD: Ways = ways_at(THIRD_FULL_BYTE);

const fn ways_at(byte: usize) -> Ways {
    let mut ways = [0; 256];

    let mut way = 0;
    while way < 16 {
        let magic = if way < 8 { BLOCK_MAGIC } else { END_MAGIC };
        let frame = magic << (way % 8);
        let value = frame >> (8 * (FRAME_BYTES - 1 - byte)) & 0xFF;
        ways[value as usize] |= 1 << way;
        way += 1;
    }

    ways
}

/// Where the first magic starts at or behind the bit `from`.
fn find_magic(data: &[u8], from: usize) -> Option<usize> {
    let first_byte = from / 8;
    let candidates = data.get(first_byte..)?.windows(2).enumerate();

    candidates
        .filter(|(_, pair)| WAYS_AT_SECOND[usize::from(pair[0])] & WAYS_AT_THIRD[usize::from(pair[1])] != 0)
        .find_map(|(index, _)| magic_near((first_byte + index).checked_sub(SECOND_FULL_BYTE)? * 8, (data, from)))
}

/// Where a magic starts among the eight bits behind `position`, if one does.
#[cold]
fn magic_near(position: usize, (data, from): (&[u8], usize)) -> Option<usize> {
    (position + 1..=position + 8)
        .filter(|start| *start >= from && start + MAGIC_BITS <= data.len() * 8)
        .find(|start| matches!(bits_at(data, *start, MAGIC_BITS), BLOCK_MAGIC | END_MAGIC))
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;

    use super::super::bits::BitWriter;
    use super::super::pack_block;
    use super::*;
    use crate::test_data::noise;

    fn blocks_of(file: &[u8], buffer_size: usize) -> Vec<Vec<u8>> {
        let mut blocks = Blocks::new(BufReader::with_capacity(buffer_size, file));
        let next = || blocks.next_piece().unwrap();

        std::iter::from_fn(next).map(unpacked).collect()
    }

    fn unpacked(block: Block) -> Vec<u8> {
        let mut data = Vec::new();
        Blocks::<&[u8]>::unpack(block).read_to_end(&mut data).unwrap();

        data
    }

    #[test]
    fn a_magic_is_found_at_every_bit() {
        for (magic, start) in
            [BLOCK_MAGIC, END_MAGIC].into_iter().flat_map(|magic| (8..30).map(move |bit| (magic, bit)))
        {
            let mut writer = BitWriter::after(&[]);
            writer.push(0, start);
            writer.push(magic, MAGIC_BITS);
            writer.push(0, 32);
            let data = writer.take_bytes();

            assert_eq!(find_magic(&data, 8), Some(start));
            assert_eq!(find_magic(&data, start), Some(start));
            assert_eq!(find_magic(&data, start + 1), None);
            assert_eq!(find_magic(&data[..(start + MAGIC_BITS) / 8], 8).is_some(), start % 8 == 0);
        }
    }

    #[test]
    fn blocks_are_cut_apart_wherever_the_reads_end() {
        let streams = [&b"first"[..], b"", b"third"].map(|data| pack_block(data, 5).unwrap());

        let file = streams.concat();
        for buffer_size in 1..file.len() {
            assert_eq!(blocks_of(&file, buffer_size), [&b"first"[..], b"third"], "{buffer_size}");
        }
    }

    #[test]
    fn a_stream_of_many_blocks_is_cut_apart() {
        let data = noise(450_000);
        let blocks = blocks_of(&pack_block(&data, 1).unwrap(), 10_000);

        assert_eq!(blocks.len(), 5);
        assert!(blocks.concat() == data);
    }

    #[test]
    fn data_of_every_kind_comes_back() {
        let noise = noise(300_000);
        let mostly_zeros: Vec<u8> = noise.chunks(2).map(|pair| pair[0].leading_zeros() as u8).collect();
        let rare_bytes = noise.chunks(3).map(|part| part.iter().map(|byte| byte.leading_zeros() as u8).sum()).collect();
        let runs = (0..250_000u32).map(|index| (index / (1 + index % 300)) as u8).collect();

        for data in [
            vec![7],
            b"ab".repeat(40_000),
            b"a period".repeat(9_999),
            vec![0; 100_000],
            mostly_zeros,
            rare_bytes,
            runs,
            noise,
        ] {
            for level in [1, 5] {
                let blocks = blocks_of(&pack_block(&data, level).unwrap(), 10_000);

                assert!(
                    blocks.concat() == data,
                    "{} bytes that start with {:?}",
                    data.len(),
                    &data[..data.len().min(8)]
                );
            }
        }
    }

    #[test]
    fn a_block_without_the_end_of_its_stream_gives_its_data() {
        let data = noise(10_000);
        let file = pack_block(&data, 5).unwrap();

        for missing in 1..=MARK_BITS / 8 {
            let mut blocks = Blocks::new(&file[..file.len() - missing]);
            assert!(unpacked(blocks.next_piece().unwrap().unwrap()) == data, "{missing} bytes are missing");
            assert_eq!(blocks.next_piece().err().unwrap().kind(), ErrorKind::UnexpectedEof);
        }
    }

    #[test]
    fn no_more_than_a_block_is_kept() {
        const READ_SIZE: usize = 50_000;

        let file = pack_block(&noise(2_000_000), 1).unwrap();

        let mut blocks = Blocks::new(BufReader::with_capacity(READ_SIZE, &file[..]));
        while let Some(block) = blocks.next_piece().unwrap() {
            assert!(blocks.buffer.len() <= block.bytes.len() + 2 * READ_SIZE);
        }
    }

    #[test]
    fn damage_behind_the_last_block_is_noticed() {
        let data = noise(150_000);
        let mut file = pack_block(&data, 1).unwrap();
        let end = file.len();
        file[end - 2] ^= 1;
        let mut blocks = Blocks::new(&file[..]);
        let mut next = || unpacked(blocks.next_piece().unwrap().unwrap());
        assert!([next(), next()].concat() == data);

        assert_eq!(blocks.next_piece().err().unwrap().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn a_magic_inside_a_block_does_not_end_it() {
        let behind = |magic, fields: u64| {
            let mut writer = BitWriter::after(&[0; 9]);
            writer.push(magic, MAGIC_BITS);
            writer.push(fields >> 25, CHECKSUM_BITS);
            writer.push(fields & 0x1FF_FFFF, 25);
            writer.push(0, 16);

            is_mark(&writer.take_bytes(), (72, 0xABCD))
        };

        assert!(behind(BLOCK_MAGIC, 899_999) && !behind(BLOCK_MAGIC, 900_000));
        assert!(behind(END_MAGIC, 0xABCD << 25) && !behind(END_MAGIC, 0xABCE << 25));
    }
}
