//! Decides which files are packed together.

use rayon::ThreadPool;
use rayon::prelude::*;

use super::detect::filter_for;
use super::filter::Filter;
use super::text::{self, Kinds};
use crate::format::Method;
use crate::options::CompressOptions;
use crate::source::SourceEntry;

/// Files are unpacked from the start of their folder, and folders side by side, so small ones
/// are quick to unpack. But each starts without any history to refer to, which costs size.
const LZMA2_FOLDER: u64 = 1 << 30;
const DICTIONARIES_PER_LZMA2_FOLDER: u64 = 4;
const DICTIONARIES_PER_LZMA_FOLDER: u64 = 2;
const ZSTD_FOLDER: u64 = 64 << 20;
pub(super) const PLAIN_FOLDER: u64 = 16 << 20;
/// Every file gets a folder of its own.
const NOT_SHARED: u64 = 0;

/// Folders that are packed the same way. Files are given by their places among all sources.
#[derive(Debug)]
pub(crate) struct Group {
    pub filter: Option<Filter>,
    pub folders: Vec<Vec<usize>>,
    /// Kinds of text that PPMd may pack better. They belong to the last folder, after its files.
    pub texts: Vec<Vec<usize>>,
}

impl Group {
    /// How much text there is.
    pub fn text_size(&self, sources: &[SourceEntry]) -> u64 {
        self.texts.iter().flatten().map(|file| sources[*file].size).sum()
    }
}

/// Puts all files of `sources` into folders. Files that need different filters are apart.
pub(crate) fn plan(sources: &[SourceEntry], options: &CompressOptions, pool: &ThreadPool) -> Vec<Group> {
    let filters = find_filters(sources, options, pool);
    let mut kinds: Vec<(Option<Filter>, Vec<usize>)> = Vec::new();

    for (number, filter) in filters.into_iter().enumerate().filter(|(number, _)| !sources[*number].is_dir) {
        match kinds.iter_mut().find(|(kind, _)| *kind == filter) {
            Some((_, files)) => files.push(number),
            None => kinds.push((filter, vec![number])),
        }
    }

    let limit = largest_shared_folder(options);
    let group = |(filter, files)| match filter {
        None if text::suits(options) => group_with_texts(text::find_kinds(files, sources, pool), sources, limit),
        _ => Group { filter, folders: cut_into_folders(files, sources, limit), texts: Vec::new() },
    };

    kinds.into_iter().map(group).collect()
}

fn group_with_texts(Kinds { others, texts }: Kinds, sources: &[SourceEntry], limit: u64) -> Group {
    let size = |files: &Vec<usize>| -> u64 { files.iter().map(|file| sources[*file].size).sum() };
    let mut folders = cut_into_folders(others, sources, limit);
    let text_size: u64 = texts.iter().map(size).sum();

    let has_room = folders.last().is_some_and(|folder| size(folder) + text_size <= limit);
    if !has_room && !texts.is_empty() {
        folders.push(Vec::new());
    }

    Group { filter: None, folders, texts }
}

fn find_filters(sources: &[SourceEntry], options: &CompressOptions, pool: &ThreadPool) -> Vec<Option<Filter>> {
    let uses_filters = matches!(options.codec(), Some(Method::Lzma2));
    if !uses_filters {
        return vec![None; sources.len()];
    }

    pool.install(|| sources.par_iter().map(filter_for).collect())
}

/// Puts files into folders of no more than `limit` bytes, as long as no single file is larger.
pub(super) fn cut_into_folders(files: Vec<usize>, sources: &[SourceEntry], limit: u64) -> Vec<Vec<usize>> {
    let mut folders: Vec<Vec<usize>> = Vec::new();
    let mut size = 0;

    for file in files {
        size += sources[file].size;
        match folders.last_mut() {
            Some(folder) if size <= limit => folder.push(file),
            _ => {
                folders.push(vec![file]);
                size = sources[file].size;
            }
        }
    }

    folders
}

fn largest_shared_folder(options: &CompressOptions) -> u64 {
    let Some(codec) = options.codec().filter(|_| options.solid) else {
        return NOT_SHARED;
    };

    let dictionary = options.effective_dictionary_size().map_or(0, u64::from);

    match codec {
        Method::Lzma2 | Method::Xz => LZMA2_FOLDER.max(DICTIONARIES_PER_LZMA2_FOLDER * dictionary),
        Method::Lzma => DICTIONARIES_PER_LZMA_FOLDER * dictionary,
        Method::Zstd => ZSTD_FOLDER,
        Method::Ppmd | Method::Bzip2 | Method::Deflate => PLAIN_FOLDER,
        Method::Copy => NOT_SHARED,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::format::ArchiveFormat;
    use crate::progress::Progress;
    use crate::source::collect_sources;
    use crate::thread_pool::build_pool;

    /// Files of the given sizes, in units of 1 MiB, that are only on paper.
    fn sources(sizes: &[u64]) -> Vec<SourceEntry> {
        let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        let folder = collect_sources(&[folder], &[], &Progress::default()).unwrap().swap_remove(0);
        let file = |size: &u64| SourceEntry { is_dir: false, size: size << 20, ..folder.clone() };

        sizes.iter().map(file).collect()
    }

    fn folders(sizes: &[u64], options: &CompressOptions) -> Vec<Vec<usize>> {
        let mut groups = plan(&sources(sizes), options, &build_pool(1).unwrap());
        assert_eq!(groups.len(), 1);

        groups.remove(0).folders
    }

    #[test]
    fn folders_are_cut_when_they_get_too_large() {
        let options = CompressOptions { method: Some(Method::Bzip2), ..CompressOptions::new(ArchiveFormat::SevenZip) };

        assert_eq!(folders(&[10, 6, 1, 40, 1, 2], &options), [vec![0, 1], vec![2], vec![3], vec![4, 5]]);
    }

    #[test]
    fn files_are_apart_if_the_archive_is_not_solid() {
        let options = CompressOptions { solid: false, ..CompressOptions::new(ArchiveFormat::SevenZip) };

        assert_eq!(folders(&[1, 0, 1], &options), [[0], [1], [2]]);
    }
}
