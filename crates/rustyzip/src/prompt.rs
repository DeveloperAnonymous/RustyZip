use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rustyzip_core::OverwriteMode;

/// Where a job asks what to do about files that are already there, and waits for the answer.
#[derive(Default)]
pub struct Prompt {
    state: Mutex<State>,
    answered: Condvar,
}

#[derive(Default)]
enum State {
    #[default]
    NotAsked,
    Waiting {
        existing: PathBuf,
        since: Instant,
    },
    Answered {
        /// `None` stops the job.
        answer: Option<OverwriteMode>,
        waited: Duration,
    },
}

impl State {
    fn waited(&self) -> Duration {
        match self {
            State::NotAsked => Duration::ZERO,
            State::Waiting { since, .. } => since.elapsed(),
            State::Answered { waited, .. } => *waited,
        }
    }
}

impl Prompt {
    /// Asks about the file `existing`, and waits until somebody answers.
    pub fn ask(&self, existing: &Path) -> Option<OverwriteMode> {
        let mut state = self.lock();

        loop {
            match &*state {
                State::NotAsked => *state = State::Waiting { existing: existing.to_path_buf(), since: Instant::now() },
                State::Waiting { .. } => state = self.answered.wait(state).expect("prompt lock poisoned"),
                State::Answered { answer, .. } => return *answer,
            }
        }
    }

    /// Answers the question, or one that is still to come.
    pub fn answer(&self, answer: Option<OverwriteMode>) {
        let mut state = self.lock();
        *state = State::Answered { answer, waited: state.waited() };
        self.answered.notify_all();
    }

    /// The file that the job asks about, as long as it waits.
    pub fn existing_file(&self) -> Option<PathBuf> {
        match &*self.lock() {
            State::Waiting { existing, .. } => Some(existing.clone()),
            State::NotAsked | State::Answered { .. } => None,
        }
    }

    /// How long the job had to wait so far.
    pub fn waited(&self) -> Duration {
        self.lock().waited()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("prompt lock poisoned")
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    const EXISTING: &str = "note.txt";
    const POLL_INTERVAL: Duration = Duration::from_millis(1);

    #[test]
    fn a_job_waits_for_the_answer() {
        let prompt = Prompt::default();

        thread::scope(|scope| {
            let job = scope.spawn(|| prompt.ask(Path::new(EXISTING)));

            while prompt.existing_file().is_none() {
                thread::sleep(POLL_INTERVAL);
            }

            assert_eq!(prompt.existing_file().unwrap(), Path::new(EXISTING));
            assert!(!job.is_finished());
            prompt.answer(Some(OverwriteMode::Skip));

            assert_eq!(job.join().unwrap(), Some(OverwriteMode::Skip));
        });

        assert_eq!(prompt.existing_file(), None);
    }

    #[test]
    fn an_answer_ahead_of_the_question_counts_too() {
        let prompt = Prompt::default();
        prompt.answer(None);

        assert_eq!(prompt.ask(Path::new(EXISTING)), None);
        assert_eq!(prompt.waited(), Duration::ZERO);
    }

    #[test]
    fn the_wait_ends_with_the_answer() {
        const WAIT: Duration = Duration::from_millis(20);
        let prompt = Prompt::default();

        thread::scope(|scope| {
            scope.spawn(|| prompt.ask(Path::new(EXISTING)));

            while prompt.waited() < WAIT {
                thread::sleep(POLL_INTERVAL);
            }

            prompt.answer(Some(OverwriteMode::Skip));
        });

        let waited = prompt.waited();
        thread::sleep(POLL_INTERVAL);

        assert!(waited >= WAIT);
        assert_eq!(prompt.waited(), waited);
    }
}
