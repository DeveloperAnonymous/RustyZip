use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use eframe::egui::Context;
use rustyzip_core::{
    CompressOptions, EntryInfo, Error, ExtractOptions, OverwriteMode, OverwriteQuestion, Progress, Result,
    available_threads, first_output_path, volume_paths,
};

use crate::prompt::Prompt;
use crate::text::file_name;

#[derive(Clone)]
pub enum JobRequest {
    Compress { inputs: Vec<PathBuf>, output: PathBuf, options: CompressOptions },
    Extract { archive: PathBuf, options: ExtractOptions },
    Test { archive: PathBuf, password: Option<String> },
    List { archive: PathBuf, password: Option<String> },
}

pub struct Listing {
    pub archive: PathBuf,
    pub entries: Vec<EntryInfo>,
}

pub enum JobOutput {
    Done,
    Listing(Listing),
}

impl JobRequest {
    pub fn title(&self) -> String {
        let (verb, path) = match self {
            JobRequest::Compress { output, .. } => ("Compressing", output),
            JobRequest::Extract { archive, .. } => ("Extracting", archive),
            JobRequest::Test { archive, .. } => ("Testing", archive),
            JobRequest::List { archive, .. } => ("Opening", archive),
        };

        format!("{verb} {}", file_name(path))
    }

    pub fn finished_title(&self) -> String {
        let (verb, path) = match self {
            JobRequest::Compress { output, .. } => ("Compressed", output),
            JobRequest::Extract { archive, .. } => ("Extracted", archive),
            JobRequest::Test { archive, .. } => ("Tested", archive),
            JobRequest::List { archive, .. } => ("Opened", archive),
        };

        format!("{verb} {}", file_name(path))
    }

    pub fn with_password(mut self, new_password: String) -> Self {
        let new_password = Some(new_password);
        match &mut self {
            JobRequest::Compress { options, .. } => options.password = new_password,
            JobRequest::Extract { options, .. } => options.password = new_password,
            JobRequest::Test { password, .. } | JobRequest::List { password, .. } => *password = new_password,
        }

        self
    }

    pub fn password(&self) -> Option<&str> {
        match self {
            JobRequest::Compress { options, .. } => options.password.as_deref(),
            JobRequest::Extract { options, .. } => options.password.as_deref(),
            JobRequest::Test { password, .. } | JobRequest::List { password, .. } => password.as_deref(),
        }
    }

    pub fn archive(&self) -> &Path {
        match self {
            JobRequest::Compress { output, .. } => output,
            JobRequest::Extract { archive, .. }
            | JobRequest::Test { archive, .. }
            | JobRequest::List { archive, .. } => archive,
        }
    }

    pub fn written_files(&self) -> Vec<PathBuf> {
        match self {
            JobRequest::Compress { output, options, .. } => {
                volume_paths(&first_output_path(output, options.volume_size))
            }
            _ => Vec::new(),
        }
    }

    pub fn reveal_target(&self) -> Option<PathBuf> {
        match self {
            JobRequest::Compress { output, options, .. } => Some(first_output_path(output, options.volume_size)),
            JobRequest::Extract { options, .. } => Some(options.output_dir.clone()),
            JobRequest::Test { .. } | JobRequest::List { .. } => None,
        }
    }

    pub fn changes_folders(&self) -> bool {
        matches!(self, JobRequest::Compress { .. } | JobRequest::Extract { .. })
    }

    pub fn threads(&self) -> usize {
        match self {
            JobRequest::Compress { options, .. } => options.threads,
            JobRequest::Extract { options, .. } => options.threads,
            JobRequest::Test { .. } | JobRequest::List { .. } => available_threads(),
        }
    }

    fn run(self, state: &Arc<JobState>) -> Result<JobOutput> {
        let progress = &state.progress;

        match self {
            JobRequest::Compress { inputs, output, options } => {
                rustyzip_core::compress(&inputs, &output, &options, progress).map(|()| JobOutput::Done)
            }
            JobRequest::Extract { archive, options } => {
                let options = ExtractOptions { question: Some(state.question()), ..options };

                rustyzip_core::extract(&archive, &options, progress).map(|()| JobOutput::Done)
            }
            JobRequest::Test { archive, password } => {
                rustyzip_core::test(&archive, password.as_deref(), available_threads(), progress)
                    .map(|()| JobOutput::Done)
            }
            JobRequest::List { archive, password } => list(archive, password.as_deref(), progress),
        }
    }
}

