use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use rayon::prelude::*;
use zip::read::{ZipArchiveMetadata, ZipFileEntry};
use zip::result::ZipError;
use zip::{System, ZipArchive};

use crate::archive_source::ArchiveSource;
use crate::entry::EntryInfo;
use crate::error::{Error, Result, keep_going};
use crate::output::{EntryHandler, EntryMeta};
use crate::progress::{PartProgress, Progress};
use crate::streams::DecoderSettings;
use crate::thread_pool::build_pool;

use super::entry_data::{EntryData, Settings};
use super::headers::DOS_ATTRIBUTES;
use super::times::modified_time;

/// How much of the archive one thread reads at a time. Entries that start there are unpacked together.
const NEIGHBORHOOD_SIZE: u64 = 1 << 20;
/// Creating a file takes longer than unpacking a small one, so a few of them are worth a thread.
const MOST_NEIGHBORS: usize = 64;
/// How much of a file is worth one more thread.
const LEAST_PER_THREAD: u64 = 1 << 20;

/// The directory at the end of an archive, which lists all entries.
struct Directory<'p> {
    entries: Arc<ZipArchiveMetadata>,
    archive: ArchiveSource<'p>,
}

impl<'p> Directory<'p> {
    fn read(path: &Path, progress: &'p Progress) -> Result<Self> {
        let archive = ZipArchive::new(ArchiveSource::open(path, progress)?).map_err(directory_error)?;

        Ok(Self { entries: archive.metadata(), archive: archive.into_inner() })
    }

    fn entry_info(&mut self, index: usize) -> Result<EntryInfo> {
        let entry = self.entries.entry(index)?;

        Ok(EntryInfo {
            path: entry.name()?.into_owned(),
            is_dir: entry.is_dir(),
            size: Some(entry.size()),
            packed_size: Some(entry.compressed_size()),
            modified: modified_time(&entry, &mut self.archive)?,
            encrypted: entry.encrypted(),
            method: Some(entry.compression().to_string()),
            crc: Some(entry.crc32()),
        })
    }

    fn wanted_entries(&mut self, handler: &dyn EntryHandler) -> Result<Vec<WantedEntry>> {
        let mut wanted = Vec::new();

        for index in 0..self.entries.len() {
            let entry = self.entries.entry(index)?;

            let name = entry.name()?;
            if handler.wants(&name) {
                wanted.push(WantedEntry {
                    index,
                    size: entry.size(),
                    modified: modified_time(&entry, &mut self.archive)?,
                    start: entry.header_start(),
                    is_encrypted: entry.encrypted(),
                    name: name.into_owned(),
                });
            }
        }

        Ok(wanted)
    }
}

/// The directory is at the end of the archive, which a broken download lacks.
fn directory_error(error: ZipError) -> Error {
    match Error::from(error) {
        Error::Io(error) if error.kind() == ErrorKind::InvalidData => {
            Error::Io(io::Error::new(ErrorKind::InvalidData, "the end of the archive is missing or damaged"))
        }
        other => other,
    }
}

/// Lists what the directory at the end of the archive says about each entry.
pub(crate) fn list(path: &Path, progress: &Progress) -> Result<Vec<EntryInfo>> {
    let mut directory = Directory::read(path, progress)?;

    (0..directory.entries.len()).map(|index| directory.entry_info(index)).collect()
}

/// The Windows attributes, if the entry comes from a system that has them.
fn windows_attributes(entry: &ZipFileEntry) -> Option<u32> {
    let has_attributes = matches!(entry.system(), System::Dos | System::VFAT | System::WindowsNTFS);

    has_attributes.then(|| entry.external_attributes() & DOS_ATTRIBUTES)
}

/// Unpacks the wanted entries on all threads.
pub(crate) fn extract(
    path: &Path,
    password: Option<&str>,
    threads: usize,
    handler: &dyn EntryHandler,
    progress: &Progress,
) -> Result<()> {
    let mut directory = Directory::read(path, progress)?;

    let wanted = directory.wanted_entries(handler)?;
    if password.is_none() && wanted.iter().any(|entry| entry.is_encrypted) {
        return Err(Error::PasswordRequired);
    }

    let total = wanted.iter().map(|entry| entry.size).sum();
    progress.set_total(total);

    let Directory { entries, archive } = directory;
    let size_per_thread = (total / threads as u64).max(LEAST_PER_THREAD);
    let unseen = &progress.unseen();
    let unpacker = Unpacker { entries: &entries, password, size_per_thread, handler, progress, unseen };
    let unpack_neighbors = |neighbors: &[WantedEntry]| {
        let mut archive = archive.clone();

        neighbors.iter().try_for_each(|entry| unpacker.unpack(entry, &mut archive))
    };
    let neighborhoods: Vec<&[WantedEntry]> = wanted.chunk_by(WantedEntry::is_near).collect();

    build_pool(threads)?.install(|| neighborhoods.into_par_iter().with_max_len(1).try_for_each(unpack_neighbors))
}

