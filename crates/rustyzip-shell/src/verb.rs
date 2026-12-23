use std::path::{Path, PathBuf};

use rustyzip_core::{ArchiveFormat, folder_named_after, is_archive_name, suggest_archive_path};
use windows_core::Result;

/// The first two items tell whether a name comes from a single item or from the folder around many.
const NAMING_ITEMS: u32 = 2;

/// What is selected in Explorer. Each path costs a call into the shell, and there can be
/// thousands of them, so a menu entry only asks for those it needs.
pub trait Selection {
    fn count(&self) -> Result<u32>;
    fn path(&self, index: u32) -> Result<PathBuf>;
}

/// One entry of the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Open,
    ExtractFiles,
    ExtractHere,
    ExtractToFolder,
    Test,
    AddToArchive,
    AddToSevenZip,
    AddToZip,
}

impl Verb {
    pub const ALL: [Verb; 8] = [
        Verb::Open,
        Verb::ExtractFiles,
        Verb::ExtractHere,
        Verb::ExtractToFolder,
        Verb::Test,
        Verb::AddToArchive,
        Verb::AddToSevenZip,
        Verb::AddToZip,
    ];

    pub fn applies_to(self, selection: &impl Selection) -> Result<bool> {
        match self {
            Verb::Open | Verb::ExtractFiles => Ok(selection.count()? == 1 && holds_only_archives(selection)?),
            Verb::ExtractHere | Verb::Test => holds_only_archives(selection),
            Verb::ExtractToFolder => Ok(self.title(selection)?.is_some() && holds_only_archives(selection)?),
            Verb::AddToArchive => Ok(selection.count()? > 0),
            Verb::AddToSevenZip | Verb::AddToZip => Ok(self.title(selection)?.is_some()),
        }
    }

    /// `None` when the entry has no file to name itself after.
    pub fn title(self, selection: &impl Selection) -> Result<Option<String>> {
        match self {
            Verb::Open => fixed_title("Open archive"),
            Verb::ExtractFiles => fixed_title("Extract files..."),
            Verb::ExtractHere => fixed_title("Extract here"),
            Verb::ExtractToFolder => Ok(extract_title(&naming_paths(selection)?)),
            Verb::Test => fixed_title("Test archive"),
            Verb::AddToArchive => fixed_title("Add to archive..."),
            Verb::AddToSevenZip => Ok(add_title(&naming_paths(selection)?, ArchiveFormat::SevenZip)),
            Verb::AddToZip => Ok(add_title(&naming_paths(selection)?, ArchiveFormat::Zip)),
        }
    }

    /// The launch mode of `rustyzip.exe` that does the work.
    pub fn arguments(self) -> &'static [&'static str] {
        match self {
            Verb::Open => &[],
            Verb::ExtractFiles => &["extract"],
            Verb::ExtractHere => &["extract-here"],
            Verb::ExtractToFolder => &["extract-to"],
            Verb::Test => &["test"],
            Verb::AddToArchive => &["compress"],
            Verb::AddToSevenZip => &["add-to", "7z"],
            Verb::AddToZip => &["add-to", "zip"],
        }
    }
}

fn holds_only_archives(selection: &impl Selection) -> Result<bool> {
    let count = selection.count()?;

    for index in 0..count {
        if !is_archive(&selection.path(index)?) {
            return Ok(false);
        }
    }

    Ok(count > 0)
}

fn is_archive(path: &Path) -> bool {
    is_archive_name(path) && path.is_file()
}

fn fixed_title(title: &str) -> Result<Option<String>> {
    Ok(Some(title.to_string()))
}

fn naming_paths(selection: &impl Selection) -> Result<Vec<PathBuf>> {
    (0..selection.count()?.min(NAMING_ITEMS)).map(|index| selection.path(index)).collect()
}

fn extract_title(archives: &[PathBuf]) -> Option<String> {
    let folder = match archives {
        [archive] => menu_name(&folder_named_after(archive)?)?,
        _ => "*".to_string(),
    };

    Some(format!("Extract to \"{folder}\\\""))
}

