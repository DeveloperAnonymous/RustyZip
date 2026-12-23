//! LZMA2 for many cores, and LZMA for reading.
//!
//! The encoder cuts the data into sections that are encoded side by side, yet each may refer
//! back to all the data before it, so next to nothing is lost at the seams. For that, the threads
//! first find the matches of a section together. They share one set of search trees over the
//! recent data, each thread taking care of some of the trees at a time. Long repeats are found at
//! any distance, and whatever is too random to shrink is stored.
//!
//! A decoder unpacks one stream on one thread. Where the encoder started afresh, a stream can be
//! cut, and its parts unpacked side by side.

mod arena;
mod bytes;
mod chunks;
mod copies;
mod decoder;
mod distance;
mod encoder;
mod feeder;
mod length;
mod line;
mod literal;
mod lzma2_decoder;
mod lzma_decoder;
mod matches;
mod model;
mod noise;
mod optimal;
mod parser;
mod price;
mod quick;
mod range;
mod range_decoder;
mod repeats;
mod runs;
mod section;
mod state;
mod stream;
mod stretch;
mod tree_coder;
mod trees;
mod unpacker;
mod weave;
mod window;

use std::io;

pub use lzma_decoder::{LzmaDecoder, LzmaHeader};
pub use lzma2_decoder::Lzma2Decoder;
pub use range::{EVEN_ODDS, Probability, RangeEncoder};
pub use repeats::RepeatSearch;
pub use stream::{LARGEST_WINDOW, Packed, Parsing, Piece, Report, StreamSettings, Supply, encode};

/// Ends an LZMA2 stream.
pub const END_OF_STREAM: u8 = 0;

/// The encoder was told to stop.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cancelled;

/// The packed data does not follow the rules of its format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Damaged;

impl From<Damaged> for io::Error {
    fn from(_: Damaged) -> Self {
        io::Error::new(io::ErrorKind::InvalidData, "the packed data is damaged")
    }
}

const MOST_POSITION_BITS: u32 = 4;

/// How many bits of the position and of the byte before choose the statistics of a byte.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Properties {
    pub literal_context_bits: u32,
    pub literal_position_bits: u32,
    pub position_bits: u32,
}

impl Default for Properties {
    fn default() -> Self {
        Self { literal_context_bits: 3, literal_position_bits: 0, position_bits: 2 }
    }
}

impl Properties {
    fn to_byte(self) -> u8 {
        ((self.position_bits * 5 + self.literal_position_bits) * 9 + self.literal_context_bits) as u8
    }

    /// `None` for a byte that stands for no properties.
    fn from_byte(byte: u8) -> Option<Self> {
        let byte = u32::from(byte);
        let properties =
            Self { literal_context_bits: byte % 9, literal_position_bits: byte / 9 % 5, position_bits: byte / (9 * 5) };

        (properties.position_bits <= MOST_POSITION_BITS).then_some(properties)
    }
}

const LARGEST_DICTIONARY_CODE: u8 = 40;

/// The smallest dictionary size LZMA2 can name that is at least `needed` bytes, as its code and
/// in bytes.
pub fn dictionary_for(needed: u64) -> (u8, u64) {
    (0..LARGEST_DICTIONARY_CODE)
        .filter_map(|code| Some((code, u64::from(dictionary_from_code(code)?))))
        .find(|(_, size)| *size >= needed)
        .unwrap_or((LARGEST_DICTIONARY_CODE, u64::from(u32::MAX)))
}

/// The dictionary size that an LZMA2 stream names with `code`, unless that means nothing.
pub fn dictionary_from_code(code: u8) -> Option<u32> {
    match code {
        0..LARGEST_DICTIONARY_CODE => Some((2 | u32::from(code & 1)) << (code / 2 + 11)),
        LARGEST_DICTIONARY_CODE => Some(u32::MAX),
        _ => None,
    }
}