fn list(archive: PathBuf, password: Option<&str>, progress: &Progress) -> Result<JobOutput> {
    let entries = rustyzip_core::list(&archive, password, progress)?;

    Ok(JobOutput::Listing(Listing { archive, entries }))
}

/// What a job shares with the window that shows it.
struct JobState {
    started: Instant,
    progress: Progress,
    prompt: Prompt,
}

impl JobState {
    fn new() -> Self {
        Self { started: Instant::now(), progress: Progress::default(), prompt: Prompt::default() }
    }

    fn question(self: &Arc<Self>) -> OverwriteQuestion {
        let state = Arc::clone(self);

        Arc::new(move |existing| state.prompt.ask(existing))
    }

    /// Also ends the wait for an answer, since nobody will give one any more.
    fn cancel(&self) {
        self.progress.cancel();
        self.prompt.answer(None);
    }

    /// How long the job has worked. The time that it waited for an answer does not count.
    fn elapsed(&self) -> Duration {
        let waited = self.prompt.waited();

        self.started.elapsed() - waited
    }
}

/// The thread of a job. Dropping it cancels the job and waits until the job has removed its
/// unfinished files.
struct Worker {
    state: Arc<JobState>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.state.cancel();

        if let Some(thread) = self.thread.take() {
            // The error only says that the job panicked, which `Job::poll` reports.
            let _ = thread.join();
        }
    }
}

pub struct Report {
    pub result: Result<JobOutput>,
    pub elapsed: Duration,
}

pub struct Job {
    pub request: JobRequest,
    worker: Worker,
    report: Receiver<Report>,
}

impl Job {
    pub fn start(request: JobRequest, ctx: &Context) -> Self {
        let state = Arc::new(JobState::new());
        let (sender, report) = mpsc::channel();
        let worker_request = request.clone();
        let worker_state = Arc::clone(&state);
        let ctx = ctx.clone();
        let thread = thread::spawn(move || {
            let result = worker_request.run(&worker_state);
            // A job that is dropped while it runs has nobody left to hear the result.
            let _ = sender.send(Report { result, elapsed: worker_state.elapsed() });
            ctx.request_repaint();
        });

        Self { request, worker: Worker { state, thread: Some(thread) }, report }
    }

