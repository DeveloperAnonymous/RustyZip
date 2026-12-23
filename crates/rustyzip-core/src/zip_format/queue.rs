use std::collections::VecDeque;
use std::io::{Seek, Write};
use std::mem;
use std::sync::Arc;
use std::thread;

use crate::deflate::piece_size;
use crate::error::{Error, Result};
use crate::memory::physical_memory;
use crate::positional::read_exact_at;
use crate::progress::{EncoderInput, PartProgress};
use crate::source::SourceEntry;

use super::container::Container;
use super::headers::{Contents, Encoding, Entry};
use super::large_entry::{LargeEntry, LargeFile, Piece};
use super::packer::{Packed, Settings};
use super::stream_codec::{STEP_SIZE, StreamCodec, xz_memory};
use super::workers::{Pending, Workers};

/// The limit for the methods that cannot join a file from pieces.
const LARGEST_WHOLE_FILE: u64 = 64 << 20;

/// How much may be packed or wait to be written for each thread, unless one file alone takes more.
const BYTES_AHEAD_PER_THREAD: u64 = 16 << 20;
/// Limits how many small files wait.
const COST_PER_FILE: u64 = 64 << 10;
/// What is packed or waits may take the memory of the computer divided by this.
const SHARE_OF_MEMORY: u64 = 2;

/// Something to write, or a job that is still working on it.
enum Step<'j> {
    File(&'j SourceEntry, Pending<Option<Packed>>),
    StartOfLargeFile(Arc<LargeFile<'j>>),
    Piece(Pending<Packed>),
    EndOfLargeFile,
}

struct QueuedStep<'j> {
    step: Step<'j>,
    /// At least as much as the step has in memory.
    bytes: u64,
}

/// Packs files on all threads, and writes them in the order in which they were added.
pub(super) struct Queue<'q, 'scope, 'j, W> {
    workers: Workers<'q, 'scope, 'j>,
    settings: Settings<'j>,
    steps: VecDeque<QueuedStep<'j>>,
    /// The sum over all steps.
    bytes: u64,
    affordable_bytes: u64,
    large_entry: Option<LargeEntry<'j>>,
    container: &'q mut Container<W>,
}

