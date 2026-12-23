use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirEntry};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use rustyzip_core::{EntryInfo, volume_paths};

use crate::job::Listing;
use crate::text::file_name;

const ARCHIVE_SEPARATOR: char = '/';

#[derive(Clone)]
pub struct Row {
    pub name: String,
    pub folded_name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub packed: Option<u64>,
    pub modified: Option<SystemTime>,
}

impl Row {
    fn folder(name: &str, modified: Option<SystemTime>) -> Self {
        Self {
            name: name.to_string(),
            folded_name: name.to_lowercase(),
            is_dir: true,
            size: None,
            packed: None,
            modified,
        }
    }

    fn archived_file(name: &str, entry: &EntryInfo) -> Self {
        Self {
            name: name.to_string(),
            folded_name: name.to_lowercase(),
            is_dir: false,
            size: entry.size,
            packed: entry.packed_size,
            modified: entry.modified,
        }
    }

    fn on_disk(entry: &DirEntry) -> io::Result<Self> {
        let metadata = entry.metadata()?;
        let is_dir = is_folder(entry)?;
        let name = entry.file_name().to_string_lossy().into_owned();

        Ok(Self {
            folded_name: name.to_lowercase(),
            name,
            is_dir,
            size: (!is_dir).then_some(metadata.len()),
            packed: None,
            modified: Some(metadata.modified()?),
        })
    }
}

/// Only a link has to be looked up on disk; the folder's listing tells the type of all others.
fn is_folder(entry: &DirEntry) -> io::Result<bool> {
    let file_type = entry.file_type()?;

    Ok(file_type.is_dir() || file_type.is_symlink() && entry.path().is_dir())
}

pub struct ArchiveSummary {
    pub files: usize,
    pub original: Option<u64>,
    pub packed: u64,
    pub methods: BTreeSet<String>,
    pub encrypted: bool,
}

impl ArchiveSummary {
    fn of(listing: &Listing) -> io::Result<Self> {
        let files: Vec<&EntryInfo> = listing.entries.iter().filter(|entry| !entry.is_dir).collect();
        let volume_sizes: io::Result<Vec<u64>> =
            volume_paths(&listing.archive).iter().map(|volume| Ok(fs::metadata(volume)?.len())).collect();

        Ok(Self {
            files: files.len(),
            original: files.iter().map(|entry| entry.size).sum(),
            packed: volume_sizes?.iter().sum(),
            methods: files.iter().filter_map(|entry| entry.method.clone()).collect(),
            encrypted: files.iter().any(|entry| entry.encrypted),
        })
    }

    pub fn packed_fraction(&self) -> Option<f64> {
        let original = self.original.filter(|original| *original > 0)?;

        Some(self.packed as f64 / original as f64)
    }
}

pub struct Crumb {
    pub label: String,
    pub location: Location,
    pub names_archive: bool,
}

#[derive(Clone)]
pub struct ArchiveView {
    pub path: PathBuf,
    pub summary: Rc<ArchiveSummary>,
    entries: Rc<Vec<EntryInfo>>,
    folder: String,
}

impl ArchiveView {
    pub fn open(listing: Listing) -> io::Result<Self> {
        let summary = Rc::new(ArchiveSummary::of(&listing)?);

        Ok(Self { path: listing.archive, summary, entries: Rc::new(listing.entries), folder: String::new() })
    }

    fn crumbs(&self) -> Vec<Crumb> {
        let root = Crumb {
            label: file_name(&self.path),
            location: Location::Archive(self.inside(String::new())),
            names_archive: true,
        };
        let depths = self.folder.match_indices(ARCHIVE_SEPARATOR).map(|(end, _)| end).chain([self.folder.len()]);
        let folders = depths.filter(|end| *end > 0).map(|end| self.folder_crumb(&self.folder[..end]));

        std::iter::once(root).chain(folders).collect()
    }

    fn folder_crumb(&self, folder: &str) -> Crumb {
        let label = match folder.rsplit_once(ARCHIVE_SEPARATOR) {
            Some((_, name)) => name,
            None => folder,
        };

        Crumb {
            label: label.to_string(),
            location: Location::Archive(self.inside(folder.to_string())),
            names_archive: false,
        }
    }

    pub fn entry_path(&self, name: &str) -> String {
        format!("{}{name}", self.folder_prefix())
    }

    pub fn folder(&self) -> Option<&str> {
        (!self.folder.is_empty()).then_some(self.folder.as_str())
    }