    pub fn poll(&self) -> Option<Report> {
        match self.report.try_recv() {
            Ok(report) => Some(report),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                let error = io::Error::other("the job stopped without reporting a result");

                Some(Report { result: Err(Error::Io(error)), elapsed: self.elapsed() })
            }
        }
    }

    pub fn progress(&self) -> &Progress {
        &self.worker.state.progress
    }

    /// The file that the job would write over, as long as it waits to hear what to do.
    pub fn existing_file(&self) -> Option<PathBuf> {
        self.worker.state.prompt.existing_file()
    }

    pub fn answer(&self, mode: OverwriteMode) {
        self.worker.state.prompt.answer(Some(mode));
    }

    pub fn cancel(&self) {
        self.worker.state.cancel();
    }

    /// How long a job has worked that has not reported yet.
    pub fn elapsed(&self) -> Duration {
        self.worker.state.elapsed()
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};

    use rustyzip_core::ArchiveFormat;
    use tempfile::TempDir;

    use super::*;
    use crate::testing::{POLL_INTERVAL, wait_for, wait_until, write_note, write_zip};

    /// One bzip2 thread needs far longer for this than the test takes to notice the draft.
    const INPUT_SIZE: usize = 16 << 20;

    fn noise(size: usize) -> Vec<u8> {
        let mut state: u32 = 0x9E37_79B9;

        std::iter::repeat_with(|| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()
        })
        .take(size / size_of::<u32>())
        .flatten()
        .collect()
    }

    fn is_empty(folder: &Path) -> bool {
        fs::read_dir(folder).unwrap().next().is_none()
    }

    #[test]
    fn a_dropped_job_leaves_no_draft_behind() {
        let folder = TempDir::new().unwrap();
        let input = folder.path().join("noise.bin");
        let output_folder = folder.path().join("output");
        fs::write(&input, noise(INPUT_SIZE)).unwrap();
        fs::create_dir(&output_folder).unwrap();
        let options = CompressOptions { threads: 1, ..CompressOptions::new(ArchiveFormat::Bzip2) };
        let output = output_folder.join("noise.bz2");

        let job = Job::start(JobRequest::Compress { inputs: vec![input], output, options }, &Context::default());

        while is_empty(&output_folder) {
            assert!(job.poll().is_none(), "the job ended before it wrote anything");
            thread::sleep(POLL_INTERVAL);
        }

        drop(job);

        assert!(is_empty(&output_folder));
    }

    #[test]
    fn the_reported_time_ends_with_the_job() {
        let folder = TempDir::new().unwrap();
        let request = JobRequest::Test { archive: write_zip(folder.path(), "notes.zip"), password: None };
        let ctx = Context::default();
        let (sender, ended) = mpsc::channel();
        ctx.set_request_repaint_callback(move |_| sender.send(Instant::now()).unwrap());

        let started = Instant::now();
        let job = Job::start(request, &ctx);
        let ended = ended.recv().unwrap();
        thread::sleep(POLL_INTERVAL);

        assert!(job.poll().unwrap().elapsed <= ended - started);
    }

    #[test]
    fn a_damaged_tar_gives_back_what_comes_before_the_damage() {
        let folder = TempDir::new().unwrap();
        let archive = folder.path().join("cut.tar.gz");
        let inputs = [write_note(folder.path()), folder.path().join("noise.bin")];
        fs::write(&inputs[1], noise(INPUT_SIZE)).unwrap();
        let options = CompressOptions::new(ArchiveFormat::TarGzip);
        rustyzip_core::compress(&inputs, &archive, &options, &Progress::default()).unwrap();
        OpenOptions::new().write(true).open(&archive).unwrap().set_len(INPUT_SIZE as u64 / 2).unwrap();
        inputs.iter().for_each(|input| fs::remove_file(input).unwrap());

        let options = ExtractOptions::new(folder.path());
        let job = Job::start(JobRequest::Extract { archive, options }, &Context::default());

        assert!(wait_for(|| job.poll()).result.is_err());
        assert!(inputs[0].exists());
    }

    /// Unpacks a zip next to the note that is in it, up to the question about that note.
    fn start_asking_job(folder: &TempDir) -> Job {
        let archive = write_zip(folder.path(), "notes.zip");
        let options = ExtractOptions::new(folder.path());
        let job = Job::start(JobRequest::Extract { archive, options }, &Context::default());
        let existing = wait_for(|| job.existing_file());
        assert_eq!(existing, folder.path().join("note.txt"));

        job
    }

    #[test]
    fn a_job_goes_on_with_the_answer() {
        let folder = TempDir::new().unwrap();
        let job = start_asking_job(&folder);
        assert!(job.poll().is_none());
        job.answer(OverwriteMode::RenameNew);

        assert!(wait_for(|| job.poll()).result.is_ok());
        assert_eq!(job.existing_file(), None);
        assert!(folder.path().join("note (1).txt").exists());
    }

    #[test]
    fn a_job_that_waits_for_an_answer_can_be_cancelled() {
        let folder = TempDir::new().unwrap();
        let job = start_asking_job(&folder);
        job.cancel();

        assert!(matches!(wait_for(|| job.poll()).result, Err(Error::Cancelled)));
        assert_eq!(job.existing_file(), None);
    }

    #[test]
    fn a_job_that_waits_for_an_answer_can_be_dropped() {
        let folder = TempDir::new().unwrap();
        let job = start_asking_job(&folder);
        let dropping = thread::spawn(|| drop(job));

        wait_until(|| dropping.is_finished());
    }

    #[test]
    fn the_time_spent_waiting_does_not_count() {
        const WAIT: Duration = Duration::from_millis(100);

        let folder = TempDir::new().unwrap();
        let started = Instant::now();
        let job = start_asking_job(&folder);
        thread::sleep(WAIT);
        assert!(job.elapsed() <= started.elapsed() - WAIT);
        job.answer(OverwriteMode::Skip);

        assert!(wait_for(|| job.poll()).elapsed <= started.elapsed() - WAIT);
    }
}
