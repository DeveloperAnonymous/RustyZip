//! Lets one Deflate stream go on where another one ends. The last block of a stream carries a
//! mark, and without that mark a decoder expects more. Where the last block starts only shows by
//! walking through all the blocks before it.

const LONGEST_CODE: usize = 15;
const END_OF_BLOCK: usize = 256;
const FIRST_MATCH_SYMBOL: usize = 257;
/// The symbol of the longest match has no extra bits, unlike the ones before it.
const LONGEST_MATCH_SYMBOL: usize = 285;
const FEWEST_CONTENT_SYMBOLS: usize = 257;
const MOST_CONTENT_SYMBOLS: usize = 288;
const MOST_OFFSET_SYMBOLS: usize = 32;

/// A block says how long the codes of its symbols are with these symbols, in this order.
const CODE_LENGTH_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
const REPEAT_LAST_LENGTH: u8 = 16;
const FEW_UNUSED_SYMBOLS: u8 = 17;
const MANY_UNUSED_SYMBOLS: u8 = 18;

const BLOCK_HEADER_BITS: usize = 3;
/// The length of an empty stored block and the inverse of that length, behind its header bits.
const EMPTY_BLOCK_LENGTH: [u8; 4] = [0, 0, 0xFF, 0xFF];
const PEEKED_BYTES: usize = 8;

struct BitReader<'s> {
    stream: &'s [u8],
    position: usize,
}

impl BitReader<'_> {
    /// The next 57 bits or more, the first one lowest.
    #[inline(always)]
    fn peek(&self) -> u64 {
        let bytes = self.stream[self.position / 8..].first_chunk::<PEEKED_BYTES>();
        let bytes = bytes.expect("the stream is padded");

        u64::from_le_bytes(*bytes) >> (self.position % 8)
    }

    fn take(&mut self, count: usize) -> usize {
        let value = self.peek() & ((1 << count) - 1);
        self.position += count;

        value as usize
    }

    fn skip_stored_block(&mut self) {
        self.position = self.position.next_multiple_of(8);
        let length = self.take(16);
        let inverse_length_bits = 16;
        self.position += inverse_length_bits + length * 8;
    }
}

/// What a symbol of a Huffman code means to a walk.
#[derive(Clone, Copy)]
struct Symbol<T> {
    /// The length of its code and of the extra bits behind it.
    bits: u8,
    meaning: T,
}

/// A Huffman code as a table: the next bits of the stream are the place of the symbol they mean.
struct Code<T> {
    symbols: Vec<Symbol<T>>,
    /// Keeps as many of the next bits as the longest code has.
    mask: u64,
}

impl<T: Copy> Code<T> {
    fn new(meaning: T) -> Self {
        Self { symbols: vec![Symbol { bits: 0, meaning }; 1 << LONGEST_CODE], mask: 0 }
    }

    /// Sets the code up from the length of each symbol's code; 0 is for symbols that do not occur.
    fn assign(&mut self, lengths: &[u8], describe: impl Fn(usize) -> Symbol<T>) {
        let longest = lengths.iter().copied().max().unwrap_or(0);
        let table = &mut self.symbols[..1 << longest];
        self.mask = table.len() as u64 - 1;

        let mut next_codes = first_codes(lengths);

        for (number, &length) in lengths.iter().enumerate().filter(|(_, length)| **length > 0) {
            let next_code = &mut next_codes[usize::from(length)];
            let first_place = next_code.reverse_bits() >> (u32::BITS - u32::from(length));
            *next_code += 1;

            let Symbol { bits, meaning } = describe(number);
            let symbol = Symbol { bits: bits + length, meaning };
            table[first_place as usize..].iter_mut().step_by(1 << length).for_each(|place| *place = symbol);
        }
    }

    #[inline(always)]
    fn find(&self, next_bits: u64) -> Symbol<T> {
        self.symbols[(next_bits & self.mask) as usize]
    }
}