impl<'q, 'scope, 'j: 'scope, W: Write + Seek> Queue<'q, 'scope, 'j, W> {
    pub fn new(workers: Workers<'q, 'scope, 'j>, settings: Settings<'j>, container: &'q mut Container<W>) -> Self {
        let affordable_bytes = physical_memory().map_or(u64::MAX, |memory| memory / SHARE_OF_MEMORY);

        Self { workers, settings, steps: VecDeque::new(), bytes: 0, affordable_bytes, large_entry: None, container }
    }

    pub fn add(&mut self, source: &'j SourceEntry) -> Result<()> {
        if source.size <= self.largest_whole_file() {
            return self.add_file(source);
        }

        let Some(open) = self.settings.open(source) else {
            return Ok(());
        };

        let Settings { encoding, level, threads, .. } = self.settings;
        let file = LargeFile { source, open };
        match StreamCodec::new(encoding, level, threads)? {
            Some(codec) => self.add_stream(&file, codec),
            None => self.add_pieces(file),
        }
    }

    fn largest_whole_file(&self) -> u64 {
        match self.settings.encoding {
            Encoding::Stored | Encoding::Deflate => self.piece_size(),
            Encoding::Bzip2 | Encoding::Zstd | Encoding::Xz => LARGEST_WHOLE_FILE,
        }
    }

    fn piece_size(&self) -> u64 {
        piece_size(self.settings.level) as u64
    }

    fn add_file(&mut self, source: &'j SourceEntry) -> Result<()> {
        let bytes = self.bytes_for_file(source.size);
        self.make_room(bytes)?;
        let packed = self.workers.start(move |packer| packer.pack_file(source));
        self.push(Step::File(source, packed), bytes);

        Ok(())
    }

    /// How much memory a whole file takes until it is written. Of the encoders only xz needs much.
    fn bytes_for_file(&self, size: u64) -> u64 {
        let encoder_bytes = match self.settings.encoding {
            Encoding::Xz => xz_memory(self.settings.level, size),
            Encoding::Stored | Encoding::Deflate | Encoding::Bzip2 | Encoding::Zstd => 0,
        };

        size + COST_PER_FILE + encoder_bytes
    }

    fn add_pieces(&mut self, file: LargeFile<'j>) -> Result<()> {
        let size = file.open.size;
        let piece_size = self.piece_size();
        let file = Arc::new(file);
        self.push(Step::StartOfLargeFile(Arc::clone(&file)), 0);

        // A file that has lost all its data still gets one piece, which holds the end of the stream.
        let starts = (0..size.max(1)).step_by(piece_size as usize);
        for start in starts {
            let range = start..size.min(start + piece_size);
            self.make_room(piece_size)?;
            let piece = Piece { file: Arc::clone(&file), range };
            let packed = self.workers.start(move |packer| packer.pack_piece(&piece));
            self.push(Step::Piece(packed), piece_size);
        }

        self.push(Step::EndOfLargeFile, 0);

        Ok(())
    }

    fn push(&mut self, step: Step<'j>, bytes: u64) {
        self.bytes += bytes;
        self.steps.push_back(QueuedStep { step, bytes });
    }

    /// Writes until there is room for `bytes` more.
    fn make_room(&mut self, bytes: u64) -> Result<()> {
        let bytes_per_thread = BYTES_AHEAD_PER_THREAD.max(self.bytes_for_file(self.largest_whole_file()));
        let limit = self.affordable_bytes.min(self.settings.threads as u64 * bytes_per_thread);
        while self.bytes + bytes > limit && self.write_next()? {}

        Ok(())
    }

    pub fn write_all(&mut self) -> Result<()> {
        while self.write_next()? {}

        Ok(())
    }

    /// Writes the oldest step. Returns whether there was one.
    fn write_next(&mut self) -> Result<bool> {
        let Some(QueuedStep { step, bytes }) = self.steps.pop_front() else {
            return Ok(false);
        };

        self.write(step)?;
        self.bytes -= bytes;

        Ok(true)
    }

    fn write(&mut self, step: Step<'j>) -> Result<()> {
        match step {
            Step::File(source, packed) => match packed.wait()? {
                Some(packed) => self.write_file(source, packed),
                None => Ok(()),
            },
            Step::StartOfLargeFile(file) => {
                self.large_entry = Some(LargeEntry::start(self.container, &file, self.settings)?);

                Ok(())
            }
            Step::Piece(packed) => self.write_piece(packed.wait()?),
            Step::EndOfLargeFile => self.take_large_entry().end(self.container),
        }
    }

    fn write_file(&mut self, source: &SourceEntry, packed: Packed) -> Result<()> {
        let Packed { encoding, checksum, size, data } = packed;
        let contents = Contents {
            encoding,
            is_encrypted: self.settings.password.is_some(),
            checksum: checksum.finalize(),
            size,
            packed_size: data.len() as u64,
        };
        self.container.add(&Entry::file(source, contents)?, &data)?;
        self.settings.progress.add_packed(size);

        Ok(())
    }

    fn write_piece(&mut self, packed: Packed) -> Result<()> {
        let mut entry = self.take_large_entry();
        entry.checksum.combine(&packed.checksum);
        entry.write(self.container, packed.data)?;
        self.large_entry = Some(entry);
        self.settings.progress.add_packed(packed.size);

        Ok(())
    }

    fn take_large_entry(&mut self) -> LargeEntry<'j> {
        self.large_entry.take().expect("the start of a file is written before the rest of it")
    }

    /// Packs a file as one stream. The codec uses all threads for it, so all other work ends first.
    fn add_stream(&mut self, file: &LargeFile, codec: StreamCodec) -> Result<()> {
        self.write_all()?;

        let mut codec = codec;

        let written = self.write_stream(file, &mut codec);
        if written.is_err() {
            // This waits for the threads of the codec, which can take long.
            thread::spawn(move || drop(codec));
        }

        written
    }

    fn write_stream(&mut self, file: &LargeFile, codec: &mut StreamCodec) -> Result<()> {
        let progress = self.settings.progress;
        let size = file.open.size;
        let encoded = PartProgress::new(progress, size);
        let input = EncoderInput::new(progress, codec.bytes_held());
        let mut entry = LargeEntry::start(self.container, file, self.settings)?;
        let mut stream = codec.start(size, progress)?;
        let mut buffer = vec![0; STEP_SIZE];

        for start in (0..size).step_by(STEP_SIZE) {
            let step = &mut buffer[..STEP_SIZE.min((size - start) as usize)];
            read_exact_at(&file.open.file, step, start).map_err(Error::at(&file.source.disk_path))?;
            entry.checksum.update(step);
            stream.add(step)?;
            entry.write(self.container, mem::take(&mut stream.packed))?;
            encoded.count_to(stream.position());
            input.take(step.len() as u64);
        }

        while !stream.finish()? {
            entry.write(self.container, mem::take(&mut stream.packed))?;
            encoded.count_to(stream.position());
        }

        entry.write(self.container, stream.packed)?;
        encoded.finish();
        input.finish();

        entry.end(self.container)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{Queue, Step};
    use crate::format::{ArchiveFormat, Method};
    use crate::options::CompressOptions;
    use crate::progress::Progress;
    use crate::thread_pool::build_pool;
    use crate::zip_format::container::Container;
    use crate::zip_format::packer::Settings;
    use crate::zip_format::workers::Workers;

    const THREADS: usize = 4;

    #[test]
    fn every_thread_can_have_a_file_of_the_largest_size() {
        let progress = Progress::default();

        for method in [Method::Copy, Method::Deflate, Method::Bzip2, Method::Zstd, Method::Xz] {
            let options = CompressOptions { threads: THREADS, ..CompressOptions::new(ArchiveFormat::Zip) };
            let options = CompressOptions { method: Some(method), ..options };
            let mut container = Container::new(Cursor::new(Vec::new()));
            build_pool(THREADS).unwrap().in_place_scope(|scope| {
                let workers = Workers { scope, packers: &[] };
                let mut queue = Queue::new(workers, Settings::new(&options, &progress), &mut container);
                let bytes = queue.bytes_for_file(queue.largest_whole_file());

                for _ in 0..THREADS {
                    queue.make_room(bytes).unwrap();
                    queue.push(Step::EndOfLargeFile, bytes);
                }

                assert_eq!(queue.steps.len(), THREADS, "{method}");
            });
        }
    }
}
