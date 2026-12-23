use std::cell::Cell;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::{Error, cancelled_io_error};

/// Shared between a running job and whoever watches it: byte counters, warnings, and a
/// cancel flag that every reader checks.
#[derive(Debug, Default)]
pub struct Progress {
    total: AtomicU64,
    done: Arc<AtomicU64>,
    /// How much of the data gets a first try, and how much of that is done.
    first_try: AtomicU64,
    tried: Arc<AtomicU64>,
    packed: AtomicU64,
    packed_size: AtomicU64,
    written: AtomicU64,
    cancelled: Arc<AtomicBool>,
    failed: AtomicUsize,
    warnings: Mutex<Vec<String>>,
}

impl Progress {
    /// For work that the user does not see: it counts and warns for itself, but is cancelled
    /// together with this job.
    pub(crate) fn unseen(&self) -> Self {
        Self { cancelled: self.cancelled.clone(), ..Self::default() }
    }

    /// Like [`Progress::unseen`], for the first try at some of the data. The user sees that it is a
    /// part of the work.
    pub(crate) fn first_try(&self) -> Self {
        Self { done: self.tried.clone(), ..self.unseen() }
    }

    /// Notes that `size` bytes of the data will get a first try. This has to be known before any
    /// work is done, since the share that is done would shrink otherwise.
    pub(crate) fn expect_first_try(&self, size: u64) {
        self.first_try.store(size, Ordering::Relaxed);
    }

    /// Counts what `other` counted, and passes its warnings on.
    pub(crate) fn take_over(&self, other: &Self) {
        self.advance(other.done());

        for warning in other.warnings() {
            self.warn(warning);
        }
    }

    pub fn set_total(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
    }

    pub fn advance(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    /// How much of the total is done. With a first try, it is as much as is done of all the work.
    pub fn done(&self) -> u64 {
        let done = self.done.load(Ordering::Relaxed);

        let first_try = self.first_try.load(Ordering::Relaxed);
        if first_try == 0 {
            return done;
        }

        let work_done = u128::from(done + self.tried.load(Ordering::Relaxed));
        let work = u128::from(self.total() + first_try);

        (work_done * u128::from(self.total()) / work) as u64
    }

    /// Size of the archive so far, while compressing.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }

    pub(crate) fn set_written(&self, bytes: u64) {
        self.written.store(bytes, Ordering::Relaxed);
    }

    /// Notes that `bytes` of input are now part of the archive, not just read into memory. The
    /// archive's size is taken at the same moment, since it keeps growing between two notes.
    pub(crate) fn add_packed(&self, bytes: u64) {
        if bytes > 0 {
            self.packed.fetch_add(bytes, Ordering::Relaxed);
            self.match_packed_size();
        }
    }

    pub(crate) fn match_packed_size(&self) {
        self.packed_size.store(self.written(), Ordering::Relaxed);
    }

    /// The archive's size against the input it holds; `None` until something is written.
    pub fn packed_fraction(&self) -> Option<f64> {
        let packed = self.packed.load(Ordering::Relaxed);
        let packed_size = self.packed_size.load(Ordering::Relaxed);
        let measurable = packed > 0 && packed_size > 0;

        measurable.then(|| packed_size as f64 / packed as f64)
    }

    pub fn fraction(&self) -> f32 {
        let total = self.total();
        if total == 0 {
            return 0.0;
        }

        (self.done() as f64 / total as f64).min(1.0) as f32
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Notes something the job left out or changed, for the user to see once it ends.
    pub fn warn(&self, warning: String) {
        self.warnings.lock().expect("progress lock poisoned").push(warning);
    }

    /// Notes an entry of an archive that could not be unpacked. The user sees it as a warning.
    pub(crate) fn fail(&self, path: &str, error: &Error) {
        self.failed.fetch_add(1, Ordering::Relaxed);
        self.warn(format!("{path}: {error}"));
    }

    pub(crate) fn failed(&self) -> usize {
        self.failed.load(Ordering::Relaxed)
    }

    pub fn warnings(&self) -> Vec<String> {
        self.warnings.lock().expect("progress lock poisoned").clone()
    }

    pub(crate) fn check_cancelled(&self) -> io::Result<()> {
        if self.is_cancelled() {
            return Err(cancelled_io_error());
        }

        Ok(())
    }
}

/// Counts a part of a job, such as an entry of an archive, into its [`Progress`].
pub(crate) struct PartProgress<'p> {
    progress: &'p Progress,
    size: u64,
    counted: Cell<u64>,
}

impl<'p> PartProgress<'p> {
    pub fn new(progress: &'p Progress, size: u64) -> Self {
        Self { progress, size, counted: Cell::new(0) }
    }

