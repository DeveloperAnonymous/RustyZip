//! Reads files on many threads, ahead of the encoder, and hands them on in order.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::mem;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use rayon::prelude::*;

use crate::error::{Error, Result};
use crate::positional::read_exact_at;
use crate::progress::Progress;
use crate::source::OpenSource;

use super::tally::Tally;

/// Files up to this size are read in one go, larger ones in pieces of it.
pub(crate) const PIECE_SIZE: u64 = 4 << 20;
const BATCH_BYTES: u64 = 64 << 20;
const BATCH_JOBS: usize = 1024;
const BATCHES_AHEAD: usize = 1;

/// A part of the data to encode.
#[derive(Debug, Default)]
pub(crate) struct Chunk {
    pub bytes: Vec<u8>,
    /// How many of the bytes come out of a file. The rest is what a tar puts between the files.
    pub file_bytes: u64,
}

type Batch = Vec<Chunk>;
type LoadJob<'a> = Box<dyn FnOnce() -> Result<Chunk> + Send + 'a>;

/// The two ends of the way from the files to the encoder. It holds a few batches at most.
pub(crate) fn read_ahead<'t, 'a>(
    pool: rayon::ThreadPool,
    expected_size: u64,
    tally: &'t Tally<'a>,
) -> (Loader<'a>, ChunkReader<'t>) {
    let (sender, receiver) = sync_channel(BATCHES_AHEAD);
    let loader = Loader { pool, sender, progress: tally.progress, jobs: Vec::new(), expected_bytes: 0 };
    let reader =
        ChunkReader { receiver, expected_size, tally, waiting: VecDeque::new(), current: Vec::new(), position: 0 };

    (loader, reader)
}

/// Runs the jobs that load chunks, batch by batch.
pub(crate) struct Loader<'a> {
    pool: rayon::ThreadPool,
    sender: SyncSender<Result<Batch>>,
    progress: &'a Progress,
    jobs: Vec<LoadJob<'a>>,
    /// What the jobs should find in their files.
    expected_bytes: u64,
}

impl<'a> Loader<'a> {
    /// Loads what `queue` asks for. The encoder gets the first error in place of the data.
    pub fn run(mut self, queue: impl FnOnce(&mut Self) -> Result<()>) {
        let loaded = queue(&mut self).and_then(|()| self.send_batch());
        if let Err(error) = loaded {
            let _ = self.sender.send(Err(error));
        }
    }

    pub fn add(&mut self, expected_bytes: u64, job: impl FnOnce() -> Result<Chunk> + Send + 'a) -> Result<()> {
        self.jobs.push(Box::new(job));
        self.expected_bytes += expected_bytes;

        let is_full = self.expected_bytes >= BATCH_BYTES || self.jobs.len() >= BATCH_JOBS;
        if is_full {
            self.send_batch()?;
        }

        Ok(())
    }

    /// Reads a file that is too large to be read in one go.
    pub fn add_pieces(&mut self, source: OpenSource, path: &'a Path) -> Result<()> {
        let file = Arc::new(source.file);

        let mut start = 0;
        while start < source.size {
            let end = source.size.min(start + PIECE_SIZE);
            let file = file.clone();
            self.add(end - start, move || {
                let mut bytes = Vec::new();
                append_file(&mut bytes, &file, start..end).map_err(Error::at(path))?;

                Ok(Chunk { bytes, file_bytes: end - start })
            })?;
            start = end;
        }

        Ok(())
    }

    /// Replaces what the walk said about a file by what there really is to read.
    pub fn correct_total(&self, listed: u64, found: u64) {
        self.progress.set_total(self.progress.total() + found - listed);
    }

    fn send_batch(&mut self) -> Result<()> {
        let jobs = mem::take(&mut self.jobs);
        let progress = self.progress;
        let batch: Batch = self.pool.install(|| {
            let run = |job: LoadJob| {
                progress.check_cancelled()?;

                job()
            };

            jobs.into_par_iter().map(run).collect::<Result<_>>()
        })?;

        let expected = mem::take(&mut self.expected_bytes);
        let found = batch.iter().map(|chunk| chunk.file_bytes).sum();
        self.correct_total(expected, found);

        self.sender.send(Ok(batch)).map_err(|_| Error::Cancelled)
    }
}

/// Appends a part of a file, all of which has to be there.
pub(crate) fn append_file(bytes: &mut Vec<u8>, file: &File, range: Range<u64>) -> io::Result<()> {
    let start = bytes.len();
    let length = (range.end - range.start) as usize;
    bytes.try_reserve(length)?;
    bytes.resize(start + length, 0);

    read_exact_at(file, &mut bytes[start..], range.start)
}

/// The data for the encoder, in order.
pub(crate) struct ChunkReader<'a> {
    receiver: Receiver<Result<Batch>>,
    /// As the walk found it, so it may be outdated.
    pub expected_size: u64,
    pub tally: &'a Tally<'a>,
    waiting: VecDeque<Chunk>,
    current: Vec<u8>,
    position: usize,
}

