use std::io::{self, BufWriter, ErrorKind, Write};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local};
use indicatif::{ProgressBar, ProgressStyle};
use rustyzip_core::{EntryInfo, Progress, Result, format_size};

const REFRESH_INTERVAL: Duration = Duration::from_millis(100);
const BAR_TEMPLATE: &str = "{spinner} [{elapsed_precise}] {wide_bar} {bytes}/{total_bytes} {bytes_per_sec} ETA {eta}";
const BYTES_PER_MEGABYTE: f64 = 1_000_000.0;
const SIZE_COLUMN_WIDTH: usize = 12;
const DATE_COLUMN_WIDTH: usize = 19;

/// How a job went that reached its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completion {
    Full,
    WithWarnings,
}

impl Completion {
    pub fn of(progress: &Progress) -> Self {
        match progress.warnings().is_empty() {
            true => Completion::Full,
            false => Completion::WithWarnings,
        }
    }

    pub fn exit_code(self) -> ExitCode {
        match self {
            Completion::Full => ExitCode::SUCCESS,
            Completion::WithWarnings => ExitCode::FAILURE,
        }
    }
}

/// Runs `job` on a worker thread and draws its progress until it ends.
pub fn run_with_progress(progress: &Progress, job: impl FnOnce() -> Result<()> + Send) -> Result<Completion> {
    let bar = ProgressBar::new(0);
    bar.set_style(ProgressStyle::with_template(BAR_TEMPLATE).expect("the bar template is valid"));

    let (result, elapsed) = thread::scope(|scope| {
        let (sender, report) = mpsc::channel();
        scope.spawn(move || sender.send(run_timed(job)));

        wait_for(&report, || {
            bar.set_length(progress.total());
            bar.set_position(progress.done());
        })
    });

    bar.finish_and_clear();
    print_warnings(progress)?;
    result?;
    print_summary(progress, elapsed)?;

    Ok(Completion::of(progress))
}

fn run_timed<T>(job: impl FnOnce() -> T) -> (T, Duration) {
    let started = Instant::now();
    let result = job();

    (result, started.elapsed())
}

/// Hands over the report as soon as it is there, and calls `refresh` while it is not.
fn wait_for<T>(report: &Receiver<T>, mut refresh: impl FnMut()) -> T {
    loop {
        match report.recv_timeout(REFRESH_INTERVAL) {
            Ok(report) => return report,
            Err(RecvTimeoutError::Timeout) => refresh(),
            Err(RecvTimeoutError::Disconnected) => panic!("the job thread panicked"),
        }
    }
}

pub fn print_warnings(progress: &Progress) -> Result<()> {
    let warnings = progress.warnings();

    print(io::stderr().lock(), |out| warnings.iter().try_for_each(|warning| writeln!(out, "warning: {warning}")))
}

fn print_summary(progress: &Progress, elapsed: Duration) -> Result<()> {
    let seconds = elapsed.as_secs_f64();
    let speed = progress.done() as f64 / BYTES_PER_MEGABYTE / seconds.max(f64::EPSILON);

    print_line(&format!("{} in {seconds:.2}s ({speed:.0} MB/s)", format_size(progress.done())))
}

pub fn print_line(line: &str) -> Result<()> {
    print(io::stdout().lock(), |out| writeln!(out, "{line}"))
}

pub fn print_listing(entries: &[EntryInfo]) -> Result<()> {
    print(io::stdout().lock(), |out| write_listing(entries, out))
}

/// A reader that closes the pipe early, as `head` does, has all it wants: that is no error.
fn print(stream: impl Write, write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> Result<()> {
    let mut out = BufWriter::new(stream);

    match write(&mut out).and_then(|()| out.flush()) {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        written => Ok(written?),
    }
}

fn write_listing(entries: &[EntryInfo], out: &mut dyn Write) -> io::Result<()> {
    writeln!(
        out,
        "{:<DATE_COLUMN_WIDTH$} {:>SIZE_COLUMN_WIDTH$} {:>SIZE_COLUMN_WIDTH$}  Name",
        "Modified", "Size", "Packed"
    )?;

    for entry in entries {
        writeln!(
            out,
            "{:<DATE_COLUMN_WIDTH$} {:>SIZE_COLUMN_WIDTH$} {:>SIZE_COLUMN_WIDTH$}  {}",
            entry.modified.map(format_time).unwrap_or_default(),
            entry.size.map(|size| size.to_string()).unwrap_or_default(),
            entry.packed_size.map(|size| size.to_string()).unwrap_or_default(),
            listed_path(entry),
        )?;
    }

    let files = entries.iter().filter(|entry| !entry.is_dir).count();
    let total: u64 = entries.iter().filter_map(|entry| entry.size).sum();

    writeln!(out, "{files} files, {}", format_size(total))
}

/// Zip and some tars store the slash at the end of a folder's path, the other archives do not.
fn listed_path(entry: &EntryInfo) -> String {
    match entry.is_dir {
        true => format!("{}/", entry.path.trim_end_matches('/')),
        false => entry.path.clone(),
    }
}

fn format_time(time: SystemTime) -> String {
    DateTime::<Local>::from(time).format("%Y-%m-%d %H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_that_is_there_is_taken_without_waiting() {
        let (sender, report) = mpsc::channel();
        sender.send("done").unwrap();
        let mut refreshes = 0;

        assert_eq!(wait_for(&report, || refreshes += 1), "done");
        assert_eq!(refreshes, 0);
    }

    #[test]
    fn the_bar_is_refreshed_until_the_report_comes() {
        let (sender, report) = mpsc::channel();
        let mut refreshes = 0;

        let received = wait_for(&report, || {
            refreshes += 1;
            sender.send("done").unwrap();
        });

        assert_eq!(received, "done");
        assert_eq!(refreshes, 1);
    }

    #[test]
    fn warnings_spoil_a_full_completion() {
        let progress = Progress::default();
        assert_eq!(Completion::of(&progress), Completion::Full);

        progress.warn("left out a.txt".to_string());
        assert_eq!(Completion::of(&progress), Completion::WithWarnings);
    }
}
