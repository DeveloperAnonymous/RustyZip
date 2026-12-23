//! The methods that turn a file into a single stream, which cannot be joined from pieces.

use std::io;

use bzip2::{Compress, Compression};
use liblzma::stream::{Check, Filters, LzmaOptions, MtStreamBuilder, PRESET_EXTREME, Stream};
use zstd::zstd_safe::zstd_sys::ZSTD_EndDirective;
use zstd::zstd_safe::{CCtx, CParameter, InBuffer, OutBuffer, ResetDirective, get_error_name};

use crate::levels::{bzip2_level, lzma_dictionary_size, zstd_level};
use crate::memory::physical_memory;
use crate::options::{LEVEL_FASTEST, LEVEL_ULTRA};
use crate::progress::Progress;

use super::headers::Encoding;

/// How much data a stream gets at a time.
pub(super) const STEP_SIZE: usize = 1 << 20;
const PACKED_ROOM: usize = 128 << 10;

const BZIP2_DEFAULT_WORK_FACTOR: u32 = 0;

const ZSTD_JOB_SIZE: u32 = 8 << 20;
/// Zstandard itself looks back no further than this. A slower search finds what is older.
const LONGEST_ZSTD_WINDOW: u64 = 8 << 20;

const SMALLEST_LZMA_DICTIONARY: u64 = 1 << 12;
/// An xz encoder takes about this many times the memory of its dictionary.
const XZ_MEMORY_PER_DICTIONARY: u64 = 11;
const DICTIONARIES_PER_XZ_BLOCK: u64 = 3;
const SMALLEST_XZ_BLOCK: u64 = 1 << 20;
/// The threads of an xz encoder may take the memory of the computer divided by this.
const XZ_SHARE_OF_MEMORY: u64 = 2;
/// How long an xz encoder with threads may be busy before it lets a cancelled job end.
const XZ_PATIENCE_MILLISECONDS: u32 = 100;

pub(super) struct StreamCodec {
    method: StreamMethod,
    level: u8,
    threads: usize,
}

enum StreamMethod {
    Bzip2,
    /// The context keeps its memory from one file to the next.
    Zstd(CCtx<'static>),
    Xz,
}

impl StreamCodec {
    /// Gives `None` for the encodings that can join a file from pieces.
    pub fn new(encoding: Encoding, level: u8, threads: usize) -> io::Result<Option<Self>> {
        let method = match encoding {
            Encoding::Stored | Encoding::Deflate => return Ok(None),
            Encoding::Bzip2 => StreamMethod::Bzip2,
            Encoding::Zstd => StreamMethod::Zstd(zstd_context(level, threads).map_err(zstd_error)?),
            Encoding::Xz => StreamMethod::Xz,
        };

        Ok(Some(Self { method, level, threads }))
    }

    /// Starts the stream of a file of `size` bytes.
    pub fn start<'c>(&'c mut self, size: u64, progress: &'c Progress) -> io::Result<OpenStream<'c>> {
        let encoder: Box<dyn Encoder + 'c> = match &mut self.method {
            StreamMethod::Bzip2 => {
                Box::new(Compress::new(Compression::new(bzip2_level(self.level)), BZIP2_DEFAULT_WORK_FACTOR))
            }
            StreamMethod::Zstd(context) => {
                let looks_far_back = self.level > LEVEL_FASTEST && size > LONGEST_ZSTD_WINDOW;
                let search = CParameter::EnableLongDistanceMatching(looks_far_back);
                start_zstd_frame(context, size, search).map_err(zstd_error)?;
                Box::new(context)
            }
            StreamMethod::Xz => Box::new(xz_encoder(self.level, size, self.threads)?),
        };

        Ok(OpenStream { encoder, progress, packed: Vec::new() })
    }

    /// How much of the data the threads hold back, at most.
    pub fn bytes_held(&self) -> u64 {
        let bytes_per_thread = match self.method {
            StreamMethod::Bzip2 => 0,
            StreamMethod::Zstd(_) => u64::from(ZSTD_JOB_SIZE),
            StreamMethod::Xz => xz_block_size(lzma_dictionary_size(self.level)),
        };

        self.threads as u64 * bytes_per_thread
    }
}

fn zstd_context(level: u8, threads: usize) -> Result<CCtx<'static>, usize> {
    let mut context = CCtx::create();
    context.set_parameter(CParameter::CompressionLevel(zstd_level(level) as i32))?;

    if threads > 1 {
        context.set_parameter(CParameter::NbWorkers(threads as u32))?;
        context.set_parameter(CParameter::JobSize(ZSTD_JOB_SIZE))?;
    }

    Ok(context)
}

fn start_zstd_frame(context: &mut CCtx, size: u64, search: CParameter) -> Result<(), usize> {
    context.reset(ResetDirective::SessionOnly)?;
    context.set_parameter(search)?;
    context.set_pledged_src_size(Some(size))?;

    Ok(())
}

fn zstd_error(code: usize) -> io::Error {
    io::Error::other(get_error_name(code))
}

/// About how much memory it takes to pack a file of `size` bytes on one thread, besides the data.
pub(super) fn xz_memory(level: u8, size: u64) -> u64 {
    u64::from(xz_dictionary_size(level, size)) * XZ_MEMORY_PER_DICTIONARY
}

/// Memory grows with the dictionary, and one larger than the file finds no more matches.
fn xz_dictionary_size(level: u8, size: u64) -> u32 {
    u64::from(lzma_dictionary_size(level)).min(size).max(SMALLEST_LZMA_DICTIONARY) as u32
}