/// The first code of each length: codes count up through the symbols, and shorter codes come first.
fn first_codes(lengths: &[u8]) -> [u32; LONGEST_CODE + 1] {
    let mut counts = [0; LONGEST_CODE + 1];

    for &length in lengths.iter().filter(|length| **length > 0) {
        counts[usize::from(length)] += 1;
    }

    let mut first_codes = [0; LONGEST_CODE + 1];

    for length in 1..=LONGEST_CODE {
        first_codes[length] = (first_codes[length - 1] + counts[length - 1]) << 1;
    }

    first_codes
}

#[derive(Clone, Copy, PartialEq)]
enum Content {
    Literal,
    /// The length of a match. Its offset comes next.
    Match,
    EndOfBlock,
}

fn describe_content(symbol: usize) -> Symbol<Content> {
    match symbol {
        ..END_OF_BLOCK => Symbol { bits: 0, meaning: Content::Literal },
        END_OF_BLOCK => Symbol { bits: 0, meaning: Content::EndOfBlock },
        _ => Symbol { bits: length_extra_bits(symbol), meaning: Content::Match },
    }
}

/// Every four symbols the lengths need one more extra bit, after eight that have none.
fn length_extra_bits(symbol: usize) -> u8 {
    if symbol >= LONGEST_MATCH_SYMBOL {
        return 0;
    }

    ((symbol - FIRST_MATCH_SYMBOL) / 4).saturating_sub(1) as u8
}

/// Every two symbols the offsets need one more extra bit, after four that have none.
fn describe_offset(symbol: usize) -> Symbol<()> {
    Symbol { bits: (symbol / 2).saturating_sub(1) as u8, meaning: () }
}

/// Where a block starts and ends, in bits.
struct Block {
    start: usize,
    end: usize,
}

/// Walks through Deflate streams. It keeps its tables from one stream to the next.
pub(super) struct BlockWalk {
    contents: Code<Content>,
    offsets: Code<()>,
    code_lengths: Code<u8>,
}

impl BlockWalk {
    pub fn new() -> Self {
        Self { contents: Code::new(Content::Literal), offsets: Code::new(()), code_lengths: Code::new(0) }
    }

    /// Changes a complete stream so that another one can follow it: its last block loses the mark,
    /// and an empty stored block fills the last byte.
    pub fn open_end(&mut self, stream: &mut Vec<u8>) {
        let length = stream.len();
        stream.extend([0; PEEKED_BYTES]);
        let last = self.last_block(stream);
        stream.truncate(length);
        assert_eq!(last.end.div_ceil(8), length, "the last block must end with the stream");

        stream[last.start / 8] &= !(1 << (last.start % 8));

        let unused_bits = length * 8 - last.end;
        if unused_bits < BLOCK_HEADER_BITS {
            stream.push(0);
        }

        stream.extend(EMPTY_BLOCK_LENGTH);
    }

    fn last_block(&mut self, stream: &[u8]) -> Block {
        let mut bits = BitReader { stream, position: 0 };

        loop {
            let start = bits.position;
            let is_last = bits.take(1) == 1;
            self.skip_block(&mut bits);

            if is_last {
                return Block { start, end: bits.position };
            }
        }
    }

    fn skip_block(&mut self, bits: &mut BitReader) {
        match bits.take(2) {
            0 => bits.skip_stored_block(),
            1 => {
                self.use_fixed_codes();
                self.skip_symbols(bits);
            }
            2 => {
                self.read_codes(bits);
                self.skip_symbols(bits);
            }
            _ => unreachable!("Deflate has three kinds of blocks"),
        }
    }

    fn use_fixed_codes(&mut self) {
        let mut lengths = [8; MOST_CONTENT_SYMBOLS];
        lengths[144..256].fill(9);
        lengths[256..280].fill(7);
        self.contents.assign(&lengths, describe_content);
        self.offsets.assign(&[5; MOST_OFFSET_SYMBOLS], describe_offset);
    }

    fn read_codes(&mut self, bits: &mut BitReader) {
        let content_symbols = bits.take(5) + FEWEST_CONTENT_SYMBOLS;
        let offset_symbols = bits.take(5) + 1;
        let code_length_symbols = bits.take(4) + 4;
        let mut code_lengths = [0; CODE_LENGTH_ORDER.len()];

        for &symbol in &CODE_LENGTH_ORDER[..code_length_symbols] {
            code_lengths[symbol] = bits.take(3) as u8;
        }

        self.code_lengths.assign(&code_lengths, |symbol| Symbol { bits: 0, meaning: symbol as u8 });
        let lengths = self.read_lengths(bits, content_symbols + offset_symbols);
        let (content_lengths, offset_lengths) = lengths.split_at(content_symbols);
        self.contents.assign(content_lengths, describe_content);
        self.offsets.assign(offset_lengths, describe_offset);
    }