fn add_title(items: &[PathBuf], format: ArchiveFormat) -> Option<String> {
    let archive = suggest_archive_path(items, format)?;

    Some(format!("Add to \"{}\"", menu_name(&archive)?))
}

/// Menus take a single `&` as a shortcut mark, so a real one is doubled.
fn menu_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_string_lossy().replace('&', "&&"))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    struct Files {
        paths: Vec<PathBuf>,
        paths_read: Cell<usize>,
    }

    impl Files {
        fn create(folder: &TempDir, names: &[&str]) -> Self {
            let paths: Vec<PathBuf> = names.iter().map(|name| folder.path().join(name)).collect();

            for path in &paths {
                fs::write(path, b"").unwrap();
            }

            Self { paths, paths_read: Cell::new(0) }
        }
    }

    impl Selection for Files {
        fn count(&self) -> Result<u32> {
            Ok(self.paths.len() as u32)
        }

        fn path(&self, index: u32) -> Result<PathBuf> {
            self.paths_read.set(self.paths_read.get() + 1);

            Ok(self.paths[index as usize].clone())
        }
    }

    fn shown(selection: &Files) -> Vec<Verb> {
        Verb::ALL.into_iter().filter(|verb| verb.applies_to(selection).unwrap()).collect()
    }

    fn title(verb: Verb, selection: &Files) -> String {
        verb.title(selection).unwrap().unwrap()
    }

    #[test]
    fn one_archive_gets_every_entry() {
        let folder = TempDir::new().unwrap();
        let archive = Files::create(&folder, &["R&D.tar.gz"]);

        assert_eq!(shown(&archive), Verb::ALL);
        assert_eq!(title(Verb::ExtractToFolder, &archive), "Extract to \"R&&D\\\"");
        assert_eq!(title(Verb::AddToZip, &archive), "Add to \"R&&D.tar.gz.zip\"");
    }

    #[test]
    fn many_archives_cannot_be_opened_together() {
        let folder = TempDir::new().unwrap();
        let archives = Files::create(&folder, &["a.7z", "b.zip"]);

        assert!(!shown(&archives).contains(&Verb::Open));
        assert!(!shown(&archives).contains(&Verb::ExtractFiles));
        assert!(shown(&archives).contains(&Verb::ExtractHere));
        assert_eq!(title(Verb::ExtractToFolder, &archives), "Extract to \"*\\\"");
    }

    #[test]
    fn plain_files_can_only_be_added() {
        let folder = TempDir::new().unwrap();
        let files = Files::create(&folder, &["a.7z", "notes.txt"]);

        assert_eq!(shown(&files), [Verb::AddToArchive, Verb::AddToSevenZip, Verb::AddToZip]);
    }

    #[test]
    fn nothing_selected_shows_nothing() {
        let folder = TempDir::new().unwrap();

        assert_eq!(shown(&Files::create(&folder, &[])), []);
    }

    #[test]
    fn the_first_plain_file_ends_the_search_for_archives() {
        let folder = TempDir::new().unwrap();
        let files = Files::create(&folder, &["a.7z", "notes.txt", "b.7z", "c.7z"]);

        assert!(!Verb::Test.applies_to(&files).unwrap());
        assert_eq!(files.paths_read.get(), 2);
    }

    #[test]
    fn a_title_reads_no_more_than_two_paths() {
        let folder = TempDir::new().unwrap();
        let files = Files::create(&folder, &["a.txt", "b.txt", "c.txt", "d.txt"]);

        title(Verb::AddToZip, &files);

        assert_eq!(files.paths_read.get(), 2);
    }

    #[test]
    fn a_fixed_title_reads_no_path() {
        let folder = TempDir::new().unwrap();
        let files = Files::create(&folder, &["a.txt", "b.txt"]);

        title(Verb::AddToArchive, &files);

        assert!(Verb::AddToArchive.applies_to(&files).unwrap());
        assert_eq!(files.paths_read.get(), 0);
    }
}
