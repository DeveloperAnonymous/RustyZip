mod batch;
mod metadata;
mod selection;

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use rayon::prelude::*;

use crate::error::{Error, Result, keep_going};
use crate::naming::readable;
use crate::options::{ExtractOptions, OverwriteMode};
use crate::progress::Progress;
use crate::thread_pool::build_pool;

pub(crate) use batch::BatchedFiles;
use selection::Selection;

const COPY_BUFFER_SIZE: usize = 256 * 1024;
#[cfg(windows)]
const WINDOWS_FORBIDDEN_CHARS: &[char] = &['<', '>', ':', '"', '|', '?', '*'];
#[cfg(windows)]
const WINDOWS_DROPPED_AT_THE_END: &[char] = &['.', ' '];

/// What a format reader knows about an entry it hands over.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EntryMeta<'p> {
    pub path: &'p str,
    pub modified: Option<SystemTime>,
    /// The Unix permissions.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub mode: Option<u32>,
    /// The Windows attributes, such as hidden and read-only.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub attributes: Option<u32>,
}

/// An [`EntryMeta`] for entries that are finished later.
pub(crate) struct OwnedMeta {
    path: String,
    modified: Option<SystemTime>,
    mode: Option<u32>,
    attributes: Option<u32>,
}

impl OwnedMeta {
    pub fn borrow(&self) -> EntryMeta<'_> {
        EntryMeta { path: &self.path, modified: self.modified, mode: self.mode, attributes: self.attributes }
    }
}

impl From<&EntryMeta<'_>> for OwnedMeta {
    fn from(entry: &EntryMeta) -> Self {
        Self { path: entry.path.to_string(), modified: entry.modified, mode: entry.mode, attributes: entry.attributes }
    }
}

/// Where a format reader sends entries: to disk when extracting, to nowhere when testing.
/// Shared between worker threads that decode different parts of an archive.
pub(crate) trait EntryHandler: Sync {
    /// Whether to hand over the entry at `path`. Has to be asked about every entry, since a
    /// selected path that none of them matches is reported as missing.
    fn wants(&self, path: &str) -> bool;
    /// Whether files are written, which many threads together do faster than one.
    fn writes_files(&self) -> bool;
    fn file(&self, entry: &EntryMeta, data: &mut dyn Read) -> Result<()>;
    /// A file whose data is in memory already.
    fn small_file(&self, entry: &EntryMeta, data: &[u8]) -> Result<()>;
    fn directory(&self, entry: &EntryMeta) -> Result<()>;
    /// Another name for the file at the archive path `original`, which came before.
    fn hard_link(&self, entry: &EntryMeta, original: &str) -> Result<()>;
}

/// Turns an archive path into a relative path that cannot leave the output folder.
pub(crate) fn safe_relative_path(archive_path: &str) -> Result<PathBuf> {
    let mut relative = PathBuf::new();

    for part in archive_path.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return Err(Error::UnsafePath(archive_path.to_string())),
            _ => relative.push(clean_component(part)),
        }
    }

    let escapes = relative.components().any(|component| !matches!(component, Component::Normal(_)));
    if escapes || relative.as_os_str().is_empty() {
        return Err(Error::UnsafePath(archive_path.to_string()));
    }

    Ok(relative)
}

#[cfg(windows)]
fn clean_component(part: &str) -> String {
    let is_forbidden = |character| character < ' ' || WINDOWS_FORBIDDEN_CHARS.contains(&character);
    let kept = part.trim_end_matches(WINDOWS_DROPPED_AT_THE_END);
    let dropped = part.len() - kept.len();
    let name = kept.replace(is_forbidden, "_") + &"_".repeat(dropped);

    if is_device(&name) { format!("_{name}") } else { name }
}

/// Whether a file of this name would be a device, such as `NUL`, which swallows all data. The
/// names depend on the version of Windows.
#[cfg(windows)]
fn is_device(name: &str) -> bool {
    const FOLDER: &str = r"C:\";

    std::path::absolute(Path::new(FOLDER).join(name)).is_ok_and(|path| !path.starts_with(FOLDER))
}

#[cfg(not(windows))]
fn clean_component(part: &str) -> String {
    part.to_string()
}

