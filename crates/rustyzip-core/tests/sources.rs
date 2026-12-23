//! Which files get into an archive, and in which order.

mod common;

use std::fs;
use std::path::Path;

use rustyzip_core::{ArchiveFormat, CompressOptions, Error, Progress, SourceSummary};
use tempfile::TempDir;

use common::*;

/// The paths in a tar of `folder`, in the order in which they are stored, and the warnings.
fn stored_paths(folder: &Path, exclude: &[&str]) -> (Vec<String>, Vec<String>) {
    let work = TempDir::new().unwrap();
    let archive = work.path().join("out.tar");
    let exclude = exclude.iter().map(ToString::to_string).collect();
    let options = CompressOptions { exclude, ..CompressOptions::new(ArchiveFormat::Tar) };
    let progress = Progress::default();
    rustyzip_core::compress(&[folder.to_path_buf()], &archive, &options, &progress).unwrap();
    let listing = rustyzip_core::list(&archive, None, &Progress::default()).unwrap();
    let paths = listing.into_iter().map(|entry| entry.path.trim_end_matches('/').to_string()).collect();

    (paths, progress.warnings())
}

#[cfg(windows)]
fn link_folder(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[cfg(unix)]
fn link_folder(link: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn paths_are_stored_in_the_order_of_their_names() {
    let work = TempDir::new().unwrap();
    let root = work.path().join("root");

    for folder in ["b/2", "b/10", "a", "c"] {
        fs::create_dir_all(root.join(folder)).unwrap();

        for file in ["z.txt", "a.txt"] {
            fs::write(root.join(folder).join(file), SAMPLE_TEXT).unwrap();
        }
    }

    let (paths, warnings) = stored_paths(&root, &[]);
    let expected = [
        "root",
        "root/a",
        "root/a/a.txt",
        "root/a/z.txt",
        "root/b",
        "root/b/10",
        "root/b/10/a.txt",
        "root/b/10/z.txt",
        "root/b/2",
        "root/b/2/a.txt",
        "root/b/2/z.txt",
        "root/c",
        "root/c/a.txt",
        "root/c/z.txt",
    ];
    assert_eq!(paths, expected);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn excluded_paths_stay_out() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());

    let (paths, _) = stored_paths(&tree, &["*.bin", "tree/empty*"]);
    assert_eq!(paths, ["tree", "tree/docs", "tree/docs/deep", "tree/docs/text.txt"]);
}

#[cfg(windows)]
#[test]
fn patterns_match_names_in_any_case() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());

    let (paths, _) = stored_paths(&tree, &["*.BIN", "Tree/Empty*"]);
    assert_eq!(paths, ["tree", "tree/docs", "tree/docs/deep", "tree/docs/text.txt"]);
}

#[test]
fn a_link_is_stored_under_its_own_name() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let link = work.path().join("latest");
    link_folder(&link, &tree);

    let (paths, warnings) = stored_paths(&link, &["docs", "*.txt"]);

    assert_eq!(paths, ["latest", "latest/empty_folder"]);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// Such names are rare, but Windows and Linux allow them.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_name_that_is_not_unicode_gives_a_warning() {
    #[cfg(windows)]
    let name: std::ffi::OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0x61, 0xD800, 0x62]);
    #[cfg(unix)]
    let name: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![b'a', 0xFF, b'b']);
    let work = TempDir::new().unwrap();
    let root = work.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join(name), SAMPLE_TEXT).unwrap();

    let (paths, warnings) = stored_paths(&root, &[]);

    assert_eq!(paths, ["root", "root/a\u{FFFD}b"]);
    assert!(matches!(&warnings[..], [warning] if warning.contains("a\u{FFFD}b")), "{warnings:?}");
}

#[test]
fn links_are_followed_unless_they_lead_back() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let outside = work.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("found.txt"), SAMPLE_TEXT).unwrap();
    link_folder(&tree.join("empty_folder").join("away"), &outside);
    link_folder(&outside.join("back"), &tree);

    let (paths, warnings) = stored_paths(&tree, &["docs", "*.txt"]);
    assert_eq!(paths, ["tree", "tree/empty_folder", "tree/empty_folder/away"]);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("leads back"), "{warnings:?}");

    let (paths, _) = stored_paths(&tree, &["docs"]);
    assert!(paths.contains(&"tree/empty_folder/away/found.txt".to_string()), "{paths:?}");
}

/// The long form is only there to open the files.
#[cfg(windows)]
#[test]
fn messages_have_no_paths_in_the_long_form() {
    use std::os::windows::fs::OpenOptionsExt;

    let work = TempDir::new().unwrap();
    let inputs = [sample_tree(work.path())];
    let options = CompressOptions::new(ArchiveFormat::Tar);
    let locked = inputs[0].join("docs/text.txt");
    let _lock = fs::OpenOptions::new().read(true).share_mode(0).open(locked).unwrap();

    let progress = Progress::default();
    rustyzip_core::compress(&inputs, &work.path().join("a.tar"), &options, &progress).unwrap();
    let an_input = inputs[0].join("empty.txt");
    let refused = rustyzip_core::compress(&inputs, &an_input, &options, &Progress::default());

    for (message, file) in [(&progress.warnings()[0], "text.txt"), (&refused.unwrap_err().to_string(), "empty.txt")] {
        assert!(message.contains(file) && !message.contains(r"\\?\"), "{message}");
    }
}

#[test]
fn a_summary_counts_what_would_be_stored() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let exclude = ["*.txt".to_string()];

    let summary = rustyzip_core::summarize_sources(&[tree], &exclude, &Progress::default()).unwrap();
    let bytes = RANDOM_LEN as u64;
    assert_eq!(summary, SourceSummary { files: 1, folders: 4, bytes, largest_file: bytes });
}

#[test]
fn a_cancelled_walk_ends() {
    let work = TempDir::new().unwrap();
    let progress = Progress::default();
    progress.cancel();

    let summary = rustyzip_core::summarize_sources(&[sample_tree(work.path())], &[], &progress);
    assert!(matches!(summary, Err(Error::Cancelled)), "{summary:?}");
}
