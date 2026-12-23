use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// The archive paths that somebody asked for. Without any, everything is wanted.
pub(super) struct Selection<'a> {
    /// Whether the archive has each path, without a slash at its end.
    is_found: HashMap<&'a str, AtomicBool>,
}

impl<'a> Selection<'a> {
    pub fn of(paths: &'a [String]) -> Self {
        Self { is_found: paths.iter().map(|path| (without_end_slash(path), AtomicBool::new(false))).collect() }
    }

    /// Whether `path` or a folder around it is selected. Whatever selects it counts as found.
    pub fn takes(&self, path: &str) -> bool {
        let found: Vec<&AtomicBool> = with_folders_around(path).filter_map(|path| self.is_found.get(path)).collect();

        for is_found in &found {
            is_found.store(true, Ordering::Relaxed);
        }

        self.is_found.is_empty() || !found.is_empty()
    }

    /// Whether `path`, which is a selected one, or anything below it was in the archive.
    pub fn is_found(&self, path: &str) -> bool {
        self.is_found[without_end_slash(path)].load(Ordering::Relaxed)
    }
}

fn without_end_slash(path: &str) -> &str {
    path.trim_end_matches('/')
}

fn with_folders_around(path: &str) -> impl Iterator<Item = &str> {
    let path = without_end_slash(path);

    path.match_indices('/').map(|(end, _)| &path[..end]).chain([path])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selected_folder_brings_everything_below_it() {
        let paths = ["folder/".to_string(), "file".to_string()];
        let selection = Selection::of(&paths);

        assert!(["folder", "folder/", "folder/a/b", "file"].iter().all(|path| selection.takes(path)));
        assert!(!["folder2", "files", "a/file"].iter().any(|path| selection.takes(path)));
    }

    #[test]
    fn everything_is_taken_without_a_selection() {
        assert!(Selection::of(&[]).takes("file"));
    }

    #[test]
    fn every_path_that_takes_something_is_found() {
        let paths = ["folder", "folder/inner/", "folder/inner/file", "nothere"].map(str::to_string);
        let selection = Selection::of(&paths);
        assert!(paths.iter().all(|path| !selection.is_found(path)));

        selection.takes("folder/inner/file");
        assert!(paths[..3].iter().all(|path| selection.is_found(path)));
        assert!(!selection.is_found("nothere"));
    }
}
