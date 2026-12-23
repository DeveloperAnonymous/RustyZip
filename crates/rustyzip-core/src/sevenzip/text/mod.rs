//! Packs text at the highest level. PPMd makes some kinds of it smaller than LZMA2 does, but
//! LZMA2 also refers to all the files before. So both pack it, and the smaller result counts.

mod kinds;
mod trial;

use std::collections::HashSet;
use std::io::{Seek, Write};
use std::sync::{Arc, OnceLock};

use rustyzip_lzma::{Cancelled, END_OF_STREAM, Packed, encode};

pub(crate) use kinds::{Kinds, find_kinds};
use trial::{Trial, Trials, try_ppmd};

use super::archive::Archive;
use super::codec::LARGEST_PPMD_MEMORY;
use super::job::Job;
use super::lzma2::coder;
use super::plan::Group;
use super::recipe::PackedFile;
use crate::error::Result;
use crate::format::Method;
use crate::lzma2::{Workload, stream_settings};
use crate::options::{CompressOptions, LEVEL_ULTRA};
use crate::progress::Progress;

/// Whether PPMd may take part. Unpacking should not take more memory because of it.
pub(crate) fn suits(options: &CompressOptions) -> bool {
    let is_thorough = options.level == LEVEL_ULTRA && options.solid && options.codec() == Some(Method::Lzma2);

    is_thorough && options.effective_dictionary_size() >= Some(LARGEST_PPMD_MEMORY)
}

/// Packs the folders of `job`, which have texts at the end of the last one. Gives the files that
/// turned out to have no data.
pub(crate) fn pack<W: Write + Seek>(archive: &mut Archive<W>, job: Job) -> Result<Vec<usize>> {
    let Trials { kinds, progress, empty_files } = try_ppmd(job)?;
    if is_decided(job.group, &kinds) {
        job.progress.take_over(&progress);
        kinds.into_iter().try_for_each(|kind| kind.write(archive, job.progress))?;

        return Ok(empty_files);
    }

    pack_again(archive, job, kinds)
}

/// LZMA2 at its highest level hardly ever leaves less than this share of what it makes of texts in
/// a hurry, unless they repeat other files.
const SMALLEST_SHARE_LEFT: f64 = 0.6;

/// Whether LZMA2 has no chance against PPMd, so that there is no need to try it.
fn is_decided(group: &Group, kinds: &[Trial]) -> bool {
    let has_others = group.folders.iter().any(|folder| !folder.is_empty());

    matches!(kinds, [kind] if !has_others && kind.ratio < SMALLEST_SHARE_LEFT)
}

/// Packs all folders with LZMA2, and keeps what `trials` have where that is smaller.
fn pack_again<W: Write + Seek>(archive: &mut Archive<W>, job: Job, trials: Vec<Trial>) -> Result<Vec<usize>> {
    let mut supply = job.supply();
    supply.append_texts(trials.iter().map(|trial| trial.files.as_slice()));

    let mut sizes = job.folder_sizes();
    if let Some(last) = sizes.last_mut() {
        *last += job.group.text_size(job.sources);
    }

    let settings = stream_settings(Workload {
        level: job.options.level,
        dictionary_size: job.options.effective_dictionary_size().expect("LZMA2 has a dictionary"),
        threads: job.options.threads,
        size: sizes.iter().sum(),
        largest_stream: sizes.into_iter().max().unwrap_or(0),
    });
    let report = |bytes: usize| {
        job.progress.advance(bytes as u64);
        if job.progress.is_cancelled() { Err(Cancelled) } else { Ok(()) }
    };
    let mut packer = Packer {
        archive,
        progress: job.progress,
        reach: settings.reach as u64,
        trials,
        text_start: supply.text_start(),
        position: 0,
        waiting: Vec::new(),
    };
    encode(&settings, &mut supply, &report, |packed| packer.take(packed))?;

    Ok(supply.into_empty_files())
}

/// Packed data of a text that waits for the choice between the methods.
struct Part {
    packed: Vec<u8>,
    /// How much data it stands for.
    source_size: u64,
}

struct Packer<'a, 'o, W> {
    archive: &'a mut Archive<'o, W>,
    progress: &'a Progress,
    reach: u64,
    trials: Vec<Trial>,
    text_start: Arc<OnceLock<u64>>,
    /// How much data the encoder has packed.
    position: u64,
    waiting: Vec<Part>,
}

impl<W: Write + Seek> Packer<'_, '_, W> {
    fn take(&mut self, packed: Packed<Vec<PackedFile>>) -> Result<()> {
        let Packed { bytes: mut packed, source } = packed;

        let ends_stream = source.ending.is_some();
        if ends_stream {
            packed.pop();
        }

        let part = Part { packed, source_size: source.length as u64 };
        let is_text = self.text_start.get().is_some_and(|start| self.position >= *start);
        self.position += part.source_size;

        if is_text && part.source_size > 0 {
            self.waiting.push(part);
        } else {
            self.write(part)?;
        }

        source.ending.map_or(Ok(()), |files| self.end_folder(files))
    }

