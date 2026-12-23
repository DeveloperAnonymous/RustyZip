//! What the test files share. Each of them uses only a part of it.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use rustyzip_core::{CompressOptions, ExtractOptions, Progress};
use tempfile::TempDir;

pub const SAMPLE_TEXT: &str = "the quick brown fox jumps over the lazy dog\n";
pub const TEXT_REPEATS: usize = 20_000;
pub const RANDOM_LEN: usize = 300_000;
pub const PASSWORD: &str = "correct horse";

pub fn pseudo_random_bytes(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

pub fn sample_tree(root: &Path) -> PathBuf {
    let tree = root.join("tree");
    fs::create_dir_all(tree.join("docs/deep")).unwrap();
    fs::create_dir_all(tree.join("empty_folder")).unwrap();
    fs::write(tree.join("docs/text.txt"), SAMPLE_TEXT.repeat(TEXT_REPEATS)).unwrap();
    fs::write(tree.join("docs/deep/random.bin"), pseudo_random_bytes(RANDOM_LEN)).unwrap();
    fs::write(tree.join("empty.txt"), b"").unwrap();

    tree
}

pub fn assert_same_tree(expected: &Path, actual: &Path) {
    for entry in fs::read_dir(expected).unwrap() {
        let entry = entry.unwrap();
        let twin = actual.join(entry.file_name());
        assert!(twin.exists(), "missing {}", twin.display());

        if entry.file_type().unwrap().is_dir() {
            assert_same_tree(&entry.path(), &twin);
            continue;
        }

        assert_eq!(fs::read(entry.path()).unwrap(), fs::read(&twin).unwrap(), "{}", twin.display());
    }
}

pub fn round_trip(options: CompressOptions) {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let archive = work.path().join(format!("out.{}", options.format.extension()));
    let progress = Progress::default();
    rustyzip_core::compress(std::slice::from_ref(&tree), &archive, &options, &progress).unwrap();

    let first_volume = match options.volume_size {
        Some(_) => PathBuf::from(format!("{}.001", archive.display())),
        None => archive,
    };
    let password = options.password.as_deref();
    rustyzip_core::test(&first_volume, password, 4, &Progress::default()).unwrap();
    let listing = rustyzip_core::list(&first_volume, password, &Progress::default()).unwrap();
    assert!(listing.iter().any(|entry| entry.path.ends_with("random.bin")));

    let output = work.path().join("extracted");
    let mut extract = ExtractOptions::new(&output);
    extract.password = options.password.clone();
    rustyzip_core::extract(&first_volume, &extract, &Progress::default()).unwrap();
    assert_same_tree(&tree, &output.join("tree"));
}

/// Packs all of `folder`, tests the archive, and compares what comes out of it.
pub fn assert_survives(folder: &Path, options: &CompressOptions) {
    let work = TempDir::new().unwrap();
    let archive = work.path().join(format!("out.{}", options.format.extension()));
    let inputs: Vec<PathBuf> = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()).collect();
    rustyzip_core::compress(&inputs, &archive, options, &Progress::default()).unwrap();
    rustyzip_core::test(&archive, options.password.as_deref(), options.threads, &Progress::default()).unwrap();

    let output = work.path().join("extracted");
    let extract = ExtractOptions { password: options.password.clone(), ..ExtractOptions::new(&output) };
    rustyzip_core::extract(&archive, &extract, &Progress::default()).unwrap();
    assert_same_tree(folder, &output);
}
