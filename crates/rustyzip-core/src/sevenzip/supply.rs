//! Reads the files that go into an archive, on many threads and ahead of the encoder.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use crc32fast::Hasher;
use rayon::ThreadPool;
use rayon::prelude::*;
use rustyzip_lzma::{Piece, Supply};

use super::recipe::PackedFile;
use crate::error::{Error, Result};
use crate::positional::read_exact_at;
use crate::progress::Progress;
use crate::source::SourceEntry;

/// How many files are opened at once. Some systems allow a program no more than 256.
const STEPS_PER_ROUND: usize = 128;
/// Longer reads are cut into parts of this size, for several threads.
const PART_SIZE: usize = 4 << 20;

enum Step {
    Open(usize),
    Cut,
    EndFolder,
}

enum Opened<'a> {
    File(OpenFile<'a>),
    Cut,
    FolderEnd,
}

impl Opened<'_> {
    fn unread(&self) -> u64 {
        match self {
            Opened::File(file) => file.size - file.position,
            Opened::Cut | Opened::FolderEnd => 0,
        }
    }

    fn read(&self, space: &mut [u8], progress: &Progress) -> Result<Hasher> {
        match self {
            Opened::File(file) => file.read(space, progress).map_err(Error::at(file.path)),
            Opened::Cut | Opened::FolderEnd => Ok(Hasher::new()),
        }
    }
}

struct OpenFile<'a> {
    source: usize,
    path: &'a Path,
    file: File,
    size: u64,
    position: u64,
    checksum: Hasher,
}

impl OpenFile<'_> {
    /// Windows lets only one thread at a time use a file handle, so each part opens its own.
    fn read(&self, space: &mut [u8], progress: &Progress) -> io::Result<Hasher> {
        if space.len() <= PART_SIZE {
            return read_part(&self.file, space, (self.position, progress));
        }

        let positions = (self.position..).step_by(PART_SIZE);
        let parts: Vec<(&mut [u8], u64)> = space.chunks_mut(PART_SIZE).zip(positions).collect();
        let checksums: Vec<Hasher> = parts
            .into_par_iter()
            .map(|(part, position)| read_part(&File::open(self.path)?, part, (position, progress)))
            .collect::<io::Result<_>>()?;

        Ok(checksums.iter().fold(Hasher::new(), |mut whole, part| {
            whole.combine(part);
            whole
        }))
    }
}

fn read_part(file: &File, space: &mut [u8], (position, progress): (u64, &Progress)) -> io::Result<Hasher> {
    progress.check_cancelled()?;
    read_exact_at(file, space, position)?;
    let mut checksum = Hasher::new();
    checksum.update(space);

    Ok(checksum)
}

/// The files of some folders, one after another. Those that cannot be opened are left out.
pub(crate) struct FileSupply<'a> {
    sources: &'a [SourceEntry],
    pool: &'a ThreadPool,
    progress: &'a Progress,
    steps: std::vec::IntoIter<Step>,
    opened: VecDeque<Opened<'a>>,
    /// What was read of the current folder, and how much of it is not in a piece yet.
    folder: Vec<PackedFile>,
    unassigned: usize,
    empty_files: Vec<usize>,
    /// How much data was given out.
    position: u64,
    first_cut: Arc<OnceLock<u64>>,
}

impl<'a> FileSupply<'a> {
    /// `folders` holds the places of their files in `sources`.
    pub fn new(
        sources: &'a [SourceEntry],
        folders: &[Vec<usize>],
        (pool, progress): (&'a ThreadPool, &'a Progress),
    ) -> Self {
        let steps: Vec<Step> = folders.iter().flat_map(|files| steps_of(files)).collect();

        Self {
            sources,
            pool,
            progress,
            steps: steps.into_iter(),
            opened: VecDeque::new(),
            folder: Vec::new(),
            unassigned: 0,
            empty_files: Vec::new(),
            position: 0,
            first_cut: Arc::default(),
        }
    }

