use std::fmt::Display;
use std::fs::{self, DirEntry, File, Metadata};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use std::{io, iter};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use rayon::prelude::*;

use crate::error::{Error, Result};
use crate::naming::readable;
use crate::options::available_threads;
use crate::positional::read_exact_at;
use crate::progress::Progress;
use crate::thread_pool::build_pool;

/// A file or folder on disk, and the path it gets inside the archive.
#[derive(Debug, Clone)]
pub struct SourceEntry {
    pub disk_path: PathBuf,
    pub archive_path: String,
    pub is_dir: bool,
    /// The size found by the walk. It may be outdated: [`SourceEntry::open`] tells the real one.
    pub size: u64,
    pub modified: SystemTime,
    #[cfg(windows)]
    pub attributes: u32,
    #[cfg(unix)]
    pub mode: u32,
}

/// A source opened for reading, and how much of it to read. What a file gains later stays out.
#[derive(Debug)]
pub(crate) struct OpenSource {
    pub file: File,
    pub size: u64,
}

impl SourceEntry {
    fn new(disk_path: PathBuf, archive_path: String, metadata: &Metadata) -> io::Result<Self> {
        let is_dir = metadata.is_dir();

        Ok(Self {
            disk_path,
            archive_path,
            is_dir,
            size: if is_dir { 0 } else { metadata.len() },
            modified: metadata.modified()?,
            #[cfg(windows)]
            attributes: std::os::windows::fs::MetadataExt::file_attributes(metadata),
            #[cfg(unix)]
            mode: std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()),
        })
    }

    /// Opens the file. One that cannot be opened is left out of the archive with a warning, so
    /// that a single locked file does not cost the user all the others.
    pub(crate) fn open(&self, progress: &Progress) -> Option<OpenSource> {
        self.open_unlocked().inspect_err(|error| warn_left_out(progress, &self.disk_path, error)).ok()
    }

    /// Windows also opens files whose data is locked. Only reading shows that.
    fn open_unlocked(&self) -> io::Result<OpenSource> {
        let file = File::open(&self.disk_path)?;

        let size = file.metadata()?.len();
        if size > 0 {
            read_exact_at(&file, &mut [0], 0)?;
        }

        Ok(OpenSource { file, size })
    }
}

pub(crate) fn warn_left_out(progress: &Progress, path: &Path, reason: impl Display) {
    progress.warn(format!("left out {}: {reason}", readable(path)));
}

/// Walks `inputs`: each file is stored under its name, each folder with everything below it.
/// Stops with [`Error::Cancelled`] once `progress` is cancelled.
pub fn collect_sources(inputs: &[PathBuf], exclude: &[String], progress: &Progress) -> Result<Vec<SourceEntry>> {
    let walker = Walker { excluded: build_glob_set(exclude)?, progress };
    let pool = build_pool(available_threads())?;
    let mut entries = Vec::new();

    for input in inputs {
        entries.extend(pool.install(|| walker.walk_input(input))?);
    }

    Ok(entries)
}

/// Windows takes names that only differ in upper and lower case for the same.
fn build_glob_set(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();

    for pattern in patterns {
        builder.add(GlobBuilder::new(pattern).case_insensitive(cfg!(windows)).build()?);
    }

    Ok(builder.build()?)
}

/// A link has a name of its own. Any other input is called what it is called on the disk, however
/// the user wrote it.
fn input_name(input: &Path, real_path: &Path) -> Result<String> {
    let is_link = fs::symlink_metadata(input).map_err(Error::at(input))?.is_symlink();
    let named = if is_link { input } else { real_path };
    let name = named.file_name().ok_or_else(|| Error::InvalidOption(format!("cannot archive {}", readable(input))))?;

    Ok(name.to_string_lossy().to_string())
}

/// Something that goes into the archive.
struct Found {
    path: PathBuf,
    archive_path: String,
    metadata: Metadata,
}

/// The links that led to where the walk is now, the last one first.
struct LinkTrail<'t> {
    /// The real path of the folder that holds the link.
    holder: &'t Path,
    before: Option<&'t LinkTrail<'t>>,
}

impl LinkTrail<'_> {
    fn is_inside(&self, folder: &Path) -> bool {
        self.holder.starts_with(folder) || self.before.is_some_and(|before| before.is_inside(folder))
    }
}

/// Lists folders side by side, yet gives everything in the order of the names.
struct Walker<'p> {
    excluded: GlobSet,
    progress: &'p Progress,
}