impl ChunkReader<'_> {
    /// The bytes of the next chunk, or `None` at the end of the data.
    pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        self.tally.progress.check_cancelled()?;

        while self.waiting.is_empty() {
            match self.receiver.recv() {
                Ok(batch) => self.waiting.extend(batch?),
                Err(_) => return Ok(None),
            }
        }

        let chunk = self.waiting.pop_front().unwrap_or_default();
        self.tally.take(&chunk);

        Ok(Some(chunk.bytes))
    }

    /// Fills `space`, and returns how much of it. That is less than all only at the end of the data.
    pub fn fill(&mut self, space: &mut [u8]) -> Result<usize> {
        let mut filled = 0;
        while filled < space.len() {
            if self.position == self.current.len() {
                let Some(bytes) = self.next_chunk()? else { break };
                self.current = bytes;
                self.position = 0;
            }

            let part = (space.len() - filled).min(self.current.len() - self.position);
            space[filled..][..part].copy_from_slice(&self.current[self.position..][..part]);
            filled += part;
            self.position += part;
        }

        Ok(filled)
    }

    /// The next `size` bytes, or what is left of them at the end of the data.
    pub fn block(&mut self, size: usize) -> Result<Vec<u8>> {
        let mut block = vec![0; size];
        let filled = self.fill(&mut block)?;
        block.truncate(filled);

        Ok(block)
    }
}

/// Gives `data` to `consume` the way an encoder gets it.
#[cfg(test)]
pub(crate) fn with_chunks<T>(data: &[u8], consume: impl FnOnce(ChunkReader) -> T) -> T {
    const CHUNK_SIZE: usize = 77_777;

    let progress = Progress::default();
    let tally = Tally::new(&progress);
    let pool = crate::thread_pool::build_pool(2).unwrap();

    std::thread::scope(|scope| {
        let (loader, chunks) = read_ahead(pool, data.len() as u64, &tally);
        scope.spawn(move || {
            loader.run(|loader| {
                data.chunks(CHUNK_SIZE).try_for_each(|part| {
                    let size = part.len() as u64;

                    loader.add(size, move || Ok(Chunk { bytes: part.to_vec(), file_bytes: size }))
                })
            })
        });

        consume(chunks)
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::thread_pool::build_pool;

    /// Runs `queue` on a thread of its own, and returns all data that comes out.
    fn load<'a>(
        progress: &'a Progress,
        queue: impl FnOnce(&mut Loader<'a>) -> Result<()> + Send,
    ) -> Result<Vec<Vec<u8>>> {
        let tally = Tally::new(progress);
        let pool = build_pool(4)?;

        std::thread::scope(|scope| {
            let (loader, mut chunks) = read_ahead(pool, 0, &tally);
            scope.spawn(move || loader.run(queue));
            let mut loaded = Vec::new();

            while let Some(chunk) = chunks.next_chunk()? {
                loaded.push(chunk);
            }

            Ok(loaded)
        })
    }

    #[test]
    fn chunks_come_in_the_order_they_were_asked_for() {
        const COUNT: u32 = 5000;

        let progress = Progress::default();
        let loaded = load(&progress, |loader| {
            (0..COUNT).try_for_each(|number| {
                loader.add(0, move || Ok(Chunk { bytes: number.to_le_bytes().to_vec(), file_bytes: 0 }))
            })
        });

        let expected: Vec<Vec<u8>> = (0..COUNT).map(|number| number.to_le_bytes().to_vec()).collect();
        assert_eq!(loaded.unwrap(), expected);
    }

    #[test]
    fn large_files_come_whole() {
        let work = TempDir::new().unwrap();
        let path = work.path().join("large.bin");
        let content: Vec<u8> = (0..2 * PIECE_SIZE as u32 + 5).map(|index| (index / 1000) as u8).collect();
        fs::write(&path, &content).unwrap();
        let progress = Progress::default();
        let source = OpenSource { file: File::open(&path).unwrap(), size: content.len() as u64 };

        let loaded = load(&progress, |loader| loader.add_pieces(source, &path)).unwrap();

        assert_eq!(loaded.len(), 3);
        assert!(loaded.concat() == content);
    }

    #[test]
    fn a_file_that_got_shorter_is_named() {
        let work = TempDir::new().unwrap();
        let path = work.path().join("shrunk.bin");
        fs::write(&path, vec![1; 1000]).unwrap();
        let progress = Progress::default();
        let source = OpenSource { file: File::open(&path).unwrap(), size: PIECE_SIZE + 1 };

        let failure = load(&progress, |loader| loader.add_pieces(source, &path)).unwrap_err();

        assert!(matches!(&failure, Error::File { path: named, .. } if *named == path), "{failure:?}");
        assert!(failure.to_string().contains("shorter"), "{failure}");
    }
}