    fn folder_prefix(&self) -> String {
        match self.folder() {
            Some(folder) => format!("{folder}{ARCHIVE_SEPARATOR}"),
            None => String::new(),
        }
    }

    fn inside(&self, folder: String) -> Self {
        Self { folder, ..self.clone() }
    }

    fn rows(&self) -> Vec<Row> {
        let prefix = self.folder_prefix();
        let mut rows: BTreeMap<String, Row> = BTreeMap::new();

        for row in self.entries.iter().filter_map(|entry| row_inside(&prefix, entry)) {
            let known_modified = rows.get(&row.name).and_then(|existing| existing.modified);
            let merged = Row { modified: row.modified.or(known_modified), ..row };
            rows.insert(merged.name.clone(), merged);
        }

        rows.into_values().collect()
    }
}

fn row_inside(prefix: &str, entry: &EntryInfo) -> Option<Row> {
    let path = entry.path.trim_end_matches(ARCHIVE_SEPARATOR);
    let inner = path.strip_prefix(prefix)?;

    match inner.split_once(ARCHIVE_SEPARATOR) {
        Some((folder, _)) => Some(Row::folder(folder, None)),
        None if entry.is_dir => Some(Row::folder(inner, entry.modified)),
        None => Some(Row::archived_file(inner, entry)),
    }
}

#[derive(Clone)]
pub enum Location {
    Folder(PathBuf),
    Archive(ArchiveView),
}

impl Location {
    pub fn rows(&self) -> io::Result<Vec<Row>> {
        match self {
            Location::Folder(path) => read_folder(path),
            Location::Archive(view) => Ok(view.rows()),
        }
    }

    pub fn child(&self, name: &str) -> Location {
        match self {
            Location::Folder(path) => Location::Folder(path.join(name)),
            Location::Archive(view) => Location::Archive(view.inside(view.entry_path(name))),
        }
    }

    pub fn is_archive(&self) -> bool {
        matches!(self, Location::Archive(_))
    }

    pub fn name(&self) -> String {
        match self {
            Location::Folder(path) => file_name(path),
            Location::Archive(view) => file_name(&view.path),
        }
    }

    pub fn crumbs(&self) -> Vec<Crumb> {
        match self {
            Location::Folder(path) => folder_crumbs(path),
            Location::Archive(view) => {
                let outside = view.path.parent().map(folder_crumbs).unwrap_or_default();

                outside.into_iter().chain(view.crumbs()).collect()
            }
        }
    }

    pub fn address(&self) -> String {
        match self {
            Location::Folder(path) => path.display().to_string(),
            Location::Archive(view) => view.path.display().to_string(),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Location::Folder(path) => path.display().to_string(),
            Location::Archive(view) => describe_archive(view),
        }
    }
}

fn describe_archive(view: &ArchiveView) -> String {
    match view.folder() {
        Some(folder) => view.path.join(folder).display().to_string(),
        None => view.path.display().to_string(),
    }
}

fn folder_crumbs(path: &Path) -> Vec<Crumb> {
    let mut crumbs: Vec<Crumb> = path
        .ancestors()
        .map(|folder| Crumb {
            label: file_name(folder),
            location: Location::Folder(folder.to_path_buf()),
            names_archive: false,
        })
        .collect();
    crumbs.reverse();

    crumbs
}

fn read_folder(path: &Path) -> io::Result<Vec<Row>> {
    fs::read_dir(path)?.map(|entry| Row::on_disk(&entry?)).collect()
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::testing::write_note;

    /// A junction, since only administrators may make symbolic links.
    #[cfg(windows)]
    fn link_folder(folder: &Path, link: &Path) {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(folder).output();

        assert!(made.unwrap().status.success());
    }

    #[cfg(unix)]
    fn link_folder(folder: &Path, link: &Path) {
        std::os::unix::fs::symlink(folder, link).unwrap();
    }

    #[test]
    fn folders_and_links_to_folders_can_be_opened() {
        let folder = TempDir::new().unwrap();
        let pictures = folder.path().join("pictures");
        fs::create_dir(&pictures).unwrap();
        link_folder(&pictures, &folder.path().join("shortcut"));
        write_note(folder.path());

        let mut rows = Location::Folder(folder.path().to_path_buf()).rows().unwrap();
        rows.sort_by(|left, right| left.name.cmp(&right.name));

        let kinds: Vec<(&str, bool)> = rows.iter().map(|row| (row.name.as_str(), row.is_dir)).collect();
        assert_eq!(kinds, [("note.txt", false), ("pictures", true), ("shortcut", true)]);
    }
}
