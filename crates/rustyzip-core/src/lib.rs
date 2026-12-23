//! The archive engine behind RustyZip: create, extract, test and list 7z, zip, tar and
//! compressed-stream archives, using every core.

mod archive_source;
mod deflate;
mod draft;
mod entry;
mod error;
mod file_time;
mod filters;
mod format;
mod levels;
mod lzma2;
mod memory;
mod naming;
mod options;
mod output;
mod positional;
mod progress;
mod sevenzip;
mod single_format;
mod size;
mod source;
mod streams;
mod tar_format;
#[cfg(test)]
mod test_data;
mod thread_pool;
mod volume;
mod zip_format;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub use entry::EntryInfo;
pub use error::{Error, Result};
pub use format::{ArchiveFormat, Method, StreamCodec};
pub use naming::{folder_named_after, is_archive_name, suggest_archive_path};
pub use options::{
    CompressOptions, ExtractOptions, LEVEL_FAST, LEVEL_FASTEST, LEVEL_MAXIMUM, LEVEL_NORMAL, LEVEL_STORE, LEVEL_ULTRA,
    OverwriteMode, OverwriteQuestion, available_threads,
};
pub use progress::Progress;
pub use size::{format_round_size, format_size, parse_size};
pub use volume::{first_output_path, volume_paths};

use draft::{Draft, VolumeWriter, existing_outputs};
use naming::readable;
use output::{EntryHandler, OutputTree, Tester};
use source::{SourceEntry, collect_sources, total_size};
use streams::StreamSettings;

/// Creates the archive `output` from `inputs`. Files are stored under their names, folders
/// with everything below them. A failed or cancelled job leaves no output behind.
pub fn compress(inputs: &[PathBuf], output: &Path, options: &CompressOptions, progress: &Progress) -> Result<()> {
    options.validate()?;
    let sources = collect_sources(inputs, &options.exclude, progress)?;
    refuse_output_among_sources(output, options.volume_size, &sources)?;
    progress.set_total(total_size(&sources));

    let draft = Draft::new(output, options.volume_size);

    let written = write_draft(&draft, &sources, options, progress);
    if written.is_err() {
        draft.discard();

        return settle(written, progress);
    }

    progress.match_packed_size();

    draft.publish()
}

fn write_draft(draft: &Draft, sources: &[SourceEntry], options: &CompressOptions, progress: &Progress) -> Result<()> {
    let mut output = draft.create(progress)?;
    write_archive(sources, &mut output, options, progress)?;
    output.flush()?;

    Ok(())
}

fn write_archive(
    sources: &[SourceEntry],
    output: &mut VolumeWriter,
    options: &CompressOptions,
    progress: &Progress,
) -> Result<()> {
    let settings = StreamSettings {
        level: options.level,
        threads: options.threads,
        dictionary_size: options.dictionary_size,
        progress,
    };
    let format = options.format;

    match format {
        ArchiveFormat::SevenZip => sevenzip::compress(sources, output, options, progress),
        ArchiveFormat::Zip => zip_format::compress(sources, output, options, progress),
        _ if format.is_tar() => tar_format::compress(sources, output, format.stream_codec(), settings, progress),
        _ => {
            let codec = format.stream_codec().expect("every other format is a single stream");
            single_format::compress(sources, output, codec, settings, progress)
        }
    }
}

/// An archive that replaces one of its own inputs would destroy that input.
fn refuse_output_among_sources(output: &Path, volume_size: Option<u64>, sources: &[SourceEntry]) -> Result<()> {
    for existing in existing_outputs(output, volume_size) {
        let existing = fs::canonicalize(&existing).map_err(Error::at(&existing))?;

        let is_input = sources.iter().any(|source| source.disk_path == existing);
        if is_input {
            return Err(Error::InvalidOption(format!("{} is one of the files being added", readable(&existing))));
        }
    }

    Ok(())
}

/// Reports a job stopped by [`Progress::cancel`] as cancelled, whatever error the
/// interrupted codec gave.
fn settle<T>(result: Result<T>, progress: &Progress) -> Result<T> {
    if result.is_err() && progress.is_cancelled() {
        return Err(Error::Cancelled);
    }

    result
}

pub fn extract(archive: &Path, options: &ExtractOptions, progress: &Progress) -> Result<()> {
    let tree = OutputTree::new(options);
    let password = options.password.as_deref();
    let result = read_entries(archive, password, options.threads, &tree, progress)
        .inspect(|()| tree.report_missing(progress))
        .and_then(|()| tree.finish_folders(progress))
        .and_then(|()| refuse_incomplete(progress));

    settle(result, progress).inspect_err(|error| {
        if error.ends_the_job() {
            tree.remove_unfinished(progress);
        }
    })
}

/// Decodes every entry and checks it against its checksum, writing nothing.
pub fn test(archive: &Path, password: Option<&str>, threads: usize, progress: &Progress) -> Result<()> {
    let result = read_entries(archive, password, threads, &Tester, progress);

    settle(result.and_then(|()| refuse_incomplete(progress)), progress)
}

/// What failed is among the warnings, the rest was unpacked.
fn refuse_incomplete(progress: &Progress) -> Result<()> {
    match progress.failed() {
        0 => Ok(()),
        failed => Err(Error::Incomplete(failed)),
    }
}

fn read_entries(
    archive: &Path,
    password: Option<&str>,
    threads: usize,
    handler: &dyn EntryHandler,
    progress: &Progress,
) -> Result<()> {
    if threads == 0 {
        return Err(Error::InvalidOption("threads must be at least 1".to_string()));
    }

    let format = ArchiveFormat::detect(archive)?;

    match format {
        ArchiveFormat::SevenZip => sevenzip::extract(archive, password, threads, handler, progress),
        ArchiveFormat::Zip => zip_format::extract(archive, password, threads, handler, progress),
        _ if format.is_tar() => tar_format::extract(archive, format.stream_codec(), threads, handler, progress),
        _ => {
            let codec = format.stream_codec().expect("every other format is a single stream");
            single_format::extract(archive, codec, threads, handler, progress)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceSummary {
    pub files: usize,
    pub folders: usize,
    pub bytes: u64,
    pub largest_file: u64,
}

/// What `compress` would pack from `inputs`, without packing it. Cancel `progress` to stop
/// the walk early.
pub fn summarize_sources(inputs: &[PathBuf], exclude: &[String], progress: &Progress) -> Result<SourceSummary> {
    let sources = collect_sources(inputs, exclude, progress)?;
    let folders = sources.iter().filter(|source| source.is_dir).count();

    Ok(SourceSummary {
        files: sources.len() - folders,
        folders,
        bytes: total_size(&sources),
        largest_file: sources.iter().map(|source| source.size).max().unwrap_or(0),
    })
}

pub fn list(archive: &Path, password: Option<&str>, progress: &Progress) -> Result<Vec<EntryInfo>> {
    let format = ArchiveFormat::detect(archive)?;
    let threads = available_threads();
    let result = match format {
        ArchiveFormat::SevenZip => sevenzip::list(archive, password, progress),
        ArchiveFormat::Zip => zip_format::list(archive, progress),
        _ if format.is_tar() => tar_format::list(archive, format.stream_codec(), threads, progress),
        _ => single_format::list(archive, progress),
    };

    settle(result, progress)
}
