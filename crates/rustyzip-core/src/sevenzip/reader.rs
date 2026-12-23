mod block_data;
mod budget;
mod chain;
mod decoding;
mod decryption;
mod files;
mod filter;
mod job;
mod plan;
#[cfg(test)]
mod tests;
mod units;

use std::io::{self, Read};
use std::path::Path;

use sevenz_rust2::{Archive, ArchiveEntry, Password, SIGNATURE_HEADER_SIZE};

use crate::archive_source::ArchiveSource;
use crate::entry::EntryInfo;
use crate::error::{Error, Result};
use crate::file_time::system_time;
use crate::output::{EntryHandler, EntryMeta};
use crate::progress::Progress;

use job::{Job, Limits};
use plan::Contents;

const UNIX_MODE_FLAG: u32 = 0x8000;
const UNIX_MODE_SHIFT: u32 = 16;
/// The bits of a mode that tell files, folders and links apart.
const UNIX_KIND_BITS: u32 = 0o170_000;
const UNIX_LINK: u32 = 0o120_000;

/// Where the start of an archive has the checksum of what follows it: the position, the size and
/// the checksum of the header, which is the last thing in the archive.
const START_CHECKSUM: usize = 8;
const HEADER_POSITION: usize = 12;
const HEADER_SIZE: usize = 20;

fn password_of(password: Option<&str>) -> Password {
    password.map_or_else(Password::empty, Password::from)
}

fn read_archive(source: &ArchiveSource, password: &Password) -> Result<Archive> {
    refuse_cut_off(source)?;

    Archive::read(&mut source.clone(), password).map_err(own_error)
}

fn refuse_cut_off(source: &ArchiveSource) -> Result<()> {
    let mut start = Vec::new();
    source.clone().take(SIGNATURE_HEADER_SIZE).read_to_end(&mut start)?;

    let is_cut_off = expected_end(&start).is_some_and(|end| end > source.len());
    if is_cut_off {
        let reason = "the archive is incomplete, its end is missing";

        return Err(Error::Io(io::Error::new(io::ErrorKind::UnexpectedEof, reason)));
    }

    Ok(())
}

/// Where an archive with this `start` ends, unless the start is damaged.
fn expected_end(start: &[u8]) -> Option<u64> {
    if start.len() < SIGNATURE_HEADER_SIZE as usize {
        return Some(SIGNATURE_HEADER_SIZE);
    }

    let checksum = u32::from_le_bytes(*start[START_CHECKSUM..].first_chunk()?);
    if checksum != crc32fast::hash(&start[HEADER_POSITION..]) {
        return None;
    }

    let position = u64::from_le_bytes(*start[HEADER_POSITION..].first_chunk()?);
    let size = u64::from_le_bytes(*start[HEADER_SIZE..].first_chunk()?);

    SIGNATURE_HEADER_SIZE.checked_add(position)?.checked_add(size)
}

fn own_error(error: sevenz_rust2::Error) -> Error {
    match error {
        sevenz_rust2::Error::PasswordRequired => Error::PasswordRequired,
        sevenz_rust2::Error::MaybeBadPassword(_) => Error::WrongPassword,
        sevenz_rust2::Error::Io(error, _) if error.raw_os_error().is_some() => Error::Io(error),
        other => Error::SevenZip(other),
    }
}

fn entry_meta(entry: &ArchiveEntry) -> EntryMeta<'_> {
    let modified = entry.has_last_modified_date.then(|| system_time(entry.last_modified_date.into())).flatten();
    let attributes = entry.has_windows_attributes.then_some(entry.windows_attributes);

    EntryMeta { path: &entry.name, modified, mode: unix_mode(entry), attributes }
}

fn unix_mode(entry: &ArchiveEntry) -> Option<u32> {
    let holds_unix_mode = entry.has_windows_attributes && entry.windows_attributes & UNIX_MODE_FLAG != 0;

    holds_unix_mode.then_some(entry.windows_attributes >> UNIX_MODE_SHIFT)
}

fn is_symbolic_link(entry: &ArchiveEntry) -> bool {
    unix_mode(entry).is_some_and(|mode| mode & UNIX_KIND_BITS == UNIX_LINK)
}

pub(crate) fn list(path: &Path, password: Option<&str>, progress: &Progress) -> Result<Vec<EntryInfo>> {
    let source = ArchiveSource::open(path, progress)?;
    let archive = read_archive(&source, &password_of(password))?;
    let entries = archive
        .files
        .iter()
        .enumerate()
        .map(|(index, entry)| EntryInfo {
            path: entry.name.clone(),
            is_dir: entry.is_directory,
            size: Some(entry.size),
            packed_size: (entry.compressed_size > 0).then_some(entry.compressed_size),
            modified: entry_meta(entry).modified,
            encrypted: archive.is_file_encrypted(index),
            method: None,
            crc: entry.has_crc.then_some(entry.crc as u32),
        })
        .collect();

    Ok(entries)
}

/// Unpacks the blocks side by side, and large ones with several threads if that is possible.
pub(crate) fn extract(
    path: &Path,
    password: Option<&str>,
    threads: usize,
    handler: &dyn EntryHandler,
    progress: &Progress,
) -> Result<()> {
    let source = ArchiveSource::open(path, progress)?;
    let contents = Contents::read(source, password_of(password), handler)?;

    Job::new(&contents, handler, Limits::of_this_computer(threads)).run()
}