    fn write(&mut self, part: Part) -> Result<()> {
        self.archive.write(&part.packed)?;
        self.progress.add_packed(part.source_size);

        Ok(())
    }

    fn end_folder(&mut self, files: Vec<PackedFile>) -> Result<()> {
        let mut files = files;
        let trials = if self.waiting.is_empty() { Vec::new() } else { std::mem::take(&mut self.trials) };
        let texts = split_off_texts(&mut files, &trials);
        let kinds = share_out(std::mem::take(&mut self.waiting), &texts);
        let lzma2_sizes: Vec<u64> = kinds.iter().map(|parts| packed_size(parts)).collect();
        let ppmd_sizes: Vec<Option<u64>> =
            trials.iter().zip(&texts).map(|(trial, files)| trial.size_of(files)).collect();
        let kept = count_for_lzma2(&lzma2_sizes, &ppmd_sizes);

        files.extend(texts.into_iter().take(kept).flatten());

        for part in kinds.into_iter().take(kept).flatten() {
            self.write(part)?;
        }

        self.end_lzma2_folder(files)?;

        trials.into_iter().skip(kept).try_for_each(|trial| trial.write(self.archive, self.progress))
    }

    fn end_lzma2_folder(&mut self, files: Vec<PackedFile>) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }

        let size: u64 = files.iter().map(|file| file.size).sum();
        self.archive.write(&[END_OF_STREAM])?;

        self.archive.end_folder(vec![coder(size.min(self.reach))], files)
    }
}

/// Takes the files of each trial from the end of `files`.
fn split_off_texts(files: &mut Vec<PackedFile>, trials: &[Trial]) -> Vec<Vec<PackedFile>> {
    let mut texts: Vec<Vec<PackedFile>> = trials
        .iter()
        .rev()
        .map(|trial| {
            let kind: HashSet<usize> = trial.files.iter().copied().collect();
            let start = files.iter().rposition(|file| !kind.contains(&file.source)).map_or(0, |last| last + 1);

            files.split_off(start)
        })
        .collect();
    texts.reverse();

    texts
}

/// The parts of each kind. A part never has data of two of them.
fn share_out(parts: Vec<Part>, texts: &[Vec<PackedFile>]) -> Vec<Vec<Part>> {
    let mut parts = parts.into_iter();
    let shares = texts
        .iter()
        .map(|files| {
            let mut missing: u64 = files.iter().map(|file| file.size).sum();
            let mut kind = Vec::new();

            while missing > 0 {
                let part = parts.next().expect("all data of the texts was packed");
                missing = missing.checked_sub(part.source_size).expect("a part ends where its text ends");
                kind.push(part);
            }

            kind
        })
        .collect();
    assert!(parts.next().is_none(), "every part belongs to a text");

    shares
}

fn packed_size(parts: &[Part]) -> u64 {
    parts.iter().map(|part| part.packed.len() as u64).sum()
}

/// How many kinds should stay with LZMA2 for the smallest result. Each may refer to those before
/// it, so PPMd can only take over the last ones, as far as it has a size for them.
fn count_for_lzma2(lzma2_sizes: &[u64], ppmd_sizes: &[Option<u64>]) -> usize {
    let first_choice = ppmd_sizes.iter().rposition(Option::is_none).map_or(0, |last| last + 1);
    let total = |count: &usize| -> u64 {
        lzma2_sizes[..*count].iter().sum::<u64>() + ppmd_sizes[*count..].iter().flatten().sum::<u64>()
    };

    // The largest of equally good counts comes first, since LZMA2 is quicker to unpack.
    (first_choice..=lzma2_sizes.len()).rev().min_by_key(total).expect("there is at least one count")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_total_counts() {
        assert_eq!(count_for_lzma2(&[10, 10, 10], &[Some(20), Some(9), Some(9)]), 1);
        assert_eq!(count_for_lzma2(&[10, 10, 10], &[Some(5), Some(11), Some(5)]), 0);
        assert_eq!(count_for_lzma2(&[10, 10, 10], &[Some(9), Some(20), Some(9)]), 2);
        assert_eq!(count_for_lzma2(&[10, 10], &[Some(10), Some(10)]), 2);
        assert_eq!(count_for_lzma2(&[], &[]), 0);
    }

    #[test]
    fn kinds_without_a_size_stay_with_lzma2() {
        assert_eq!(count_for_lzma2(&[10, 10, 10], &[Some(1), None, Some(1)]), 2);
        assert_eq!(count_for_lzma2(&[10, 10], &[Some(1), None]), 2);
    }
}
