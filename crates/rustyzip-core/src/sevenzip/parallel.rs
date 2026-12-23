//! Packs several folders at a time, each on a thread of its own, for the methods that cannot
//! share a folder between threads.

use std::io::{Seek, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread;

use crc32fast::Hasher;

use super::archive::Archive;
use super::codec::{Codec, Encoder};
use super::job::Job;
use super::recipe::{Coder, PackedFile};
use crate::error::{Error, Result};
use crate::format::Method;
use crate::memory::physical_memory;
use crate::positional::read_exact_at;
use crate::source::OpenSource;

const READ_SIZE: usize = 256 << 10;
const PART_SIZE: usize = 1 << 20;
/// About this many packed parts may wait in memory until the folders before them are written.
const PARTS_WAITING: usize = 512;
/// Besides the folders that are being packed, as many may wait for their turn to be written.
const FOLDERS_PER_THREAD: usize = 2;
const JOB_SHARE_OF_MEMORY: u64 = 2;

/// Takes folders one after another.
pub(crate) trait FolderSink {
    /// Adds packed data to the current folder.
    fn add(&mut self, packed: Vec<u8>) -> Result<()>;

    /// Ends the current folder, whose files come out of its packed data through `coder`.
    fn end_folder(&mut self, coder: Coder, files: Vec<PackedFile>) -> Result<()>;
}

impl<W: Write + Seek> FolderSink for Archive<'_, W> {
    fn add(&mut self, packed: Vec<u8>) -> Result<()> {
        self.write(&packed)
    }

    fn end_folder(&mut self, coder: Coder, files: Vec<PackedFile>) -> Result<()> {
        Archive::end_folder(self, vec![coder], files)
    }
}

/// The next packed data of a folder.
struct Part {
    packed: Vec<u8>,
    /// How much data was read for it.
    source_size: u64,
    /// Comes with the last part.
    contents: Option<Contents>,
}

/// What a finished folder has in it.
struct Contents {
    coder: Coder,
    files: Vec<PackedFile>,
    /// The files that turned out to have no data. They are in no folder.
    empty_files: Vec<usize>,
}

/// The folders that no thread has taken yet. Those that are taken tell `order` where their
/// parts will come from, so that they are written one after another.
struct Queue<'a> {
    folders: std::slice::Iter<'a, Vec<usize>>,
    order: SyncSender<Receiver<Result<Part>>>,
    parts_per_folder: usize,
}

impl<'a> Queue<'a> {
    /// The next folder, and where its parts go. There is none once nobody writes them any more.
    fn take(&mut self) -> Option<(&'a [usize], SyncSender<Result<Part>>)> {
        let folder = self.folders.next()?;
        let (sender, parts) = sync_channel(self.parts_per_folder);
        self.order.send(parts).ok()?;

        Some((folder, sender))
    }
}

/// Packs the folders of `job` with `method`. Gives the files that turned out to have no data.
pub(crate) fn pack(sink: &mut impl FolderSink, method: Method, job: Job) -> Result<Vec<usize>> {
    let folders = &job.group.folders;
    let thread_count = thread_count(method, job);
    let (order, taken_folders) = sync_channel(thread_count);
    let parts_per_folder = PARTS_WAITING / (thread_count * FOLDERS_PER_THREAD);
    let queue = Mutex::new(Queue { folders: folders.iter(), order, parts_per_folder });

    thread::scope(|scope| {
        for _ in 0..thread_count {
            scope.spawn(|| pack_folders(&queue, method, job));
        }

        let mut empty_files = Vec::new();

        for parts in taken_folders.into_iter().take(folders.len()) {
            empty_files.extend(write_folder(sink, parts, job)?);
        }

        Ok(empty_files)
    })
}

