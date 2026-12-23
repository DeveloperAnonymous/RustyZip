//! Packs with LZMA2, with all threads at work on the same folder.

use std::io::{Seek, Write};

use rustyzip_lzma::{Cancelled, Packed, Piece, Properties, StreamSettings, Supply, dictionary_for, encode};

use super::archive::Archive;
use super::bcj2::BranchSplitter;
use super::filter::{Filter, Filtered};
use super::job::Job;
use super::recipe::Coder;
use super::supply::FileSupply;
use super::text;
use crate::error::{Error, Result};
use crate::lzma2::{Workload, dictionary_size, stream_settings};
use crate::options::{CompressOptions, LEVEL_MAXIMUM, LEVEL_ULTRA};
use crate::progress::Progress;

const CODER_ID: &[u8] = &[0x21];

/// The coder for data whose matches go back no farther than `reach`.
pub(super) fn coder(reach: u64) -> Coder {
    let (code, _) = dictionary_for(reach);

    Coder::new(CODER_ID, vec![code])
}

/// Packs the folders of `job`. Gives the files that turned out to have no data.
pub(crate) fn pack<W: Write + Seek>(archive: &mut Archive<W>, job: Job) -> Result<Vec<usize>> {
    if !job.group.texts.is_empty() {
        return text::pack(archive, job);
    }

    let sizes = job.folder_sizes();
    let settings = stream_settings(Workload {
        level: job.options.level,
        dictionary_size: job.options.effective_dictionary_size().expect("LZMA2 has a dictionary"),
        threads: job.options.threads,
        size: sizes.iter().sum(),
        largest_stream: sizes.into_iter().max().unwrap_or(0),
    });
    let mut packer = Packer { archive, settings, progress: job.progress };
    let mut supply = job.supply();
    match job.group.filter {
        None => packer.pack(&mut supply)?,
        Some(Filter::X86) if splits_programs(job.options) => {
            packer.pack_split(BranchSplitter::new(&mut supply, job.file_sizes()))?;
        }
        Some(filter) => packer.pack_filtered(&mut supply, filter)?,
    }

    Ok(supply.into_empty_files())
}

/// Taking out the targets of branches makes programs smaller, but slower to unpack.
fn splits_programs(options: &CompressOptions) -> bool {
    options.level == LEVEL_ULTRA && options.password.is_none()
}

struct Packer<'a, 'o, W> {
    archive: &'a mut Archive<'o, W>,
    settings: StreamSettings,
    progress: &'a Progress,
}

impl<'o, W: Write + Seek> Packer<'_, 'o, W> {
    fn pack(&mut self, supply: &mut FileSupply) -> Result<()> {
        self.encode(supply, |archive, coder, files| archive.end_folder(vec![coder], files))
    }

    fn pack_filtered(&mut self, supply: &mut FileSupply, filter: Filter) -> Result<()> {
        self.settings.properties = filter.properties();

        self.encode(Filtered::new(supply, filter), |archive, coder, files| {
            archive.end_folder(vec![coder, filter.coder()], files)
        })
    }

    fn pack_split(&mut self, supply: BranchSplitter<&mut FileSupply>) -> Result<()> {
        let progress = self.progress;

        self.encode(supply, |archive, coder, folder| {
            let size_taken_out = folder.branches.size();
            archive.end_split_folder(coder, folder)?;
            progress.add_packed(size_taken_out);

            Ok(())
        })
    }

    /// Packs all that `supply` has. `end_folder` is told how to unpack each folder.
    fn encode<S: Supply<Error = Error>>(
        &mut self,
        supply: S,
        mut end_folder: impl FnMut(&mut Archive<'o, W>, Coder, S::Note) -> Result<()>,
    ) -> Result<()> {
        let progress = self.progress;
        let mut folder_size = 0;

        encode(&self.settings, supply, &report_to(progress), |Packed { bytes, source }| {
            self.archive.write(&bytes)?;
            progress.add_packed(source.length as u64);
            folder_size += source.length;
            let Some(note) = source.ending else {
                return Ok(());
            };

            let reach = std::mem::take(&mut folder_size).min(self.settings.reach);

            end_folder(self.archive, coder(reach as u64), note)
        })
    }
}

/// Counts what the encoder is done with, and stops it once the job is cancelled.
fn report_to(progress: &Progress) -> impl Fn(usize) -> std::result::Result<(), Cancelled> {
    |bytes| {
        progress.advance(bytes as u64);

        if progress.is_cancelled() { Err(Cancelled) } else { Ok(()) }
    }
}

/// Higher levels leave most threads without work on streams this short, and gain little.
const HIGHEST_LEVEL_IN_MEMORY: u8 = LEVEL_MAXIMUM;

/// Packs data that was read already.
pub(crate) struct MemoryPacker<'a> {
    pub options: &'a CompressOptions,
    pub properties: Properties,
    pub progress: &'a Progress,
}

impl MemoryPacker<'_> {
    /// Packs `data` as a stream of its own, and tells how to unpack it.
    pub fn pack(&self, data: &[u8]) -> Result<(Vec<u8>, Coder)> {
        let size = data.len() as u64;
        let level = self.options.level.min(HIGHEST_LEVEL_IN_MEMORY);
        let settings = stream_settings(Workload {
            level,
            dictionary_size: dictionary_size(level),
            threads: self.options.threads,
            size,
            largest_stream: size,
        });
        let settings = StreamSettings { properties: self.properties, ..settings };
        let mut packed = Vec::new();
        encode(&settings, InMemory { rest: Some(data) }, &report_to(self.progress), |part| {
            packed.extend(part.bytes);
            Ok(())
        })?;

        Ok((packed, coder(size.min(settings.reach as u64))))
    }
}

/// A single stream of data that was read already.
struct InMemory<'a> {
    rest: Option<&'a [u8]>,
}

impl Supply for InMemory<'_> {
    type Note = ();
    type Error = Cancelled;

    fn fill(&mut self, space: &mut [u8]) -> std::result::Result<Vec<Piece<()>>, Cancelled> {
        let Some(data) = self.rest.take() else {
            return Ok(Vec::new());
        };

        let length = data.len().min(space.len());
        let (next, rest) = data.split_at(length);
        space[..length].copy_from_slice(next);
        self.rest = (!rest.is_empty()).then_some(rest);
        let ending = rest.is_empty().then_some(());

        Ok(vec![Piece { length, ending }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::ArchiveFormat;

    #[test]
    fn data_in_memory_counts_until_the_job_is_cancelled() {
        let options = CompressOptions::new(ArchiveFormat::SevenZip);
        let progress = Progress::default();
        let packer = MemoryPacker { options: &options, properties: Properties::default(), progress: &progress };
        let data = [7; 100_000];

        packer.pack(&data).unwrap();
        assert_eq!(progress.done(), data.len() as u64);

        progress.cancel();
        assert!(packer.pack(&data).is_err());
    }
}