    /// Goes on in the last folder with `texts`, each of which is encoded apart.
    pub fn append_texts<'t>(&mut self, texts: impl Iterator<Item = &'t [usize]>) {
        let mut steps: Vec<Step> = std::mem::take(&mut self.steps).collect();
        steps.pop();

        for files in texts {
            steps.push(Step::Cut);
            steps.extend(files.iter().copied().map(Step::Open));
        }

        steps.push(Step::EndFolder);
        self.steps = steps.into_iter();
    }

    /// How much data comes before the texts, known once they are reached.
    pub fn text_start(&self) -> Arc<OnceLock<u64>> {
        self.first_cut.clone()
    }

    /// The files that turned out to have no data. They are in no folder.
    pub fn into_empty_files(self) -> Vec<usize> {
        self.empty_files
    }

    /// Makes sure that something is open, as long as anything is left.
    fn open_more(&mut self) {
        while self.opened.is_empty() && self.steps.len() > 0 {
            let round: Vec<Step> = self.steps.by_ref().take(STEPS_PER_ROUND).collect();
            let opened: Vec<_> = self.pool.install(|| round.into_par_iter().map(|step| self.open(step)).collect());
            self.opened = opened.into_iter().flatten().collect();
        }
    }

    fn open(&self, step: Step) -> Option<Opened<'a>> {
        let number = match step {
            Step::Open(number) => number,
            Step::Cut => return Some(Opened::Cut),
            Step::EndFolder => return Some(Opened::FolderEnd),
        };

        let source = &self.sources[number];
        let Some(open) = source.open(self.progress) else {
            self.progress.advance(source.size);

            return None;
        };

        Some(Opened::File(OpenFile {
            source: number,
            path: &source.disk_path,
            file: open.file,
            size: open.size,
            position: 0,
            checksum: Hasher::new(),
        }))
    }

    /// How much to read of each of the first things that are open, to use `room` well.
    fn lay_out(&self, room: usize) -> Vec<usize> {
        let mut room = room;
        let mut lengths = Vec::new();

        for opened in &self.opened {
            let unread = opened.unread();
            let length = unread.min(room as u64) as usize;
            lengths.push(length);
            room -= length;

            if (length as u64) < unread {
                break;
            }
        }

        lengths
    }

    fn read(&self, space: &mut [u8], lengths: &[usize]) -> Result<Vec<Hasher>> {
        let mut rest = space;
        let parts: Vec<&mut [u8]> = lengths.iter().filter_map(|length| rest.split_off_mut(..*length)).collect();

        self.pool.install(|| {
            self.opened.par_iter().zip(parts).map(|(opened, part)| opened.read(part, self.progress)).collect()
        })
    }

    /// Notes that `length` bytes were read of the first thing that is open. Gives the piece that
    /// ends with a folder or at a cut.
    fn settle(&mut self, length: usize, checksum: &Hasher) -> Option<Piece<Vec<PackedFile>>> {
        self.unassigned += length;
        self.position += length as u64;

        if let Some(Opened::File(file)) = self.opened.front_mut() {
            file.position += length as u64;
            file.checksum.combine(checksum);
        }

        match self.opened.pop_front_if(|opened| opened.unread() == 0)? {
            Opened::File(file) if file.size == 0 => {
                self.empty_files.push(file.source);

                None
            }
            Opened::File(OpenFile { source, size, checksum, .. }) => {
                self.folder.push(PackedFile { source, size, crc: checksum.finalize() });

                None
            }
            Opened::Cut => {
                self.first_cut.get_or_init(|| self.position);

                self.next_piece(None)
            }
            Opened::FolderEnd => {
                let files = std::mem::take(&mut self.folder);

                self.next_piece((!files.is_empty()).then_some(files))
            }
        }
    }

    /// The data that is in no piece yet. There is no piece without data or an ending.
    fn next_piece(&mut self, ending: Option<Vec<PackedFile>>) -> Option<Piece<Vec<PackedFile>>> {
        let length = std::mem::take(&mut self.unassigned);
        let is_needed = length > 0 || ending.is_some();

        is_needed.then_some(Piece { length, ending })
    }
}

fn steps_of(folder: &[usize]) -> impl Iterator<Item = Step> {
    folder.iter().copied().map(Step::Open).chain([Step::EndFolder])
}

impl Supply for FileSupply<'_> {
    type Note = Vec<PackedFile>;
    type Error = Error;

    fn fill(&mut self, space: &mut [u8]) -> Result<Vec<Piece<Vec<PackedFile>>>> {
        let mut pieces = Vec::new();

        let mut rest = space;
        while !rest.is_empty() {
            self.open_more();

            if self.opened.is_empty() {
                break;
            }

            let lengths = self.lay_out(rest.len());
            let read = lengths.iter().sum();
            let checksums = self.read(&mut rest[..read], &lengths)?;
            rest = &mut rest[read..];
            pieces
                .extend(lengths.iter().zip(&checksums).filter_map(|(length, checksum)| self.settle(*length, checksum)));
        }

        pieces.extend(self.next_piece(None));

        Ok(pieces)
    }
}