struct WantedEntry {
    index: usize,
    name: String,
    size: u64,
    modified: Option<SystemTime>,
    /// Where the entry starts in the archive.
    start: u64,
    is_encrypted: bool,
}

impl WantedEntry {
    /// Whether one thread should unpack both, so that it reads the archive in one go.
    fn is_near(&self, other: &Self) -> bool {
        let start_together = self.start / NEIGHBORHOOD_SIZE == other.start / NEIGHBORHOOD_SIZE;

        start_together && self.index / MOST_NEIGHBORS == other.index / MOST_NEIGHBORS
    }
}

/// What the threads that unpack an archive share.
struct Unpacker<'u> {
    entries: &'u ZipArchiveMetadata,
    password: Option<&'u str>,
    /// Large files get more than one thread, as far as the method allows that.
    size_per_thread: u64,
    handler: &'u dyn EntryHandler,
    progress: &'u Progress,
    /// The decoders count the packed data, which the user does not see.
    unseen: &'u Progress,
}

impl Unpacker<'_> {
    fn unpack(&self, wanted: &WantedEntry, archive: &mut ArchiveSource) -> Result<()> {
        let progress = PartProgress::new(self.progress, wanted.size);
        let unpacked = self.try_to_unpack(wanted, archive, &progress);
        keep_going(unpacked, &wanted.name, self.progress)?;
        progress.finish();

        Ok(())
    }

    fn try_to_unpack(&self, wanted: &WantedEntry, archive: &mut ArchiveSource, progress: &PartProgress) -> Result<()> {
        self.progress.check_cancelled()?;

        let entry = self.entries.entry(wanted.index)?;
        if entry.is_symlink() {
            self.progress.warn(format!("skipped {}: it is a symbolic link", wanted.name));

            return Ok(());
        }

        let meta = EntryMeta {
            path: &wanted.name,
            modified: wanted.modified,
            mode: entry.unix_mode(),
            attributes: windows_attributes(&entry),
        };

        if entry.is_dir() {
            return self.handler.directory(&meta);
        }

        let data = EntryData::open(entry, self.settings_for(wanted), archive)?;

        self.handler.file(&meta, &mut progress.follow(data))
    }

    fn settings_for(&self, wanted: &WantedEntry) -> Settings<'_> {
        let threads = (wanted.size / self.size_per_thread).max(1) as usize;

        Settings { password: self.password, decoder: DecoderSettings { threads, progress: self.unseen } }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use zip::write::SimpleFileOptions;
    use zip::{System, ZipArchive, ZipWriter};

    use super::{NEIGHBORHOOD_SIZE, WantedEntry, windows_attributes};

    fn sizes_of_neighborhoods(distance_of_entries: u64) -> Vec<usize> {
        let entry = |index| WantedEntry {
            index,
            name: String::new(),
            size: 0,
            modified: None,
            start: index as u64 * distance_of_entries,
            is_encrypted: false,
        };
        let entries: Vec<WantedEntry> = (0..100).map(entry).collect();

        entries.chunk_by(WantedEntry::is_near).map(<[_]>::len).collect()
    }

    #[test]
    fn neighborhoods_have_few_bytes_and_few_entries() {
        assert_eq!(sizes_of_neighborhoods(NEIGHBORHOOD_SIZE / 4), [4; 25]);
        assert_eq!(sizes_of_neighborhoods(100), [64, 36]);
    }

    #[test]
    fn only_entries_from_windows_have_its_attributes() {
        const READ_ONLY_AND_HIDDEN: u32 = 0x03;
        const UNIX_MODE: u32 = 0o100_600 << 16;

        let options = SimpleFileOptions::default().external_attributes(UNIX_MODE | READ_ONLY_AND_HIDDEN);
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("from Windows", options.system(System::Dos)).unwrap();
        writer.start_file("from Unix", options.system(System::Unix)).unwrap();
        let archive = ZipArchive::new(writer.finish().unwrap()).unwrap();
        let attributes = [0, 1].map(|index| windows_attributes(&archive.by_index_data(index).unwrap()));

        assert_eq!(attributes, [Some(READ_ONLY_AND_HIDDEN), None]);
    }
}
