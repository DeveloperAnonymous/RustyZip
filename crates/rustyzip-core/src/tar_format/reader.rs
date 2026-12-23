use std::collections::HashSet;
use std::io::{self, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::mem;
use std::path::Path;

use tar::Entries;

use crate::archive_source::ArchiveSource;
use crate::entry::EntryInfo;
use crate::error::{Error, Result, keep_going};
use crate::format::StreamCodec;
use crate::output::{BatchedFiles, EntryHandler, EntryMeta};
use crate::progress::Progress;
use crate::streams::{DecoderSettings, READ_BUFFER_SIZE, decoder, ends_too_early};
use crate::thread_pool::build_pool;

use super::member::{Kind, Member};

pub(crate) fn list(
    path: &Path,
    codec: Option<StreamCodec>,
    threads: usize,
    progress: &Progress,
) -> Result<Vec<EntryInfo>> {
    let mut entries = Vec::new();
    let file = TarFile { path, codec, settings: DecoderSettings { threads, progress } };
    file.read_members(&mut |member| {
        entries.push(EntryInfo {
            path: member.path,
            is_dir: member.kind == Kind::Folder,
            size: Some(member.size),
            packed_size: None,
            modified: member.modified,
            encrypted: false,
            method: None,
            crc: None,
        });

        Ok(())
    })?;

    Ok(entries)
}

pub(crate) fn extract(
    path: &Path,
    codec: Option<StreamCodec>,
    threads: usize,
    handler: &dyn EntryHandler,
    progress: &Progress,
) -> Result<()> {
    let file = TarFile { path, codec, settings: DecoderSettings { threads, progress } };

    build_pool(threads)?.install(|| {
        let mut unpacker = Unpacker::new(handler, progress);
        let read = file.read_members(&mut |member| unpacker.unpack(member)).and_then(check_rest);
        progress.check_cancelled()?;

        // What came before the damage is unpacked.
        let finished = unpacker.write_batch();

        read.and(finished)
    })
}

/// Reads what comes after the last member. Damage only shows up at the end of the data.
fn check_rest(rest: Option<Box<dyn Read + '_>>) -> Result<()> {
    let mut rest = rest.ok_or_else(ends_too_early)?;
    io::copy(&mut rest, &mut io::sink())?;

    Ok(())
}

struct Unpacker<'h> {
    handler: &'h dyn EntryHandler,
    progress: &'h Progress,
    batch: BatchedFiles<'h>,
    /// In lower case, because Windows takes names that only differ in that for the same.
    names: HashSet<String>,
}

impl<'h> Unpacker<'h> {
    fn new(handler: &'h dyn EntryHandler, progress: &'h Progress) -> Self {
        Self { handler, progress, batch: BatchedFiles::new(handler, progress), names: HashSet::new() }
    }

    fn unpack(&mut self, member: Member) -> Result<()> {
        let Member { path, kind, size, modified, mode, data } = member;
        if !self.handler.wants(&path) {
            return Ok(());
        }

        if path.contains(char::REPLACEMENT_CHARACTER) {
            self.progress.warn(format!("{path}: some letters of this name could not be read"));
        }

        let meta = EntryMeta { path: &path, modified, mode, attributes: None };
        let is_new = self.names.insert(path.to_lowercase());

        match kind {
            Kind::Folder => self.batch.directory(&meta),
            Kind::File if is_new => self.batch.add(&meta, size, data),
            Kind::File => self.unpack_again(&path, |handler| handler.file(&meta, data)),
            Kind::HardLink(original) if is_new => self.batch.hard_link(&meta, &original),
            Kind::HardLink(original) => self.unpack_again(&path, |handler| handler.hard_link(&meta, &original)),
            Kind::SparseFile => self.fail(&path, "sparse files of this kind are not supported"),
            Kind::Other(what) => {
                self.progress.warn(format!("skipped {path}: it is {what}"));

                Ok(())
            }
        }
    }

    /// When a tar has several versions of a file, the last one counts. If nothing may be replaced,
    /// the first one stays, but that is no reason to give up the files after it.
    fn unpack_again(&mut self, path: &str, unpack: impl FnOnce(&dyn EntryHandler) -> Result<()>) -> Result<()> {
        self.write_batch()?;

        match unpack(self.handler) {
            Err(Error::AlreadyExists(_)) => self.fail(path, "another file of the archive has the same name"),
            unpacked => keep_going(unpacked, path, self.progress),
        }
    }