fn thread_count(method: Method, job: Job) -> usize {
    let encoders = job.folder_sizes().into_iter().map(|size| Codec::new(method, job.options, size).memory());
    let memory_per_thread = encoders.max().unwrap_or(1);
    let affordable =
        physical_memory().map_or(usize::MAX, |all| (all / JOB_SHARE_OF_MEMORY / memory_per_thread) as usize);

    job.options.threads.min(job.group.folders.len()).min(affordable).max(1)
}

fn write_folder(sink: &mut impl FolderSink, parts: Receiver<Result<Part>>, job: Job) -> Result<Vec<usize>> {
    let mut contents = None;

    for part in parts {
        let part = part?;
        sink.add(part.packed)?;
        job.progress.add_packed(part.source_size);
        contents = part.contents;
    }

    let Contents { coder, files, empty_files } = contents.expect("a folder ends with its contents or an error");
    if !files.is_empty() {
        sink.end_folder(coder, files)?;
    }

    Ok(empty_files)
}

fn pack_folders(queue: &Mutex<Queue>, method: Method, job: Job) {
    let next_folder = || queue.lock().expect("no thread panics with the queue").take();
    while let Some((folder, parts)) = next_folder() {
        let packed = pack_folder(folder, &parts, method, job);
        if let Err(error) = packed {
            let _ = parts.send(Err(error));

            return;
        }
    }
}

fn pack_folder(folder: &[usize], parts: &SyncSender<Result<Part>>, method: Method, job: Job) -> Result<()> {
    let codec = Codec::new(method, job.options, job.folder_size(folder));
    let mut contents = Contents { coder: codec.coder(), files: Vec::new(), empty_files: Vec::new() };
    let mut packer = FolderPacker { job, encoder: codec.encoder()?, parts, unsent_source_size: 0 };

    for &number in folder {
        let source = &job.sources[number];
        match source.open(job.progress) {
            None => job.progress.advance(source.size),
            Some(open) if open.size == 0 => contents.empty_files.push(number),
            Some(open) => {
                let crc = packer.pack_file(&open, &source.disk_path)?;
                contents.files.push(PackedFile { source: number, size: open.size, crc });
            }
        }
    }

    packer.finish(contents)
}

struct FolderPacker<'a> {
    job: Job<'a>,
    encoder: Box<dyn Encoder>,
    parts: &'a SyncSender<Result<Part>>,
    /// How much was read since the last part.
    unsent_source_size: u64,
}

impl FolderPacker<'_> {
    /// Gives the checksum of the file.
    fn pack_file(&mut self, open: &OpenSource, path: &Path) -> Result<u32> {
        let mut checksum = Hasher::new();
        let mut buffer = vec![0; READ_SIZE.min(open.size as usize)];

        for position in (0..open.size).step_by(READ_SIZE) {
            self.job.progress.check_cancelled()?;
            let data = &mut buffer[..READ_SIZE.min((open.size - position) as usize)];
            read_exact_at(&open.file, data, position).map_err(Error::at(path))?;
            checksum.update(data);
            self.encoder.write_all(data)?;
            self.job.progress.advance(data.len() as u64);
            self.unsent_source_size += data.len() as u64;
            self.send_full_part()?;
        }

        Ok(checksum.finalize())
    }

    fn send_full_part(&mut self) -> Result<()> {
        if self.encoder.packed().len() < PART_SIZE {
            return Ok(());
        }

        let packed = std::mem::take(self.encoder.packed());
        let source_size = std::mem::take(&mut self.unsent_source_size);

        send(self.parts, Part { packed, source_size, contents: None })
    }

    fn finish(self, contents: Contents) -> Result<()> {
        // An encoder has an ending to write even if it was given no data.
        let packed = if contents.files.is_empty() { Vec::new() } else { self.encoder.finish()? };

        send(self.parts, Part { packed, source_size: self.unsent_source_size, contents: Some(contents) })
    }
}

/// Fails once the parts are not written any more, which only happens after another error.
fn send(parts: &SyncSender<Result<Part>>, part: Part) -> Result<()> {
    parts.send(Ok(part)).map_err(|_| Error::Cancelled)
}