    /// Takes `size` bytes out of this part, which then count for themselves.
    pub fn split(&self, size: u64) -> Self {
        self.counted.set(self.counted.get() + size);

        Self::new(self.progress, size)
    }

    /// Counts what is read of `data`, and fails once the job is cancelled.
    pub fn follow<R: Read>(&self, data: R) -> impl Read {
        FollowedData { data, part: self }
    }

    pub fn count(&self, bytes: u64) {
        self.count_to(self.counted.get() + bytes);
    }

    /// Counts what lies before `position`, as far as that did not happen yet.
    pub fn count_to(&self, position: u64) {
        let more = position.min(self.size).saturating_sub(self.counted.get());
        self.counted.set(self.counted.get() + more);
        self.progress.advance(more);
    }

    /// Counts the rest, which nobody had to read or which could not be read.
    pub fn finish(&self) {
        self.count_to(self.size);
    }
}

struct FollowedData<'c, 'p, R> {
    data: R,
    part: &'c PartProgress<'p>,
}

impl<R: Read> Read for FollowedData<'_, '_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.part.progress.check_cancelled()?;
        let read = self.data.read(buf)?;
        self.part.count(read as u64);

        Ok(read)
    }
}

/// Counts what a multithreaded encoder has packed. It reads up to `in_flight` bytes ahead of
/// what it has written, so only the bytes before those count until it finishes.
pub(crate) struct EncoderInput<'a> {
    progress: &'a Progress,
    in_flight: u64,
    taken: Cell<u64>,
}

impl<'a> EncoderInput<'a> {
    pub fn new(progress: &'a Progress, in_flight: u64) -> Self {
        Self { progress, in_flight, taken: Cell::new(0) }
    }

    pub fn take(&self, bytes: u64) {
        let before = self.taken.get();
        let after = before + bytes;
        self.taken.set(after);
        self.progress.add_packed(after.saturating_sub(self.in_flight) - before.saturating_sub(self.in_flight));
    }

    pub fn finish(&self) {
        self.progress.add_packed(self.taken.replace(0).min(self.in_flight));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_try_is_a_part_of_the_work() {
        let progress = Progress::default();
        progress.set_total(100);
        progress.expect_first_try(60);
        let first_try = progress.first_try();
        first_try.advance(40);
        assert_eq!((progress.done(), first_try.done()), (25, 40));

        first_try.advance(20);
        progress.advance(100);
        assert_eq!(progress.done(), 100);
    }

    #[test]
    fn what_was_done_unseen_can_be_taken_over() {
        let (progress, unseen) = (Progress::default(), Progress::default());
        unseen.advance(7);
        unseen.warn("left out a.txt".to_string());
        progress.take_over(&unseen);

        assert_eq!(progress.done(), 7);
        assert_eq!(progress.warnings(), ["left out a.txt"]);
    }

    #[test]
    fn a_part_counts_in_full_once_it_is_finished_with() {
        let progress = Progress::default();

        for (size, read) in [(10, 10), (10, 4), (10, 0), (0, 0)] {
            let before = progress.done();
            let part = PartProgress::new(&progress, size);
            io::copy(&mut part.follow(io::repeat(1).take(read)), &mut io::sink()).unwrap();
            assert_eq!(progress.done() - before, read);
            part.finish();

            assert_eq!(progress.done() - before, size, "{read} of {size}");
        }
    }

    #[test]
    fn what_is_split_off_a_part_counts_for_itself() {
        let progress = Progress::default();
        let part = PartProgress::new(&progress, 10);
        let split = part.split(4);
        part.finish();
        assert_eq!(progress.done(), 6);

        split.finish();
        assert_eq!(progress.done(), 10);
    }
}