/// Unpacks entries into a folder on disk.
pub(crate) struct OutputTree<'a> {
    options: &'a ExtractOptions,
    selection: Selection<'a>,
    answer: OnceLock<Option<OverwriteMode>>,
    folders: Mutex<HashMap<PathBuf, OwnedMeta>>,
    /// Where files went whose own places were taken.
    renamed: Mutex<HashMap<PathBuf, PathBuf>>,
    /// The new files that were not written to their end.
    unfinished: Mutex<Vec<PathBuf>>,
}

/// A file that was not there before, and where it is.
struct NewFile {
    file: File,
    path: PathBuf,
}

impl<'a> OutputTree<'a> {
    pub fn new(options: &'a ExtractOptions) -> Self {
        Self {
            options,
            selection: Selection::of(&options.selection),
            answer: OnceLock::new(),
            folders: Mutex::default(),
            renamed: Mutex::default(),
            unfinished: Mutex::default(),
        }
    }

    fn target_path(&self, archive_path: &str) -> Result<PathBuf> {
        let relative = safe_relative_path(archive_path)?;

        if self.options.keep_paths {
            return Ok(self.options.output_dir.join(relative));
        }

        let file_name = relative.file_name().expect("a safe path has a last part");

        Ok(self.options.output_dir.join(file_name))
    }

    /// Lets `write` fill the new file for an entry, unless an existing one is left alone.
    fn write_file(&self, entry: &EntryMeta, write: impl FnOnce(&mut File) -> io::Result<()>) -> Result<()> {
        let Some(NewFile { mut file, path }) = self.create_file(entry)? else {
            return Ok(());
        };

        let written = write(&mut file).and_then(|()| metadata::apply_to_file(&file, entry));
        if written.is_err() {
            self.unfinished.lock().expect("unfinished lock poisoned").push(path);
        }

        Ok(written?)
    }

    /// The new file for an entry, or `None` to leave an existing one alone.
    fn create_file(&self, entry: &EntryMeta) -> Result<Option<NewFile>> {
        let target = self.target_path(entry.path)?;

        self.place(&target, |path| Ok(NewFile { file: metadata::create_file(path, entry)?, path: path.to_path_buf() }))
    }

    /// Runs `create` on `target`, or does what the overwrite mode says when a file is there. A
    /// folder in its place is an error.
    fn place<T>(&self, target: &Path, create: impl Fn(&Path) -> io::Result<T>) -> Result<Option<T>> {
        let created = create_in_folder(target, &create);

        let is_taken = created.as_ref().is_err_and(already_exists) && is_file(target);
        if !is_taken {
            return Ok(Some(created?));
        }

        match self.overwrite_mode(target)? {
            OverwriteMode::Fail => Err(Error::AlreadyExists(target.to_path_buf())),
            OverwriteMode::Skip => Ok(None),
            OverwriteMode::Overwrite => {
                fs::remove_file(target)?;
                Ok(Some(create(target)?))
            }
            OverwriteMode::RenameNew => Ok(Some(self.create_renamed(target, create)?)),
        }
    }

    /// What to do about `existing` and all other files that are already there.
    fn overwrite_mode(&self, existing: &Path) -> Result<OverwriteMode> {
        match &self.options.question {
            Some(ask) if self.options.overwrite == OverwriteMode::Fail => {
                self.answer.get_or_init(|| ask(existing)).ok_or(Error::Cancelled)
            }
            _ => Ok(self.options.overwrite),
        }
    }

    fn create_renamed<T>(&self, target: &Path, create: impl Fn(&Path) -> io::Result<T>) -> io::Result<T> {
        let (created, path) = (1..)
            .map(|number| numbered(target, number))
            .find_map(|path| match create(&path) {
                Err(error) if already_exists(&error) => None,
                created => Some((created, path)),
            })
            .expect("some numbered name is free");
        self.renamed.lock().expect("renamed lock poisoned").insert(target.to_path_buf(), path);

        created
    }

    /// Where the file at `archive_path` really is.
    fn written_path(&self, archive_path: &str) -> Result<PathBuf> {
        let target = self.target_path(archive_path)?;
        let renamed = self.renamed.lock().expect("renamed lock poisoned");

        Ok(renamed.get(&target).cloned().unwrap_or(target))
    }

