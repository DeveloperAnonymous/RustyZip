use std::fs;
use std::io::{self, BufRead, BufReader, PipeWriter, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

/// Enough entries with long names for a listing that no pipe holds at once.
const MANY_ENTRIES: usize = 3_000;
const LONG_NAME: &str = "a-name-that-is-long-enough-to-fill-the-pipe-after-a-few-hundred-lines-of-the-listing";

fn rz(arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rz"));
    command.args(arguments);

    command
}

fn run(arguments: &[&str]) -> Output {
    rz(arguments).output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn path_text(path: &Path) -> &str {
    path.to_str().unwrap()
}

struct TarBuilder(tar::Builder<Vec<u8>>);

impl TarBuilder {
    fn new() -> Self {
        Self(tar::Builder::new(Vec::new()))
    }

    /// Writes the name into the header as it is, since the tar crate refuses unsafe ones.
    fn add(&mut self, name: &str, entry_type: tar::EntryType) {
        let mut header = tar::Header::new_ustar();
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(entry_type);
        header.set_mode(0o644);
        header.set_size(0);
        header.set_cksum();
        self.0.append(&header, std::io::empty()).unwrap();
    }

    fn save(self, folder: &TempDir) -> PathBuf {
        let archive = folder.path().join("sample.tar");
        fs::write(&archive, self.0.into_inner().unwrap()).unwrap();

        archive
    }
}

fn tar_with_a_device(folder: &TempDir) -> PathBuf {
    let mut builder = TarBuilder::new();
    builder.add("device", tar::EntryType::Char);
    builder.add("notes.txt", tar::EntryType::Regular);

    builder.save(folder)
}

#[test]
fn a_clean_job_exits_with_zero() {
    let folder = TempDir::new().unwrap();
    let input = folder.path().join("notes.txt");
    let archive = folder.path().join("notes.7z");
    fs::write(&input, "some notes").unwrap();

    let added = run(&["a", path_text(&archive), path_text(&input)]);
    assert_eq!(added.status.code(), Some(0), "{}", text(&added.stderr));
    assert!(added.stderr.is_empty(), "{}", text(&added.stderr));

    let tested = run(&["t", path_text(&archive)]);
    assert_eq!(tested.status.code(), Some(0), "{}", text(&tested.stderr));
    assert!(text(&tested.stdout).ends_with("Everything is Ok\n"));
}

#[test]
fn a_job_with_warnings_exits_with_one() {
    let folder = TempDir::new().unwrap();
    let archive = tar_with_a_device(&folder);
    let output = folder.path().join("output");

    let extracted = run(&["x", path_text(&archive), "-o", path_text(&output)]);

    assert_eq!(extracted.status.code(), Some(1));
    assert!(text(&extracted.stderr).starts_with("warning: "), "{}", text(&extracted.stderr));
    assert!(output.join("notes.txt").is_file());
}

#[test]
fn a_test_with_warnings_does_not_say_ok() {
    let folder = TempDir::new().unwrap();

    let tested = run(&["t", path_text(&tar_with_a_device(&folder))]);

    assert_eq!(tested.status.code(), Some(1));
    assert!(!text(&tested.stdout).contains("Everything is Ok"));
}

#[test]
fn the_error_comes_after_the_warnings() {
    let folder = TempDir::new().unwrap();
    let mut builder = TarBuilder::new();
    builder.add("../outside.txt", tar::EntryType::Regular);
    let archive = builder.save(&folder);

    let extracted = run(&["x", path_text(&archive), "-o", path_text(&folder.path().join("output"))]);

    let messages = text(&extracted.stderr);
    let lines: Vec<&str> = messages.lines().collect();
    assert_eq!(extracted.status.code(), Some(1));
    assert!(lines.len() == 2 && lines[0].starts_with("warning: ") && lines[1].starts_with("error: "), "{messages}");
}

#[test]
fn a_missing_archive_is_named() {
    let folder = TempDir::new().unwrap();
    let archive = folder.path().join("missing.7z");

    let messages = text(&run(&["t", path_text(&archive)]).stderr);

    assert!(messages.starts_with(&format!("error: {}: ", archive.display())), "{messages}");
}

#[test]
fn a_wrong_command_line_exits_with_two() {
    assert_eq!(run(&["a"]).status.code(), Some(2));
}

#[test]
fn every_format_lists_a_folder_with_one_slash() {
    let folder = TempDir::new().unwrap();
    let input = folder.path().join("notes");
    fs::create_dir(&input).unwrap();

    for name in ["notes.7z", "notes.zip", "notes.tar"] {
        let archive = folder.path().join(name);
        run(&["a", path_text(&archive), path_text(&input)]);

        let listing = text(&run(&["l", path_text(&archive)]).stdout);
        assert!(listing.contains(" notes/\n"), "{name}: {listing}");
    }
}

#[test]
fn a_closed_pipe_ends_the_listing_quietly() {
    let folder = TempDir::new().unwrap();
    let mut builder = TarBuilder::new();

    for index in 0..MANY_ENTRIES {
        builder.add(&format!("{LONG_NAME}-{index}"), tar::EntryType::Regular);
    }

    let archive = builder.save(&folder);
    let mut listing = rz(&["l", path_text(&archive)]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();

    let mut first_line = String::new();
    BufReader::new(listing.stdout.take().unwrap()).read_line(&mut first_line).unwrap();
    let mut messages = String::new();
    listing.stderr.take().unwrap().read_to_string(&mut messages).unwrap();

    assert!(first_line.starts_with("Modified"));
    assert_eq!(messages, "");
    assert_eq!(listing.wait().unwrap().code(), Some(0));
}

#[test]
fn closed_error_messages_do_not_change_the_exit_code() {
    let folder = TempDir::new().unwrap();
    let mut test = rz(&["t", path_text(&tar_with_a_device(&folder))]);
    test.stdout(Stdio::null()).stderr(closed_pipe());
    let mut failing_test = rz(&["t", path_text(&folder.path().join("missing.7z"))]);
    failing_test.stdout(Stdio::null()).stderr(closed_pipe());

    assert_eq!(test.status().unwrap().code(), Some(1));
    assert_eq!(failing_test.status().unwrap().code(), Some(1));
}

/// A pipe that nobody reads from any more.
fn closed_pipe() -> PipeWriter {
    let (_, writer) = io::pipe().unwrap();

    writer
}