    fn read_lengths(&self, bits: &mut BitReader, count: usize) -> Vec<u8> {
        let mut lengths = Vec::with_capacity(MOST_CONTENT_SYMBOLS + MOST_OFFSET_SYMBOLS);
        while lengths.len() < count {
            let symbol = self.code_lengths.find(bits.peek());
            bits.position += usize::from(symbol.bits);
            let (length, repeats) = match symbol.meaning {
                REPEAT_LAST_LENGTH => (lengths[lengths.len() - 1], 3 + bits.take(2)),
                FEW_UNUSED_SYMBOLS => (0, 3 + bits.take(3)),
                MANY_UNUSED_SYMBOLS => (0, 11 + bits.take(7)),
                length => (length, 1),
            };
            lengths.extend(std::iter::repeat_n(length, repeats));
        }

        lengths
    }

    fn skip_symbols(&self, bits: &mut BitReader) {
        loop {
            let next_bits = bits.peek();
            let content = self.contents.find(next_bits);
            bits.position += usize::from(content.bits);
            match content.meaning {
                Content::Literal => {}
                Content::Match => {
                    let offset = self.offsets.find(next_bits >> content.bits);
                    bits.position += usize::from(offset.bits);
                }
                Content::EndOfBlock => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::read::DeflateDecoder;
    use libdeflater::{CompressionLvl, Compressor};

    use super::BlockWalk;
    use crate::test_data::noise;

    fn deflate(data: &[u8], level: i32) -> Vec<u8> {
        let mut compressor = Compressor::new(CompressionLvl::new(level).unwrap());
        let mut packed = vec![0; compressor.deflate_compress_bound(data.len())];
        let length = compressor.deflate_compress(data, &mut packed).unwrap();
        packed.truncate(length);

        packed
    }

    /// Pieces that lead to blocks of every kind: stored, with fixed codes and with codes of their own.
    fn pieces() -> Vec<Vec<u8>> {
        let text: Vec<u8> =
            (0..30_000).flat_map(|number| format!("line {number} of {}\n", number % 7).into_bytes()).collect();
        let few_values = noise(200_000).iter().map(|byte| byte % 5).collect();
        let half_noise = [noise(100_000), text.clone(), noise(70_000)].concat();

        vec![b"a".to_vec(), Vec::new(), text, noise(300_000), few_values, vec![7; 500_000], half_noise, noise(3)]
    }

    #[test]
    fn opened_streams_join_into_one() {
        let pieces = pieces();
        let mut walk = BlockWalk::new();

        for level in 0..=12 {
            let mut stream = Vec::new();

            for piece in &pieces {
                let mut packed = deflate(piece, level);
                walk.open_end(&mut packed);
                stream.extend(packed);
            }

            stream.extend(deflate(b"the end", level));

            let mut unpacked = Vec::new();
            let mut decoder = DeflateDecoder::new(&stream[..]);
            decoder.read_to_end(&mut unpacked).unwrap();
            assert_eq!(decoder.total_in(), stream.len() as u64, "level {level}");
            assert!(unpacked == [pieces.concat(), b"the end".to_vec()].concat(), "level {level}");
        }
    }

    #[test]
    fn every_length_of_the_last_byte_is_filled() {
        let mut walk = BlockWalk::new();

        for length in 0..200 {
            let piece = noise(length).iter().map(|byte| b'a' + byte % 20).collect::<Vec<u8>>();
            let mut stream = deflate(&piece, 6);
            walk.open_end(&mut stream);
            stream.extend(deflate(&piece, 6));

            let mut unpacked = Vec::new();
            DeflateDecoder::new(&stream[..]).read_to_end(&mut unpacked).unwrap();
            assert_eq!(unpacked, [&piece[..], &piece[..]].concat(), "length {length}");
        }
    }
}