    /// Notes each selected path that the archive does not have.
    pub fn report_missing(&self, progress: &Progress) {
        for path in self.options.selection.iter().filter(|path| !self.selection.is_found(path)) {
            progress.warn(format!("{path}: not found in the archive"));
        }
    }

    /// Removes the new files that were not written to their end, and notes those that stay.
    pub fn remove_unfinished(&self, progress: &Progress) {
        for path in self.unfinished.lock().expect("unfinished lock poisoned").iter() {
            if let Err(error) = fs::remove_file(path) {
                progress.warn(format!("{}: incomplete, but could not be removed: {error}", readable(path)));
            }
        }
    }

    /// Gives the folders their times and attributes. This comes last because every file written
    /// into a folder changes its time, and starts with the deepest folders because one that is
    /// closed for writing also closes what is below it.
    pub fn finish_folders(&self, progress: &Progress) -> Result<()> {
        let mut folders: Vec<_> = self.folders.lock().expect("folders lock poisoned").drain().collect();
        folders.sort_by_key(|(path, _)| Reverse(depth(path)));
        let pool = build_pool(self.options.threads.min(1 + folders.len()))?;

        pool.install(|| {
            folders
                .chunk_by(|(path, _), (next_path, _)| depth(path) == depth(next_path))
                .try_for_each(|level| level.par_iter().try_for_each(|(path, meta)| finish_folder(path, meta, progress)))
        })
    }
}

fn depth(folder: &Path) -> usize {
    folder.components().count()
}

fn finish_folder(folder: &Path, meta: &OwnedMeta, progress: &Progress) -> Result<()> {
    let entry = meta.borrow();
    let applied = metadata::apply_to_folder(folder, &entry);

    keep_going(applied.map_err(Error::Io), entry.path, progress)
}

fn already_exists(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::AlreadyExists
}

fn is_file(target: &Path) -> bool {
    fs::symlink_metadata(target).is_ok_and(|there| !there.is_dir())
}

/// Runs `create` on `target`, and makes the folder around it when that is missing.
fn create_in_folder<T>(target: &Path, create: impl Fn(&Path) -> io::Result<T>) -> io::Result<T> {
    match (create(target), target.parent()) {
        (Err(error), Some(folder)) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(folder)?;
            create(target)
        }
        (created, _) => created,
    }
}

/// `name.ext` as `name (1).ext`.
fn numbered(target: &Path, number: u64) -> PathBuf {
    let stem = target.file_stem().unwrap_or_default().to_string_lossy();
    let extension = target.extension().map(|extension| format!(".{}", extension.to_string_lossy())).unwrap_or_default();

    target.with_file_name(format!("{stem} ({number}){extension}"))
}

impl EntryHandler for OutputTree<'_> {
    fn writes_files(&self) -> bool {
        true
    }

    fn wants(&self, path: &str) -> bool {
        self.selection.takes(path)
    }

    fn file(&self, entry: &EntryMeta, data: &mut dyn Read) -> Result<()> {
        self.write_file(entry, |file| copy_data(data, file))
    }

    fn small_file(&self, entry: &EntryMeta, data: &[u8]) -> Result<()> {
        self.write_file(entry, |file| file.write_all(data))
    }

    fn directory(&self, entry: &EntryMeta) -> Result<()> {
        if !self.options.keep_paths {
            return Ok(());
        }

        let path = self.target_path(entry.path)?;
        fs::create_dir_all(&path)?;
        self.folders.lock().expect("folders lock poisoned").insert(path, OwnedMeta::from(entry));

        Ok(())
    }

    fn hard_link(&self, entry: &EntryMeta, original: &str) -> Result<()> {
        let target = self.target_path(entry.path)?;

        // A tar that was given the same file twice holds it the second time as a link to itself.
        let is_there_already = self.target_path(original)? == target;
        if is_there_already {
            return Ok(());
        }

        let original = self.written_path(original)?;
        self.place(&target, |path| fs::hard_link(&original, path)).map_err(|error| match error {
            Error::Io(source) => Error::File { path: original.clone(), source },
            other => other,
        })?;

        Ok(())
    }
}

