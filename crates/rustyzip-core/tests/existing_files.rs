//! What unpacking does when files are already there.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rustyzip_core::{
    ArchiveFormat, CompressOptions, Error, ExtractOptions, OverwriteMode, OverwriteQuestion, Progress, Result,
};
use tempfile::TempDir;

const FORMATS: [ArchiveFormat; 3] = [ArchiveFormat::SevenZip, ArchiveFormat::Zip, ArchiveFormat::TarGzip];
/// Enough for every thread to run into one that is already there.
const FILES: usize = 200;
const THREADS: usize = 8;
const OLD: &str = "was here before";
const NEW: &str = "from the archive";

fn write_files(folder: &Path, content: &str) {
    fs::create_dir_all(folder).unwrap();

    for number in 0..FILES {
        fs::write(folder.join(number.to_string()), content).unwrap();
    }
}

fn all_files_hold(folder: &Path, content: &str) -> bool {
    (0..FILES).all(|number| fs::read_to_string(folder.join(number.to_string())).unwrap() == content)
}

/// An archive of many files, and the folder that they are unpacked into.
struct Sample {
    work: TempDir,
    format: ArchiveFormat,
}

impl Sample {
    fn new(format: ArchiveFormat) -> Self {
        let sample = Self { work: TempDir::new().unwrap(), format };
        let folder = sample.work.path().join("files");
        write_files(&folder, NEW);
        let options = CompressOptions::new(format);
        rustyzip_core::compress(&[folder], &sample.archive(), &options, &Progress::default()).unwrap();

        sample
    }

    fn archive(&self) -> PathBuf {
        self.work.path().join(format!("archive.{}", self.format.extension()))
    }

    fn output(&self) -> PathBuf {
        self.work.path().join("out")
    }

    fn unpacked(&self) -> PathBuf {
        self.output().join("files")
    }

    fn unpack(&self, overwrite: OverwriteMode, question: OverwriteQuestion) -> Result<()> {
        let question = Some(question);
        let options = ExtractOptions { overwrite, question, threads: THREADS, ..ExtractOptions::new(self.output()) };

        rustyzip_core::extract(&self.archive(), &options, &Progress::default())
    }
}

/// A user who needs a moment to answer, and the files that this user was asked about.
fn slow_user(answer: Option<OverwriteMode>) -> (OverwriteQuestion, Arc<Mutex<Vec<PathBuf>>>) {
    const TIME_TO_THINK: Duration = Duration::from_millis(50);

    let asked = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&asked);
    let question = move |existing: &Path| {
        heard.lock().unwrap().push(existing.to_path_buf());
        thread::sleep(TIME_TO_THINK);

        answer
    };

    (Arc::new(question), asked)
}

#[test]
fn one_answer_counts_for_all_files() {
    for (mode, content, count) in [
        (OverwriteMode::Overwrite, NEW, FILES),
        (OverwriteMode::Skip, OLD, FILES),
        (OverwriteMode::RenameNew, OLD, 2 * FILES),
    ] {
        for sample in FORMATS.map(Sample::new) {
            write_files(&sample.unpacked(), OLD);
            let (question, asked) = slow_user(Some(mode));
            sample.unpack(OverwriteMode::Fail, question).unwrap();

            let label = format!("{}, {mode:?}", sample.format);
            let asked = asked.lock().unwrap();
            assert!(matches!(&asked[..], [file] if file.starts_with(sample.unpacked())), "{label}: {asked:?}");
            assert!(all_files_hold(&sample.unpacked(), content), "{label}");
            assert_eq!(fs::read_dir(sample.unpacked()).unwrap().count(), count, "{label}");
        }
    }
}

#[test]
fn a_question_without_an_answer_stops_the_job() {
    for sample in FORMATS.map(Sample::new) {
        write_files(&sample.unpacked(), OLD);
        let (question, asked) = slow_user(None);
        let result = sample.unpack(OverwriteMode::Fail, question);

        assert!(matches!(result, Err(Error::Cancelled)), "{}: {result:?}", sample.format);
        assert_eq!(asked.lock().unwrap().len(), 1, "{}", sample.format);
        assert!(all_files_hold(&sample.unpacked(), OLD), "{}", sample.format);
        assert_eq!(fs::read_dir(sample.unpacked()).unwrap().count(), FILES, "{}", sample.format);
    }
}

#[test]
fn nobody_is_asked_without_need() {
    let nobody: OverwriteQuestion = Arc::new(|existing| panic!("asked about {}", existing.display()));

    for sample in FORMATS.map(Sample::new) {
        sample.unpack(OverwriteMode::Fail, Arc::clone(&nobody)).unwrap();
        assert!(all_files_hold(&sample.unpacked(), NEW), "{}", sample.format);

        sample.unpack(OverwriteMode::Skip, Arc::clone(&nobody)).unwrap();
    }
}