impl Walker<'_> {
    fn is_excluded(&self, archive_path: &str) -> bool {
        let file_name = archive_path.rsplit('/').next().unwrap_or(archive_path);

        self.excluded.is_match(archive_path) || self.excluded.is_match(file_name)
    }

    /// The entries for something the user chose.
    fn walk_input(&self, input: &Path) -> Result<Vec<SourceEntry>> {
        let path = fs::canonicalize(input).map_err(Error::at(input))?;
        let metadata = fs::metadata(&path).map_err(Error::at(input))?;

        let archive_path = input_name(input, &path)?;
        if self.is_excluded(&archive_path) {
            return Ok(Vec::new());
        }

        self.walk(Found { path, archive_path, metadata }, None)
    }

    /// The entry for `found`, and those for everything in it.
    fn walk(&self, found: Found, links: Option<&LinkTrail>) -> Result<Vec<SourceEntry>> {
        if self.progress.is_cancelled() {
            return Err(Error::Cancelled);
        }

        let Found { path, archive_path, metadata } = found;
        if !metadata.is_file() && !metadata.is_dir() {
            warn_left_out(self.progress, &path, "it is neither a file nor a folder");

            return Ok(Vec::new());
        }

        let is_unicode = path.file_name().is_none_or(|name| name.to_str().is_some());
        if !is_unicode {
            self.progress.warn(format!("{}: some letters of this name could not be stored", readable(&path)));
        }

        let entry = SourceEntry::new(path.clone(), archive_path, &metadata).map_err(Error::at(&path))?;
        if !entry.is_dir {
            return Ok(vec![entry]);
        }

        let children = self.children(&path);
        let walked: Vec<Vec<SourceEntry>> = children
            .par_iter()
            .with_max_len(1)
            .map(|child| self.walk_child(child, &entry.archive_path, links))
            .collect::<Result<_>>()?;

        Ok(iter::once(entry).chain(walked.into_iter().flatten()).collect())
    }

    fn children(&self, folder: &Path) -> Vec<DirEntry> {
        let listed = fs::read_dir(folder).and_then(Iterator::collect::<io::Result<Vec<DirEntry>>>);
        let mut children = self.unless_unreadable(folder, listed).unwrap_or_default();
        children.sort_by_cached_key(DirEntry::file_name);

        children
    }

    fn walk_child(&self, child: &DirEntry, folder: &str, links: Option<&LinkTrail>) -> Result<Vec<SourceEntry>> {
        let path = child.path();

        let archive_path = format!("{folder}/{}", child.file_name().to_string_lossy());
        if self.is_excluded(&archive_path) {
            return Ok(Vec::new());
        }

        let is_link = child.file_type().is_ok_and(|kind| kind.is_symlink());
        if is_link {
            return self.walk_link(path, archive_path, links);
        }

        match self.unless_unreadable(&path, child.metadata()) {
            Some(metadata) => self.walk(Found { path, archive_path, metadata }, links),
            None => Ok(Vec::new()),
        }
    }

    /// Follows a link, unless it leads back to a folder it is in: that walk would never end.
    fn walk_link(&self, link: PathBuf, archive_path: String, before: Option<&LinkTrail>) -> Result<Vec<SourceEntry>> {
        let Some(Target { path, holder, metadata }) = self.unless_unreadable(&link, Target::of(&link)) else {
            return Ok(Vec::new());
        };

        let links = LinkTrail { holder: &holder, before };
        if links.is_inside(&path) {
            warn_left_out(self.progress, &link, "this link leads back to a folder it is in");

            return Ok(Vec::new());
        }

        self.walk(Found { path: link, archive_path, metadata }, Some(&links))
    }

    /// What cannot be read stays out of the archive, and the user is told.
    fn unless_unreadable<T>(&self, path: &Path, read: io::Result<T>) -> Option<T> {
        read.inspect_err(|error| warn_left_out(self.progress, path, error)).ok()
    }
}

/// Where a link leads.
struct Target {
    path: PathBuf,
    /// The real path of the folder that holds the link.
    holder: PathBuf,
    metadata: Metadata,
}

impl Target {
    fn of(link: &Path) -> io::Result<Self> {
        let holder = fs::canonicalize(link.parent().unwrap_or(link))?;
        let path = fs::canonicalize(link)?;
        let metadata = fs::metadata(&path)?;

        Ok(Self { path, holder, metadata })
    }
}

pub fn total_size(entries: &[SourceEntry]) -> u64 {
    entries.iter().map(|entry| entry.size).sum()
}
