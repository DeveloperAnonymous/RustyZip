use std::fs::File;
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};

use crate::archive_source::ArchiveSource;
use crate::entry::EntryInfo;
use crate::error::{Error, Result};
use crate::format::StreamCodec;
use crate::output::{EntryHandler, EntryMeta};
use crate::progress::Progress;
use crate::source::{OpenSource, SourceEntry};
use crate::streams::{DecoderSettings, StreamJob, StreamSettings, decoder, pack};
use crate::volume::strip_volume_suffix;

pub(crate) fn compress<W: Write + Seek>(
    sources: &[SourceEntry],
    output: W,
    codec: StreamCodec,
    settings: StreamSettings,
    progress: &Progress,
) -> Result<()> {
    let source = require_one_file(sources)?;
    let path = &source.disk_path;
    let open = open_file(path).map_err(Error::at(path))?;
    progress.set_total(open.size);
    let job = StreamJob { codec: Some(codec), expected_size: open.size, settings };

    pack(job, output, |loader| loader.add_pieces(open, path))
}

fn open_file(path: &Path) -> io::Result<OpenSource> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();

    Ok(OpenSource { file, size })
}

fn require_one_file(sources: &[SourceEntry]) -> Result<&SourceEntry> {
    match sources {
        [single] if !single.is_dir => Ok(single),
        _ => Err(Error::InvalidOption(
            "this format holds a single file; use a tar format for folders or many files".to_string(),
        )),
    }
}

/// The name of the one file inside: the archive's name without its codec extension.
fn inner_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    let name = strip_volume_suffix(&name).map(str::to_string).unwrap_or(name);

    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => format!("{name}.out"),
    }
}

pub(crate) fn list(path: &Path, progress: &Progress) -> Result<Vec<EntryInfo>> {
    let source = ArchiveSource::open(path, progress)?;

    Ok(vec![EntryInfo {
        path: inner_name(path),
        is_dir: false,
        size: None,
        packed_size: Some(source.len()),
        modified: None,
        encrypted: false,
        method: None,
        crc: None,
    }])
}

pub(crate) fn extract(
    path: &Path,
    codec: StreamCodec,
    threads: usize,
    handler: &dyn EntryHandler,
    progress: &Progress,
) -> Result<()> {
    let source = ArchiveSource::open(path, progress)?;
    progress.set_total(source.len());

    let name = inner_name(path);
    if !handler.wants(&name) {
        return Ok(());
    }

    let modified = Some(File::open(path)?.metadata()?.modified()?);
    let meta = EntryMeta { path: &name, modified, mode: None, attributes: None };
    let settings = DecoderSettings { threads, progress };
    let mut data = decoder(codec, source, settings)?;

    handler.file(&meta, &mut data).map_err(|error| name_unwritable(error, &name))
}

/// Says which file could not be written. What is wrong with the archive speaks for itself.
fn name_unwritable(error: Error, name: &str) -> Error {
    match error {
        Error::Io(source) if source.raw_os_error().is_some() => Error::File { path: PathBuf::from(name), source },
        other => other,
    }
}
