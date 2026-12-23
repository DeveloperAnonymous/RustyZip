use std::io::{self, Read};
use std::time::{Duration, SystemTime};

use tar::{Entry, EntryType, Header};

/// GNU tar gives the folders of incremental backups a type of their own.
const BACKED_UP_FOLDER: u8 = b'D';
const SPARSE_RECORDS: &[u8] = b"GNU.sparse.";

/// A file, a folder or something else in a tar.
pub(super) struct Member<'d> {
    pub path: String,
    pub kind: Kind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub mode: Option<u32>,
    pub data: &'d mut dyn Read,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Folder,
    File,
    /// A file without its zeros, and with a list of where they belong in front of the data.
    SparseFile,
    /// Another name for the file at this path, which came before.
    HardLink(String),
    /// Something that is not unpacked, in the words of the user.
    Other(&'static str),
}

impl<'d> Member<'d> {
    /// `None` if the entry is only about the tar: a remark, or the folder that everything is in.
    pub fn of(entry: &'d mut Entry<'_, impl Read>) -> io::Result<Option<Self>> {
        let kind = Kind::of(entry)?;
        let path = archive_path(&entry.path_bytes());
        let header = entry.header();

        let is_top_folder = kind == Kind::Folder && path.is_empty();
        if is_top_folder || header.entry_type().is_pax_global_extensions() {
            return Ok(None);
        }

        Ok(Some(Self {
            path,
            kind,
            size: entry.size(),
            modified: modified_time(header),
            mode: header.mode().ok(),
            data: entry,
        }))
    }
}

impl Kind {
    fn of(entry: &mut Entry<impl Read>) -> io::Result<Self> {
        if is_sparse(entry)? {
            return Ok(Self::SparseFile);
        }

        // In old tars, only the name tells that something is a folder.
        let is_named_like_a_folder = entry.path_bytes().ends_with(b"/");

        Ok(match entry.header().entry_type() {
            EntryType::Directory => Self::Folder,
            other if other.as_byte() == BACKED_UP_FOLDER => Self::Folder,
            EntryType::Regular | EntryType::Continuous if is_named_like_a_folder => Self::Folder,
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => Self::File,
            EntryType::Link => match entry.link_name_bytes() {
                Some(original) => Self::HardLink(archive_path(&original)),
                None => Self::Other("a link to nothing"),
            },
            EntryType::Symlink => Self::Other("a symbolic link"),
            _ => Self::Other("neither a file nor a folder"),
        })
    }
}

/// Whether the entry is a sparse file as GNU tar and the tar of Windows put it into a PAX archive.
fn is_sparse(entry: &mut Entry<impl Read>) -> io::Result<bool> {
    let mut records = entry.pax_extensions()?.into_iter().flatten().flatten();

    Ok(records.any(|record| record.key_bytes().starts_with(SPARSE_RECORDS)))
}

/// The path without the `.` for the folder that a tar was made in. A tar does not tell the
/// encoding of its names. In those that are not UTF-8, some letters become
/// [`char::REPLACEMENT_CHARACTER`].
fn archive_path(name: &[u8]) -> String {
    let path = String::from_utf8_lossy(name).replace('\\', "/");

    match path.trim_start_matches("./") {
        "." => String::new(),
        inner => inner.to_string(),
    }
}

/// Times before 1970 are negative.
pub(super) fn modified_time(header: &Header) -> Option<SystemTime> {
    let seconds = header.mtime().ok()? as i64;
    let distance = Duration::from_secs(seconds.unsigned_abs());

    if seconds < 0 {
        SystemTime::UNIX_EPOCH.checked_sub(distance)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(distance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_start_below_the_folder_the_tar_was_made_in() {
        for (name, path) in [
            ("./", ""),
            (".", ""),
            ("./a/b", "a/b"),
            ("././a", "a"),
            ("a/./b", "a/./b"),
            (".hidden", ".hidden"),
            ("../a", "../a"),
            ("a\\b", "a/b"),
        ] {
            assert_eq!(archive_path(name.as_bytes()), path, "{name}");
        }
    }
}