    fn fail(&self, path: &str, reason: &str) -> Result<()> {
        keep_going(Err(Error::Io(io::Error::other(reason))), path, self.progress)
    }

    fn write_batch(&mut self) -> Result<()> {
        let next = BatchedFiles::new(self.handler, self.progress);

        mem::replace(&mut self.batch, next).finish()
    }
}

struct TarFile<'a> {
    path: &'a Path,
    codec: Option<StreamCodec>,
    settings: DecoderSettings<'a>,
}

impl<'a> TarFile<'a> {
    /// Gives every member to `visit`, and returns what comes after the last one. That is at least
    /// an empty block. `None` means that the data ended without it.
    fn read_members(&self, visit: &mut dyn FnMut(Member) -> Result<()>) -> Result<Option<Box<dyn Read + 'a>>> {
        let progress = self.settings.progress;
        let source = ArchiveSource::open(self.path, progress)?;
        progress.set_total(source.len());

        let Some(codec) = self.codec else {
            let mut archive = tar::Archive::new(Watched::new(PlainTar::new(source, progress)));
            visit_all(archive.entries_with_seek()?, visit)?;

            return Ok(archive.into_inner().rest().map(|rest| Box::new(rest) as _));
        };

        let data = decoder(codec, source, self.settings)?;
        let mut archive = tar::Archive::new(Watched::new(data));
        visit_all(archive.entries()?, visit)?;

        Ok(archive.into_inner().rest())
    }
}

fn visit_all(entries: Entries<impl Read>, visit: &mut dyn FnMut(Member) -> Result<()>) -> Result<()> {
    for entry in entries {
        let mut entry = entry.map_err(in_plain_words)?;

        if let Some(member) = Member::of(&mut entry)? {
            visit(member)?;
        }
    }

    Ok(())
}

/// The tar crate puts headers that make no sense into its messages, whatever bytes they are.
fn in_plain_words(error: io::Error) -> io::Error {
    match error.kind() {
        ErrorKind::Other => {
            io::Error::new(ErrorKind::InvalidData, "the archive is damaged, or a kind of tar that is not supported")
        }
        _ => error,
    }
}

/// Notices the end of the data, which the tar crate takes for the end of the tar.
struct Watched<R> {
    source: R,
    has_ended: bool,
}

impl<R> Watched<R> {
    fn new(source: R) -> Self {
        Self { source, has_ended: false }
    }

    fn rest(self) -> Option<R> {
        (!self.has_ended).then_some(self.source)
    }
}

impl<R: Read> Read for Watched<R> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        let read = self.source.read(space)?;
        self.has_ended = read == 0;

        Ok(read)
    }
}

impl<R: Seek> Seek for Watched<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.source.seek(position)
    }
}

/// A tar that is not packed. Data that nobody asks for is jumped over, not read.
struct PlainTar<'p> {
    source: BufReader<ArchiveSource<'p>>,
    position: u64,
    size: u64,
    progress: &'p Progress,
}

impl<'p> PlainTar<'p> {
    fn new(source: ArchiveSource<'p>, progress: &'p Progress) -> Self {
        let size = source.len();

        Self { source: BufReader::with_capacity(READ_BUFFER_SIZE, source), position: 0, size, progress }
    }

    fn advance(&mut self, distance: u64) {
        self.position += distance;
        self.progress.advance(distance);
    }
}

impl Read for PlainTar<'_> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        let read = self.source.read(space)?;
        self.advance(read as u64);

        Ok(read)
    }
}

impl Seek for PlainTar<'_> {
    /// Only goes forward, which is all it takes to skip data.
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let SeekFrom::Current(distance @ 0..) = position else {
            return Err(ErrorKind::Unsupported.into());
        };

        let is_cut_off = distance as u64 > self.size - self.position;
        if is_cut_off {
            return Err(ends_too_early());
        }

        self.source.seek_relative(distance)?;
        self.advance(distance as u64);

        Ok(self.position)
    }
}
