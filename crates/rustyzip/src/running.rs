use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::Context;
use rustyzip_core::{Error, OverwriteMode, Result, format_size};

use crate::job::{Job, JobOutput, JobRequest, Listing, Report};
use crate::text::{format_elapsed, format_speed, pluralize};
use crate::verdict::Verdict;

const SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
const SAMPLE_WINDOW: Duration = Duration::from_secs(20);
const SPEED_SAMPLES: usize = 4;
/// Before that, the time that a job takes to get going says nothing about the rest.
const SMALLEST_TELLING_SHARE: f64 = 0.01;

struct Sample {
    at: Instant,
    done: u64,
}

impl Sample {
    fn rate_since(&self, earlier: &Sample) -> f64 {
        (self.done - earlier.done) as f64 / (self.at - earlier.at).as_secs_f64()
    }
}

#[derive(Default)]
struct Throughput {
    samples: VecDeque<Sample>,
}

impl Throughput {
    fn record(&mut self, done: u64) {
        let now = Instant::now();
        if self.samples.back().is_some_and(|last| now - last.at < SAMPLE_INTERVAL) {
            return;
        }

        self.samples.push_back(Sample { at: now, done });
        self.samples.retain(|sample| now - sample.at <= SAMPLE_WINDOW);
    }

    fn rates(&self) -> Vec<f64> {
        let later = self.samples.iter().skip(1);

        self.samples.iter().zip(later).map(|(earlier, later)| later.rate_since(earlier)).collect()
    }

    fn recent_rate(&self) -> Option<f64> {
        let newest = self.samples.len().checked_sub(1).filter(|newest| *newest > 0)?;
        let earlier = &self.samples[newest.saturating_sub(SPEED_SAMPLES)];

        Some(self.samples[newest].rate_since(earlier))
    }
}

pub struct Retry {
    pub request: JobRequest,
    pub reason: Error,
}

pub struct Finished {
    pub outcome: Outcome,
    pub listing: Option<Listing>,
}

pub enum Polled {
    Running(RunningJob),
    NeedsPassword(Retry),
    Finished(Finished),
}

pub struct RunningJob {
    job: Job,
    throughput: Throughput,
}

impl RunningJob {
    pub fn start(request: JobRequest, ctx: &Context) -> Self {
        Self { job: Job::start(request, ctx), throughput: Throughput::default() }
    }

    pub fn poll(mut self) -> Polled {
        self.measure_speed();

        let Some(Report { result, elapsed }) = self.job.poll() else {
            return Polled::Running(self);
        };

        match result {
            Err(reason @ (Error::WrongPassword | Error::PasswordRequired)) => {
                Polled::NeedsPassword(Retry { request: self.job.request, reason })
            }
            Ok(JobOutput::Listing(listing)) => {
                Polled::Finished(Finished { outcome: self.conclude(Ok(()), elapsed), listing: Some(listing) })
            }
            Ok(JobOutput::Done) => {
                Polled::Finished(Finished { outcome: self.conclude(Ok(()), elapsed), listing: None })
            }
            Err(error) => Polled::Finished(Finished { outcome: self.conclude(Err(error), elapsed), listing: None }),
        }
    }

    /// Starts again after a question, because the job did not work while it waited.
    fn measure_speed(&mut self) {
        match self.job.existing_file() {
            Some(_) => self.throughput = Throughput::default(),
            None => self.throughput.record(self.job.progress().done()),
        }
    }

    fn conclude(self, result: Result<()>, elapsed: Duration) -> Outcome {
        let measured = result.and_then(|()| measure(&self.job.request.written_files()));
        let (written, error) = match measured {
            Ok(written) => (written, None),
            Err(error) => (None, Some(error)),
        };

        Outcome {
            warnings: self.job.progress().warnings(),
            processed: self.job.progress().total(),
            request: self.job.request,
            elapsed,
            written,
            error,
        }
    }

    pub fn title(&self) -> String {
        self.job.request.title()
    }

    pub fn fraction(&self) -> f32 {
        self.job.progress().fraction()
    }

    /// The file that the job would write over, as long as it waits to hear what to do.
    pub fn existing_file(&self) -> Option<PathBuf> {
        self.job.existing_file()
    }

    pub fn answer(&self, mode: OverwriteMode) {
        self.job.answer(mode);
    }

    pub fn cancel(&self) {
        self.job.cancel();
    }

    pub fn rates(&self) -> Vec<f64> {
        self.throughput.rates()
    }

    pub fn speed(&self) -> Option<String> {
        self.throughput.recent_rate().map(format_speed)
    }

    pub fn status(&self) -> String {
        let progress = self.job.progress();

        match progress.done() {
            0 => "Preparing".to_string(),
            done => format!("{} of {}", format_size(done), format_size(progress.total())),
        }
    }

    /// Size so far of the archive being made; `None` when the job makes none.
    pub fn archive_size(&self) -> Option<u64> {
        matches!(self.job.request, JobRequest::Compress { .. }).then(|| self.job.progress().written())
    }

    pub fn packed_fraction(&self) -> Option<f64> {
        self.job.progress().packed_fraction()
    }