thread_local! {
    static COPY_BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn copy_data(data: &mut dyn Read, out: &mut dyn Write) -> io::Result<()> {
    let mut buffer = COPY_BUFFER.take();
    buffer.resize(COPY_BUFFER_SIZE, 0);
    let copied = copy_through(&mut buffer, data, out);
    COPY_BUFFER.set(buffer);

    copied
}

fn copy_through(buffer: &mut [u8], data: &mut dyn Read, out: &mut dyn Write) -> io::Result<()> {
    loop {
        let filled = fill(buffer, data)?;
        out.write_all(&buffer[..filled])?;

        if filled < buffer.len() {
            return Ok(());
        }
    }
}

/// Reads until `space` is full or the data ends, and tells how much there is.
fn fill(space: &mut [u8], data: &mut dyn Read) -> io::Result<usize> {
    let mut filled = 0;
    while filled < space.len() {
        match data.read(&mut space[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }

    Ok(filled)
}

/// Reads every entry to the end, so each codec checks its CRC, and writes nothing.
pub(crate) struct Tester;

impl EntryHandler for Tester {
    fn writes_files(&self) -> bool {
        false
    }

    fn wants(&self, _path: &str) -> bool {
        true
    }

    fn file(&self, _entry: &EntryMeta, data: &mut dyn Read) -> Result<()> {
        copy_data(data, &mut io::sink())?;

        Ok(())
    }

    fn small_file(&self, _entry: &EntryMeta, _data: &[u8]) -> Result<()> {
        Ok(())
    }

    fn directory(&self, _entry: &EntryMeta) -> Result<()> {
        Ok(())
    }

    fn hard_link(&self, _entry: &EntryMeta, _original: &str) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;

    fn entry(path: &str) -> EntryMeta<'_> {
        EntryMeta { path, modified: None, mode: None, attributes: None }
    }

    #[test]
    fn unsafe_names_are_refused() {
        for name in ["..", "../a", "a/../../b", "a\\..\\b", "", "/", ".", "a/.."] {
            assert!(matches!(safe_relative_path(name), Err(Error::UnsafePath(_))), "{name}");
        }
    }

    #[test]
    fn names_are_taken_from_the_output_folder_on() {
        let path: PathBuf = ["folder", "file"].iter().collect();

        for name in ["folder/file", "folder\\file", "/folder//file", "./folder/./file"] {
            assert_eq!(safe_relative_path(name).unwrap(), path, "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn names_that_windows_does_not_take_are_changed() {
        let changes = [
            ("a:b", "a_b"),
            ("Icon\r", "Icon_"),
            ("folder /file", "folder_/file"),
            ("folder./end. .", "folder_/end___"),
            ("a/.. /.../ /b", "a/___/___/_/b"),
            ("NUL", "_NUL"),
            ("nul /NUL", "nul_/_NUL"),
            (" a.b c", " a.b c"),
        ];

        for (name, changed) in changes {
            assert_eq!(safe_relative_path(name).unwrap(), Path::new(changed), "{name}");
        }
    }

    #[test]
    fn hard_links_stay_inside_the_output_folder() {
        let work = TempDir::new().unwrap();
        fs::write(work.path().join("secret"), "secret").unwrap();
        let options = ExtractOptions::new(work.path().join("out"));
        let tree = OutputTree::new(&options);

        assert!(matches!(tree.hard_link(&entry("link"), "../secret"), Err(Error::UnsafePath(_))));
        assert!(matches!(tree.hard_link(&entry("../link"), "file"), Err(Error::UnsafePath(_))));
        assert!(!options.output_dir.exists());
    }

    #[test]
    fn hard_links_follow_files_that_got_another_name() {
        let work = TempDir::new().unwrap();
        fs::write(work.path().join("file"), "was here before").unwrap();
        let options = ExtractOptions { overwrite: OverwriteMode::RenameNew, ..ExtractOptions::new(work.path()) };
        let tree = OutputTree::new(&options);
        tree.small_file(&entry("file"), b"from the archive").unwrap();
        tree.hard_link(&entry("folder/link"), "file").unwrap();

        assert_eq!(fs::read(work.path().join("folder/link")).unwrap(), b"from the archive");
        assert_eq!(fs::read(work.path().join("file")).unwrap(), b"was here before");
    }

    #[test]
    fn a_hard_link_to_the_same_place_leaves_the_file_there() {
        use OverwriteMode::*;

        let work = TempDir::new().unwrap();

        for overwrite in [Fail, Overwrite, Skip, RenameNew] {
            let output_dir = work.path().join(format!("{overwrite:?}"));
            let options = ExtractOptions { overwrite, ..ExtractOptions::new(&output_dir) };
            let tree = OutputTree::new(&options);
            tree.small_file(&entry("file"), b"from the archive").unwrap();
            tree.hard_link(&entry("./file"), "file").unwrap();

            assert_eq!(fs::read(output_dir.join("file")).unwrap(), b"from the archive", "{overwrite:?}");
            assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 1, "{overwrite:?}");
        }
    }

    /// Data that ends in an error.
    struct Broken<'d>(&'d [u8]);

    impl Read for Broken<'_> {
        fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
            match self.0.read(space)? {
                0 => Err(io::Error::other("no more")),
                read => Ok(read),
            }
        }
    }

    #[test]
    fn only_new_files_that_were_not_finished_are_removed() {
        use OverwriteMode::*;

        let work = TempDir::new().unwrap();

        for (overwrite, is_old_left) in [(Fail, true), (RenameNew, true), (Overwrite, false)] {
            let output_dir = work.path().join(format!("{overwrite:?}"));
            fs::create_dir(&output_dir).unwrap();
            fs::write(output_dir.join("old"), "was here before").unwrap();
            let options = ExtractOptions { overwrite, ..ExtractOptions::new(&output_dir) };
            let tree = OutputTree::new(&options);
            tree.file(&entry("whole"), &mut &b"all of it"[..]).unwrap();
            tree.file(&entry("old"), &mut Broken(b"a part")).unwrap_err();
            tree.file(&entry("new"), &mut Broken(b"a part")).unwrap_err();
            tree.remove_unfinished(&Progress::default());

            assert_eq!(fs::read(output_dir.join("whole")).unwrap(), b"all of it");
            assert_eq!(output_dir.join("old").exists(), is_old_left, "{overwrite:?}");
            assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 1 + usize::from(is_old_left), "{overwrite:?}");
        }
    }

    #[test]
    fn an_unfinished_file_that_cannot_be_removed_is_named() {
        let work = TempDir::new().unwrap();
        let options = ExtractOptions::new(work.path());
        let tree = OutputTree::new(&options);
        let progress = Progress::default();
        tree.file(&entry("gone"), &mut Broken(b"a part")).unwrap_err();
        tree.file(&entry("other"), &mut Broken(b"a part")).unwrap_err();
        fs::remove_file(work.path().join("gone")).unwrap();
        tree.remove_unfinished(&progress);

        assert!(!work.path().join("other").exists());
        assert_eq!(progress.warnings().len(), 1, "{:?}", progress.warnings());
        assert!(progress.warnings()[0].contains("gone: incomplete, but could not be removed"));
    }

    #[test]
    fn a_folder_that_comes_twice_gets_its_last_time() {
        let work = TempDir::new().unwrap();
        let options = ExtractOptions::new(work.path());
        let tree = OutputTree::new(&options);
        let first = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let last = first + Duration::from_secs(1000);

        for modified in [first, last] {
            tree.directory(&EntryMeta { modified: Some(modified), ..entry("folder") }).unwrap();
        }

        tree.finish_folders(&Progress::default()).unwrap();

        assert_eq!(fs::metadata(work.path().join("folder")).unwrap().modified().unwrap(), last);
    }

    #[test]
    fn data_that_comes_in_bits_is_written_in_large_pieces() {
        struct Bits(usize);

        impl Read for Bits {
            fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
                let count = self.0.min(space.len()).min(1000);
                space[..count].fill(1);
                self.0 -= count;

                Ok(count)
            }
        }

        struct Sizes(Vec<usize>);

        impl Write for Sizes {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                self.0.push(data.len());

                Ok(data.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut written = Sizes(Vec::new());
        copy_data(&mut Bits(2 * COPY_BUFFER_SIZE + 5), &mut written).unwrap();

        assert_eq!(written.0, [COPY_BUFFER_SIZE, COPY_BUFFER_SIZE, 5]);
    }
}