fn xz_encoder(level: u8, size: u64, threads: usize) -> io::Result<Stream> {
    let extreme = if level == LEVEL_ULTRA { PRESET_EXTREME } else { 0 };
    let mut options = LzmaOptions::new_preset(u32::from(level) | extreme)?;
    let dictionary_size = xz_dictionary_size(level, size);
    options.dict_size(dictionary_size);
    let mut filters = Filters::new();
    filters.lzma2(&options);

    if threads == 1 {
        return Ok(Stream::new_stream_encoder(&filters, Check::Crc32)?);
    }

    let mut builder = MtStreamBuilder::new();
    builder
        .filters(filters)
        .check(Check::Crc32)
        .block_size(xz_block_size(dictionary_size))
        .timeout_ms(XZ_PATIENCE_MILLISECONDS);
    set_affordable_threads(&mut builder, threads as u32);

    Ok(builder.encoder()?)
}

fn xz_block_size(dictionary_size: u32) -> u64 {
    (u64::from(dictionary_size) * DICTIONARIES_PER_XZ_BLOCK).max(SMALLEST_XZ_BLOCK)
}

fn set_affordable_threads(builder: &mut MtStreamBuilder, most: u32) {
    let memory = physical_memory().map_or(u64::MAX, |memory| memory / XZ_SHARE_OF_MEMORY);
    let affordable = (1..=most).rev().find(|&threads| builder.threads(threads).memusage() <= memory);
    builder.threads(affordable.unwrap_or(1));
}

/// A stream that is being made.
pub(super) struct OpenStream<'c> {
    encoder: Box<dyn Encoder + 'c>,
    progress: &'c Progress,
    /// The part of the stream that is ready.
    pub packed: Vec<u8>,
}

impl OpenStream<'_> {
    /// Adds data to the stream. A cancelled job does not wait until all of it is packed.
    pub fn add(&mut self, data: &[u8]) -> io::Result<()> {
        let mut rest = data;
        while !rest.is_empty() {
            self.progress.check_cancelled()?;
            self.packed.reserve(PACKED_ROOM);
            let taken = self.encoder.take(rest, &mut self.packed)?;
            rest = &rest[taken..];
        }

        Ok(())
    }

    /// Goes on with the end of the stream. Returns whether that was all.
    pub fn finish(&mut self) -> io::Result<bool> {
        self.progress.check_cancelled()?;
        self.packed.reserve(PACKED_ROOM);

        self.encoder.take_end(&mut self.packed)
    }

    /// How much of the data is done.
    pub fn position(&self) -> u64 {
        self.encoder.position()
    }
}

/// Fills only the free room of `packed`, and may return before that is full.
trait Encoder {
    /// Returns how much of `data` it took.
    fn take(&mut self, data: &[u8], packed: &mut Vec<u8>) -> io::Result<usize>;

    /// Returns whether all of the stream is out.
    fn take_end(&mut self, packed: &mut Vec<u8>) -> io::Result<bool>;

    /// How much of the data is done, as far as the encoder tells.
    fn position(&self) -> u64;
}

impl Encoder for Compress {
    fn take(&mut self, data: &[u8], packed: &mut Vec<u8>) -> io::Result<usize> {
        let before = self.total_in();
        self.compress_vec(data, packed, bzip2::Action::Run)?;

        Ok((self.total_in() - before) as usize)
    }

    fn take_end(&mut self, packed: &mut Vec<u8>) -> io::Result<bool> {
        Ok(self.compress_vec(&[], packed, bzip2::Action::Finish)? == bzip2::Status::StreamEnd)
    }

    fn position(&self) -> u64 {
        self.total_in()
    }
}

impl Encoder for Stream {
    fn take(&mut self, data: &[u8], packed: &mut Vec<u8>) -> io::Result<usize> {
        let before = self.total_in();
        self.process_vec(data, packed, liblzma::stream::Action::Run)?;

        Ok((self.total_in() - before) as usize)
    }

    fn take_end(&mut self, packed: &mut Vec<u8>) -> io::Result<bool> {
        let status = self.process_vec(&[], packed, liblzma::stream::Action::Finish)?;

        Ok(status == liblzma::stream::Status::StreamEnd)
    }

    fn position(&self) -> u64 {
        self.total_in()
    }
}

impl Encoder for &mut CCtx<'static> {
    fn take(&mut self, data: &[u8], packed: &mut Vec<u8>) -> io::Result<usize> {
        let mut input = InBuffer::around(data);
        run_zstd(self, &mut input, packed, ZSTD_EndDirective::ZSTD_e_continue)?;

        Ok(input.pos())
    }

    fn take_end(&mut self, packed: &mut Vec<u8>) -> io::Result<bool> {
        let left = run_zstd(self, &mut InBuffer::around(&[]), packed, ZSTD_EndDirective::ZSTD_e_end)?;

        Ok(left == 0)
    }

    fn position(&self) -> u64 {
        self.get_frame_progression().consumed
    }
}

/// Returns the least number of bytes that are still to come out.
fn run_zstd(
    context: &mut CCtx,
    input: &mut InBuffer,
    packed: &mut Vec<u8>,
    directive: ZSTD_EndDirective,
) -> io::Result<usize> {
    let end = packed.len();

    context.compress_stream2(&mut OutBuffer::around_pos(packed, end), input, directive).map_err(zstd_error)
}