    /// How long the job has worked.
    pub fn elapsed(&self) -> Duration {
        self.job.elapsed()
    }

    /// About how long the job still takes; `None` as long as there is too little to tell it by.
    pub fn remaining(&self) -> Option<Duration> {
        let share = f64::from(self.fraction());
        let seconds = self.elapsed().as_secs_f64();

        (share >= SMALLEST_TELLING_SHARE).then(|| Duration::from_secs_f64(seconds * (1.0 - share) / share))
    }
}

fn measure(files: &[PathBuf]) -> Result<Option<u64>> {
    if files.is_empty() {
        return Ok(None);
    }

    let sizes: io::Result<Vec<u64>> =
        files.iter().map(|file| fs::metadata(file).map(|metadata| metadata.len())).collect();

    Ok(Some(sizes?.iter().sum()))
}

pub struct Outcome {
    pub request: JobRequest,
    pub elapsed: Duration,
    pub error: Option<Error>,
    pub warnings: Vec<String>,
    pub processed: u64,
    pub written: Option<u64>,
}

impl Outcome {
    pub fn succeeded(&self) -> bool {
        self.error.is_none()
    }

    pub fn verdict(&self) -> Verdict {
        match (&self.error, self.warnings.is_empty()) {
            (Some(_), _) => Verdict::Failed,
            (None, false) => Verdict::HasWarnings,
            (None, true) => Verdict::Complete,
        }
    }

    pub fn headline(&self) -> String {
        let finished = self.request.finished_title();

        match &self.error {
            None => format!("{finished}{}", self.describe_warnings()),
            Some(Error::Cancelled) => {
                format!("{} was cancelled after {}", self.request.title(), format_elapsed(self.elapsed))
            }
            Some(error @ Error::Incomplete(_)) => format!("{finished}, but {error}"),
            Some(error) => format!("{} failed: {error}", self.request.title()),
        }
    }

    fn describe_warnings(&self) -> String {
        match self.warnings.len() {
            0 => String::new(),
            count => format!(" with {}", pluralize(count, "warning")),
        }
    }

    /// How long the job took, and what it made of the sizes.
    pub fn facts(&self) -> String {
        let elapsed = format_elapsed(self.elapsed);

        match self.written {
            Some(written) => format!("{elapsed}, {} to {}", format_size(self.processed), format_size(written)),
            None => elapsed,
        }
    }

    pub fn compression_speed(&self) -> Option<String> {
        let seconds = self.elapsed.as_secs_f64();
        let measurable = self.written.is_some() && seconds > 0.0;

        measurable.then(|| format_speed(self.processed as f64 / seconds))
    }

    pub fn packed_fraction(&self) -> Option<f32> {
        let written = self.written?;

        (self.processed > 0).then(|| written as f32 / self.processed as f32)
    }

    pub fn reveal_target(&self) -> Option<PathBuf> {
        let left_files = matches!(self.error, None | Some(Error::Incomplete(_)));

        self.request.reveal_target().filter(|_| left_files)
    }
}

#[cfg(test)]
mod tests {
    use rustyzip_core::ExtractOptions;
    use tempfile::TempDir;

    use super::*;
    use crate::testing::{ended_extraction, wait_until, write_zip};

    fn warnings(count: usize) -> Vec<String> {
        vec!["device: skipped".to_string(); count]
    }

    #[test]
    fn a_job_that_waits_for_an_answer_has_no_speed() {
        let folder = TempDir::new().unwrap();
        let archive = write_zip(folder.path(), "notes.zip");
        let options = ExtractOptions::new(folder.path());
        let mut job = RunningJob::start(JobRequest::Extract { archive, options }, &Context::default());
        job.throughput.record(0);
        wait_until(|| job.existing_file().is_some());

        let Polled::Running(job) = job.poll() else {
            panic!("the job did not wait");
        };

        assert!(job.throughput.samples.is_empty());
    }

    #[test]
    fn a_clean_job_is_complete() {
        let outcome = ended_extraction(None, Vec::new());

        assert_eq!(outcome.verdict(), Verdict::Complete);
        assert_eq!((outcome.headline().as_str(), outcome.facts().as_str()), ("Extracted sample.7z", "0.5 s"));
    }

    #[test]
    fn warnings_are_counted_in_the_headline() {
        let outcome = ended_extraction(None, warnings(3));

        assert_eq!(outcome.verdict(), Verdict::HasWarnings);
        assert_eq!(outcome.headline(), "Extracted sample.7z with 3 warnings");
    }

    #[test]
    fn an_incomplete_job_failed_but_left_files_to_show() {
        let outcome = ended_extraction(Some(Error::Incomplete(2)), warnings(2));

        assert_eq!(outcome.verdict(), Verdict::Failed);
        assert_eq!(outcome.headline(), "Extracted sample.7z, but 2 of the files could not be unpacked");
        assert!(outcome.reveal_target().is_some());
    }

    #[test]
    fn a_failed_job_has_nothing_to_show() {
        let outcome = ended_extraction(Some(Error::WrongPassword), Vec::new());

        assert_eq!(outcome.verdict(), Verdict::Failed);
        assert_eq!(outcome.reveal_target(), None);
    }
}
