use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::Duration;

use crate::error::Result;
use crate::memory::physical_memory;
use crate::progress::Progress;
use crate::thread_pool::build_pool;

const JOBS_PER_THREAD: usize = 2;
const SHARE_OF_MEMORY: u64 = 4;
const CANCEL_CHECK_INTERVAL: Duration = Duration::from_millis(50);

/// Runs jobs on all threads, and gives their results in the order the jobs came in.
#[derive(Debug)]
pub(crate) struct OrderedJobs<'p, T> {
    pool: rayon::ThreadPool,
    started: VecDeque<Job<T>>,
    memory_limit: u64,
    progress: &'p Progress,
    /// Set once nobody waits for the results any more.
    is_abandoned: Arc<AtomicBool>,
}

#[derive(Debug)]
struct Job<T> {
    memory: u64,
    result: Receiver<T>,
}

impl<'p, T: Send + 'static> OrderedJobs<'p, T> {
    pub fn new(threads: usize, progress: &'p Progress) -> Result<Self> {
        let memory_limit = physical_memory().unwrap_or(u64::MAX) / SHARE_OF_MEMORY;

        Ok(Self {
            pool: build_pool(threads)?,
            started: VecDeque::new(),
            memory_limit,
            progress,
            is_abandoned: Arc::default(),
        })
    }

    /// Whether more jobs would only take up memory, or too much of it.
    pub fn is_full(&self) -> bool {
        let is_busy = self.started.len() >= self.pool.current_num_threads() * JOBS_PER_THREAD;
        let memory: u64 = self.started.iter().map(|job| job.memory).sum();

        is_busy || memory >= self.memory_limit
    }

    /// Starts a job which takes `memory` bytes until someone asks for its result.
    pub fn add(&mut self, memory: u64, job: impl FnOnce() -> T + Send + 'static) {
        let (sender, result) = sync_channel(1);
        let is_abandoned = self.is_abandoned.clone();
        self.pool.spawn(move || {
            if !is_abandoned.load(Ordering::Relaxed) {
                let _ = sender.send(job());
            }
        });
        self.started.push_back(Job { memory, result });
    }

    /// Waits for the result of the oldest job. There is none once all results were taken.
    pub fn next_result(&mut self) -> Result<Option<T>> {
        let Some(oldest) = self.started.pop_front() else {
            return Ok(None);
        };

        loop {
            self.progress.check_cancelled()?;
            match oldest.result.recv_timeout(CANCEL_CHECK_INTERVAL) {
                Ok(result) => return Ok(Some(result)),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => panic!("a job ended without a result"),
            }
        }
    }
}

/// The pool runs all its jobs, even when it is gone.
impl<T> Drop for OrderedJobs<'_, T> {
    fn drop(&mut self) {
        self.is_abandoned.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::thread;

    use super::*;
    use crate::error::Error;

    #[test]
    fn results_come_in_the_order_of_the_jobs() {
        let progress = Progress::default();
        let mut jobs = OrderedJobs::new(4, &progress).unwrap();

        for number in 0..8 {
            jobs.add(0, move || {
                thread::sleep(Duration::from_millis(8 - number));

                number
            });
        }

        assert!(jobs.is_full());
        let results: Vec<u64> = std::iter::from_fn(|| jobs.next_result().unwrap()).collect();
        assert_eq!(results, [0, 1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn large_jobs_are_not_started_all_at_once() {
        let progress = Progress::default();
        let mut jobs = OrderedJobs::new(16, &progress).unwrap();
        jobs.memory_limit = 100;

        jobs.add(60, || ());
        assert!(!jobs.is_full());
        jobs.add(60, || ());
        assert!(jobs.is_full());
        jobs.next_result().unwrap();
        assert!(!jobs.is_full());
    }

    #[test]
    fn jobs_that_nobody_waits_for_are_not_begun() {
        let progress = Progress::default();
        let mut jobs = OrderedJobs::new(1, &progress).unwrap();
        let (keep_first_busy, end_of_first) = channel::<()>();
        let (begin_second, start_of_second) = channel();
        jobs.add(0, move || assert!(end_of_first.recv().is_err()));
        jobs.add(0, move || begin_second.send(()).unwrap());

        drop(jobs);
        drop(keep_first_busy);

        assert!(start_of_second.recv().is_err());
    }

    #[test]
    fn nobody_waits_for_a_cancelled_job() {
        let progress = Progress::default();
        let mut jobs = OrderedJobs::new(1, &progress).unwrap();
        jobs.add(0, || thread::sleep(Duration::from_secs(5)));
        progress.cancel();

        let started = std::time::Instant::now();
        assert!(matches!(jobs.next_result(), Err(Error::Io(_))));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
