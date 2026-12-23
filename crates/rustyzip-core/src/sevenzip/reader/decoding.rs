use std::io::{self, Read};
use std::mem;
use std::sync::mpsc::SyncSender;
use std::thread;

use rayon::Scope;
use rustyzip_lzma::Lzma2Decoder;

use super::budget::Share;
use super::chain;
use super::job::Job;
use super::plan::{BlockPlan, Contents, Lzma2Stream};
use super::units::Unit;
use crate::archive_source::ArchiveSource;
use crate::error::{Error, Result};

pub(super) use crate::error::{damaged, io_or_damage};

pub(super) const CHUNK_SIZE: u64 = 256 << 10;
/// How far a decoder may be ahead of the thread that takes its data.
pub(super) const STREAM_BUFFER: u64 = 4 << 20;
/// A decoder that fails loses what it unpacked in the same call, so every call asks for little.
const LARGEST_READ: usize = 64 << 10;

pub(super) type ChunkResult = Result<Vec<u8>>;

pub(super) fn is_damage(error: &Error) -> bool {
    matches!(error, Error::Io(error) if error.kind() == io::ErrorKind::InvalidData)
}

/// Gets units unpacked for one thread that waits for their data.
pub(super) struct Decoders<'t, 's> {
    pub job: &'s Job<'s>,
    pub pool: &'t Scope<'s>,
    pub source: ArchiveSource<'s>,
}

impl<'s> Decoders<'_, 's> {
    /// Small blocks are unpacked right here, since handing them over takes as long.
    pub fn start(&mut self, decoding: Decoding<'s>, memory: Share<'s>) {
        if decoding.plan.size <= STREAM_BUFFER {
            return decoding.run(&mut self.source);
        }

        self.pool.spawn(move |_| {
            decoding.run(&mut decoding.contents.source.clone());
            drop(memory);
        });
    }
}

/// The work of unpacking one unit.
pub(super) struct Decoding<'s> {
    pub contents: &'s Contents<'s>,
    pub plan: &'s BlockPlan,
    pub unit: Unit,
    pub chunks: SyncSender<ChunkResult>,
}

impl Decoding<'_> {
    /// Sends the data of the unit in chunks, up to the end or to the first error. Stops early
    /// when nobody takes them.
    fn run(&self, source: &mut ArchiveSource) {
        let mut output = ChunkWriter::new(&self.chunks, self.unit.unpacked_size());
        let decoded = match &self.plan.lzma2 {
            Some(stream) => self.decode_lzma2(stream, source, &mut output),
            None => self.decode_chain(source, &mut output),
        };

        output.finish(decoded);
    }

    fn decode_lzma2(&self, stream: &Lzma2Stream, source: &mut ArchiveSource, output: &mut ChunkWriter) -> Result<()> {
        let place = &self.unit.packed;
        let mut packed = stream.packed.open(source);
        packed.go_to(place.start)?;
        let packed = packed.take(place.end - place.start);
        let mut data = Lzma2Decoder::new(packed, stream.dictionary_for(&self.unit) as usize)?;

        output.pass_on(&mut data).map_err(io_or_damage)
    }

    /// Unpacks a block that went through any other chain of methods.
    fn decode_chain(&self, source: &mut ArchiveSource, output: &mut ChunkWriter) -> Result<()> {
        thread::scope(|helpers| {
            let mut data = chain::open((self.contents, self.plan.block), source, helpers)?;

            output.pass_on(&mut data).map_err(io_or_damage)
        })
    }
}

/// Cuts unpacked data into chunks for the thread that waits for it.
struct ChunkWriter<'c> {
    chunks: &'c SyncSender<ChunkResult>,
    chunk: Vec<u8>,
    filled: usize,
    /// How much of the wanted data is not sent yet.
    left: u64,
}

impl<'c> ChunkWriter<'c> {
    fn new(chunks: &'c SyncSender<ChunkResult>, size: u64) -> Self {
        Self { chunks, chunk: Vec::new(), filled: 0, left: size }
    }

    /// Takes all of `data`, unless nobody wants it any more.
    fn pass_on(&mut self, data: &mut dyn Read) -> io::Result<()> {
        while self.left > 0 {
            if self.chunk.is_empty() {
                self.chunk = vec![0; self.left.min(CHUNK_SIZE) as usize];
            }

            let end = self.chunk.len().min(self.filled + LARGEST_READ);

            let read = data.read(&mut self.chunk[self.filled..end])?;
            if read == 0 {
                return Ok(());
            }

            self.filled += read;

            if self.filled == self.chunk.len() && !self.send_chunk() {
                return Ok(());
            }
        }

        Ok(())
    }

    /// Sends what is there, and tells whether somebody took it.
    fn send_chunk(&mut self) -> bool {
        let mut chunk = mem::take(&mut self.chunk);
        chunk.truncate(self.filled);
        self.left -= self.filled as u64;
        self.filled = 0;

        self.chunks.send(Ok(chunk)).is_ok()
    }

    fn finish(mut self, decoded: Result<()>) {
        let is_wanted = self.filled == 0 || self.send_chunk();
        if let Err(error) = decoded
            && is_wanted
        {
            // An error that nobody waits for any more may get lost.
            let _ = self.chunks.send(Err(error));
        }
    }
}
