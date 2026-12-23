//! Finds the kinds of text among files.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::path::Path;

use rayon::ThreadPool;
use rayon::prelude::*;

use crate::memory::physical_memory;
use crate::positional::read_at;
use crate::source::SourceEntry;

/// Smaller kinds are taken together, since each takes a little space and time.
const SMALLEST_KIND: u64 = 256 << 10;
/// What both methods make of the texts is in memory until one is chosen.
const SHARE_OF_MEMORY: u64 = 16;
const SAMPLE_SIZE: usize = 4 << 10;

/// Files by what they hold.
pub(crate) struct Kinds {
    /// Those that are no text, or too much of it.
    pub others: Vec<usize>,
    pub texts: Vec<Vec<usize>>,
}

/// Tells texts from other `files`. Those with the same extension are of one kind.
pub(crate) fn find_kinds(files: Vec<usize>, sources: &[SourceEntry], pool: &ThreadPool) -> Kinds {
    let is_text = |file: &&usize| looks_like_text(&sources[**file]);
    let texts: Vec<usize> = pool.install(|| files.par_iter().filter(is_text).copied().collect());
    let mut kinds: BTreeMap<String, Vec<usize>> = BTreeMap::new();

    for file in texts {
        kinds.entry(extension(&sources[file])).or_default().push(file);
    }

    let limit = physical_memory().map_or(u64::MAX, |memory| memory / SHARE_OF_MEMORY);
    let size = |files: &Vec<usize>| files.iter().map(|file| sources[*file].size).sum();
    let kinds = kinds.into_values().filter(|files| size(files) > 0).collect();
    let texts = join_small_kinds(smallest_kinds(kinds, limit, size), size);
    let in_texts: HashSet<usize> = texts.iter().flatten().copied().collect();
    let others = files.into_iter().filter(|file| !in_texts.contains(file)).collect();

    Kinds { others, texts }
}

fn extension(source: &SourceEntry) -> String {
    let extension = Path::new(&source.archive_path).extension().unwrap_or_default();

    extension.to_string_lossy().to_lowercase()
}

/// PPMd takes very long for anything else, so every file is looked into, at the start and in the
/// middle.
fn looks_like_text(source: &SourceEntry) -> bool {
    let has_text = |file: &File| has_text_at(file, 0) && has_text_at(file, source.size / 2);

    // Whoever packs the file tells the user when it cannot be read.
    source.size == 0 || File::open(&source.disk_path).is_ok_and(|file| has_text(&file))
}

fn has_text_at(file: &File, position: u64) -> bool {
    let is_text = |byte: &u8| matches!(byte, b'\t' | b'\n' | b'\r' | b'\x0C' | b' '..);
    let mut sample = [0; SAMPLE_SIZE];

    read_at(file, &mut sample, position).is_ok_and(|size| sample[..size].iter().all(is_text))
}

/// As many of the smallest kinds as `limit` has room for.
fn smallest_kinds(kinds: Vec<Vec<usize>>, limit: u64, size: impl Fn(&Vec<usize>) -> u64) -> Vec<Vec<usize>> {
    let mut kinds = kinds;
    kinds.sort_by_cached_key(&size);
    let mut room = limit;

    kinds
        .into_iter()
        .map_while(|kind| {
            room = room.checked_sub(size(&kind))?;
            Some(kind)
        })
        .collect()
}

fn join_small_kinds(kinds: Vec<Vec<usize>>, size: impl Fn(&Vec<usize>) -> u64) -> Vec<Vec<usize>> {
    let (mut kinds, small): (Vec<_>, Vec<_>) = kinds.into_iter().partition(|kind| size(kind) >= SMALLEST_KIND);
    let mut joined = small.concat();
    joined.sort_unstable();

    if !joined.is_empty() {
        kinds.push(joined);
    }

    kinds
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::progress::Progress;
    use crate::source::collect_sources;
    use crate::thread_pool::build_pool;

    #[test]
    fn files_are_told_apart_by_extension_and_content() {
        let work = TempDir::new().unwrap();
        let text = "a line of text\r\n\tand another\n".repeat(20_000);
        let program = [text.as_bytes(), &[0, 1, 2, 3], text.as_bytes()].concat();

        for (name, data) in [
            ("a.txt", text.as_bytes()),
            ("b.TXT", "short".as_bytes()),
            ("c.txt", &[]),
            ("d.rs", text.as_bytes()),
            ("e.txt", &program),
            ("f.md", "small kinds".as_bytes()),
            ("g", "go together".as_bytes()),
            ("h.void", &[]),
        ] {
            fs::write(work.path().join(name), data).unwrap();
        }

        let sources = collect_sources(&[work.path().to_path_buf()], &[], &Progress::default()).unwrap();
        let files = (0..sources.len()).filter(|file| !sources[*file].is_dir).collect();
        let Kinds { others, texts } = find_kinds(files, &sources, &build_pool(2).unwrap());
        let names = |files: &[usize]| -> Vec<&str> {
            files.iter().map(|file| sources[*file].archive_path.rsplit('/').next().unwrap()).collect()
        };

        assert_eq!(names(&others), ["e.txt", "h.void"]);
        let texts: Vec<_> = texts.iter().map(|files| names(files)).collect();
        assert_eq!(texts.len(), 3, "{texts:?}");
        assert!(texts.contains(&vec!["a.txt", "b.TXT", "c.txt"]) && texts.contains(&vec!["d.rs"]));
        assert_eq!(texts[2], ["f.md", "g"]);
    }

    #[test]
    fn too_much_text_is_left_to_the_other_method() {
        let kinds = vec![vec![7], vec![1], vec![4], vec![2]];
        let size = |kind: &Vec<usize>| kind[0] as u64;

        assert_eq!(smallest_kinds(kinds.clone(), 7, size), [[1], [2], [4]]);
        assert_eq!(smallest_kinds(kinds.clone(), 6, size), [[1], [2]]);
        assert_eq!(smallest_kinds(kinds, 100, size).len(), 4);
    }
}
