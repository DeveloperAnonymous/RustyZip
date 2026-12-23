//! Packs texts with PPMd, but keeps the result in memory.

use std::collections::HashMap;
use std::io::{Seek, Write};

use rustyzip_lzma::{Cancelled, encode};

use crate::error::Result;
use crate::format::Method;
use crate::lzma2::{Workload, stream_settings};
use crate::options::LEVEL_FASTEST;
use crate::progress::Progress;
use crate::sevenzip::archive::Archive;
use crate::sevenzip::job::Job;
use crate::sevenzip::parallel::{self, FolderSink};
use crate::sevenzip::plan::{Group, PLAIN_FOLDER, cut_into_folders};
use crate::sevenzip::recipe::{Coder, PackedFile};
use crate::sevenzip::supply::FileSupply;

/// About what the header of the archive says about a folder.
const DESCRIPTION_SIZE: u64 = 48;

/// The texts of a job, packed with PPMd.
pub(super) struct Trials {
    /// Those that suit PPMd best come last.
    pub kinds: Vec<Trial>,
    /// What was counted and warned about, which is only for the user if no other method follows.
    pub progress: Progress,
    /// The files that turned out to have no data.
    pub empty_files: Vec<usize>,
}

/// A kind of text, packed with PPMd.
pub(super) struct Trial {
    pub files: Vec<usize>,
    folders: Vec<PackedFolder>,
    /// How large it is against what LZMA2 makes of it in a hurry.
    pub ratio: f64,
}

struct PackedFolder {
    packed: Vec<u8>,
    coder: Coder,
    files: Vec<PackedFile>,
}

impl PackedFolder {
    fn size(&self) -> u64 {
        self.packed.len() as u64 + DESCRIPTION_SIZE
    }
}

impl Trial {
    /// The size, if just these `files` are in it.
    pub fn size_of(&self, files: &[PackedFile]) -> Option<u64> {
        let is_the_same = self.folders.iter().flat_map(|folder| &folder.files).eq(files);

        is_the_same.then(|| self.folders.iter().map(PackedFolder::size).sum())
    }

    pub fn write<W: Write + Seek>(self, archive: &mut Archive<W>, progress: &Progress) -> Result<()> {
        for PackedFolder { packed, coder, files } in self.folders {
            archive.write(&packed)?;
            progress.add_packed(files.iter().map(|file| file.size).sum());
            archive.end_folder(vec![coder], files)?;
        }

        Ok(())
    }
}

/// Packs each kind of text in `job`.
pub(super) fn try_ppmd(job: Job) -> Result<Trials> {
    let texts = &job.group.texts;
    let progress = job.progress.first_try();
    let kinds: HashMap<usize, usize> =
        texts.iter().enumerate().flat_map(|(kind, files)| files.iter().map(move |file| (*file, kind))).collect();
    let mut trials: Vec<Trial> =
        texts.iter().map(|files| Trial { files: files.clone(), folders: Vec::new(), ratio: 1.0 }).collect();

    let (folders, empty_files) = pack_in_memory(Job { progress: &progress, ..job })?;
    for folder in folders {
        trials[kinds[&folder.files[0].source]].folders.push(folder);
    }

    for (file, quick_size) in pack_in_a_hurry(Job { progress: &job.progress.unseen(), ..job })? {
        let trial = &mut trials[kinds[&file]];
        let size: u64 = trial.folders.iter().map(PackedFolder::size).sum();
        trial.ratio = size as f64 / quick_size as f64;
    }

    trials.sort_by(|one, other| other.ratio.total_cmp(&one.ratio));

    Ok(Trials { kinds: trials, progress, empty_files })
}

#[derive(Default)]
struct InMemory {
    folders: Vec<PackedFolder>,
    packed: Vec<u8>,
}

impl FolderSink for InMemory {
    fn add(&mut self, packed: Vec<u8>) -> Result<()> {
        self.packed.extend(packed);

        Ok(())
    }

    fn end_folder(&mut self, coder: Coder, files: Vec<PackedFile>) -> Result<()> {
        let packed = std::mem::take(&mut self.packed);
        self.folders.push(PackedFolder { packed, coder, files });

        Ok(())
    }
}

/// Gives the packed folders, and the files that turned out to have no data.
fn pack_in_memory(job: Job) -> Result<(Vec<PackedFolder>, Vec<usize>)> {
    let cut = |files: &Vec<usize>| cut_into_folders(files.clone(), job.sources, PLAIN_FOLDER);
    let folders = job.group.texts.iter().flat_map(cut).collect();
    let group = Group { filter: None, folders, texts: Vec::new() };
    let mut packed = InMemory::default();
    let empty_files = parallel::pack(&mut packed, Method::Ppmd, Job { group: &group, ..job })?;

    Ok((packed.folders, empty_files))
}

/// Gives the size that LZMA2 at its fastest level needs for each kind, with one file of it.
fn pack_in_a_hurry(job: Job) -> Result<Vec<(usize, u64)>> {
    let kinds = &job.group.texts;
    let settings = stream_settings(Workload {
        level: LEVEL_FASTEST,
        dictionary_size: job.options.effective_dictionary_size().expect("LZMA2 has a dictionary"),
        threads: job.options.threads,
        size: kinds.iter().map(|files| job.folder_size(files)).sum(),
        largest_stream: kinds.iter().map(|files| job.folder_size(files)).max().unwrap_or(0),
    });
    let supply = FileSupply::new(job.sources, kinds, (job.pool, job.progress));
    let report = |_: usize| if job.progress.is_cancelled() { Err(Cancelled) } else { Ok(()) };
    let mut sizes = Vec::new();
    let mut size = 0;
    encode(&settings, supply, &report, |packed| {
        size += packed.bytes.len() as u64;

        if let Some(files) = packed.source.ending {
            sizes.push((files[0].source, std::mem::take(&mut size)));
        }

        Ok(())
    })?;

    Ok(sizes)
}
