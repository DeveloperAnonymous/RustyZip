use rayon::ThreadPool;

use super::plan::Group;
use super::supply::FileSupply;
use crate::options::CompressOptions;
use crate::progress::Progress;
use crate::source::SourceEntry;

/// A group of folders to pack, and what that takes.
#[derive(Clone, Copy)]
pub(crate) struct Job<'a> {
    pub sources: &'a [SourceEntry],
    pub group: &'a Group,
    pub options: &'a CompressOptions,
    pub pool: &'a ThreadPool,
    pub progress: &'a Progress,
}

impl<'a> Job<'a> {
    pub fn supply(&self) -> FileSupply<'a> {
        FileSupply::new(self.sources, &self.group.folders, (self.pool, self.progress))
    }

    /// How much there is to pack in `folder`. This may be outdated, like the sizes of the sources.
    pub fn folder_size(&self, folder: &[usize]) -> u64 {
        folder.iter().map(|file| self.sources[*file].size).sum()
    }

    pub fn folder_sizes(&self) -> Vec<u64> {
        self.group.folders.iter().map(|folder| self.folder_size(folder)).collect()
    }

    /// The sizes of the files in each folder.
    pub fn file_sizes(&self) -> Vec<Vec<u64>> {
        let sizes = |folder: &Vec<usize>| folder.iter().map(|file| self.sources[*file].size).collect();

        self.group.folders.iter().map(sizes).collect()
    }
}
