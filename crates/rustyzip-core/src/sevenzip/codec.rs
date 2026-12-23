//! The methods that pack a folder on a single thread: LZMA, PPMd, BZip2, Deflate and Zstandard.

use std::io::{self, Write};

use bzip2::write::BzEncoder;
use lzma_rust2::{LzmaOptions, LzmaWriter};
use ppmd_rust::Ppmd7Encoder;
use zstd::zstd_safe::{VERSION_MAJOR, VERSION_MINOR};

use super::recipe::Coder;
use crate::deflate::DeflateWriter;
use crate::format::Method;
use crate::levels::{bzip2_level, zstd_level};
use crate::options::{CompressOptions, LEVEL_ULTRA};

const SMALLEST_LZMA_DICTIONARY: u64 = 64 << 10;

/// How many bytes PPMd looks back at to guess the next one, at each level.
const PPMD_ORDERS: [u32; 10] = [3, 4, 4, 5, 5, 6, 8, 16, 24, 32];
const SMALLEST_PPMD_MEMORY: u64 = 64 << 10;
/// Each level may use twice as much as the one before it.
const PPMD_MEMORY_OF_LEVEL_0: u64 = 512 << 10;
pub(crate) const LARGEST_PPMD_MEMORY: u32 = (PPMD_MEMORY_OF_LEVEL_0 << LEVEL_ULTRA) as u32;
const PPMD_MEMORY_PER_BYTE: u64 = 16;

/// More than BZip2, Deflate and Zstandard need at any level.
const MEMORY_OF_OTHERS: u64 = 128 << 20;

/// A method with its settings.
pub(crate) enum Codec {
    Lzma(LzmaOptions),
    Ppmd {
        order: u32,
        memory: u32,
    },
    Bzip2(u32),
    /// At a level of ours, not of the library.
    Deflate(u8),
    Zstd(u32),
}

/// Packs what is written to it into memory.
pub(crate) trait Encoder: Write {
    /// What is ready so far, for the caller to take.
    fn packed(&mut self) -> &mut Vec<u8>;

    /// Ends the packed data, and gives what is left of it.
    fn finish(self: Box<Self>) -> io::Result<Vec<u8>>;
}

impl Codec {
    /// `method` at the level of `options`, set up for a folder of `size` bytes.
    pub fn new(method: Method, options: &CompressOptions, size: u64) -> Self {
        let level = options.level;

        match method {
            Method::Lzma => Codec::Lzma(lzma_options(options, size)),
            Method::Ppmd => Codec::Ppmd { order: PPMD_ORDERS[usize::from(level)], memory: ppmd_memory(level, size) },
            Method::Bzip2 => Codec::Bzip2(bzip2_level(level)),
            Method::Deflate => Codec::Deflate(level),
            Method::Zstd => Codec::Zstd(zstd_level(level)),
            Method::Copy | Method::Lzma2 | Method::Xz => unreachable!("{method} does not work on a single thread"),
        }
    }

    pub fn coder(&self) -> Coder {
        match self {
            Codec::Lzma(options) => {
                let properties = [&[options.get_props()][..], &options.dict_size.to_le_bytes()].concat();
                Coder::new(&[0x03, 0x01, 0x01], properties)
            }
            Codec::Ppmd { order, memory } => {
                Coder::new(&[0x03, 0x04, 0x01], [&[*order as u8][..], &memory.to_le_bytes()].concat())
            }
            Codec::Bzip2(_) => Coder::new(&[0x04, 0x02, 0x02], Vec::new()),
            Codec::Deflate(_) => Coder::new(&[0x04, 0x01, 0x08], Vec::new()),
            Codec::Zstd(level) => {
                Coder::new(&[0x04, 0xF7, 0x11, 0x01], vec![VERSION_MAJOR as u8, VERSION_MINOR as u8, *level as u8])
            }
        }
    }

    /// About how much memory each encoder takes.
    pub fn memory(&self) -> u64 {
        match self {
            Codec::Lzma(options) => u64::from(options.get_memory_usage()) << 10,
            Codec::Ppmd { memory, .. } => u64::from(*memory),
            Codec::Bzip2(_) | Codec::Deflate(_) | Codec::Zstd(_) => MEMORY_OF_OTHERS,
        }
    }

    pub fn encoder(&self) -> io::Result<Box<dyn Encoder>> {
        let packed = Vec::new();

        Ok(match self {
            Codec::Lzma(options) => Box::new(LzmaWriter::new_no_header(packed, options, false)?),
            Codec::Ppmd { order, memory } => {
                Box::new(Ppmd7Encoder::new(packed, *order, *memory).map_err(io::Error::other)?)
            }
            Codec::Bzip2(level) => Box::new(BzEncoder::new(packed, bzip2::Compression::new(*level))),
            Codec::Deflate(level) => Box::new(DeflateWriter::new(*level)),
            Codec::Zstd(level) => Box::new(zstd::Encoder::new(packed, *level as i32)?),
        })
    }
}

/// A dictionary that is larger than the folder only takes more memory.
fn lzma_options(options: &CompressOptions, size: u64) -> LzmaOptions {
    let largest = options.effective_dictionary_size().expect("LZMA has a dictionary");
    let useful = size.next_power_of_two().max(SMALLEST_LZMA_DICTIONARY);
    let mut lzma = LzmaOptions::with_preset(u32::from(options.level));
    lzma.dict_size = u64::from(largest).min(useful) as u32;

    if options.level == LEVEL_ULTRA {
        lzma.nice_len = LzmaOptions::NICE_LEN_MAX;
    }

    lzma
}

fn ppmd_memory(level: u8, size: u64) -> u32 {
    let useful = (PPMD_MEMORY_PER_BYTE * size).next_power_of_two();

    useful.clamp(SMALLEST_PPMD_MEMORY, PPMD_MEMORY_OF_LEVEL_0 << level) as u32
}

impl Encoder for LzmaWriter<Vec<u8>> {
    fn packed(&mut self) -> &mut Vec<u8> {
        self.inner_mut()
    }

    fn finish(self: Box<Self>) -> io::Result<Vec<u8>> {
        (*self).finish()
    }
}

impl Encoder for Ppmd7Encoder<Vec<u8>> {
    fn packed(&mut self) -> &mut Vec<u8> {
        self.get_mut()
    }

    fn finish(self: Box<Self>) -> io::Result<Vec<u8>> {
        const WITH_END_MARKER: bool = false;

        (*self).finish(WITH_END_MARKER)
    }
}

impl Encoder for BzEncoder<Vec<u8>> {
    fn packed(&mut self) -> &mut Vec<u8> {
        self.get_mut()
    }

    fn finish(self: Box<Self>) -> io::Result<Vec<u8>> {
        (*self).finish()
    }
}

impl Encoder for DeflateWriter {
    fn packed(&mut self) -> &mut Vec<u8> {
        &mut self.packed
    }

    fn finish(self: Box<Self>) -> io::Result<Vec<u8>> {
        Ok((*self).finish())
    }
}

impl Encoder for zstd::Encoder<'_, Vec<u8>> {
    fn packed(&mut self) -> &mut Vec<u8> {
        self.get_mut()
    }

    fn finish(self: Box<Self>) -> io::Result<Vec<u8>> {
        (*self).finish()
    }
}
