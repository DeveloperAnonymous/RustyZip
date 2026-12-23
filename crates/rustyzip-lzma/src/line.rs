use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use crate::END_OF_STREAM;
use crate::section::Section;
use crate::stream::{Packed, Piece};
use crate::weave::{Errand, Walk, Weave};

/// The assembly line between the thread that reads, those that encode and the one that writes.
/// Work is taken in any order, but leaves the line in the order it came in.
pub(crate) struct Line<N, E> {
    state: Mutex<State<N, E>>,
    changed: Condvar,
}

struct State<N, E> {
    jobs: VecDeque<Job<N>>,
    /// The number of the first job, which is also how many have left the line.
    first: usize,
    weave: Weave,
    most_waiting: usize,
    is_closed: bool,
    is_stopped: bool,
    failure: Option<E>,
}

/// Sections that one thread encodes in one go, each being a piece of the data.
struct Job<N> {
    pieces: Vec<Piece<N>>,
    stage: Stage,
}

enum Stage {
    /// Its matches are still being found.
    Woven,
    Ready(Vec<Arc<Section>>),
    Encoding,
    Done(Vec<Vec<u8>>),
}

pub(crate) enum Task {
    Weave(Errand),
    Encode { job: usize, sections: Vec<Arc<Section>> },
}

impl<N, E> Line<N, E> {
    /// At most `most_waiting` finished jobs wait for an unfinished one or for the output.
    pub fn new(weave: Weave, most_waiting: usize) -> Self {
        let state = State {
            jobs: VecDeque::new(),
            first: 0,
            weave,
            most_waiting,
            is_closed: false,
            is_stopped: false,
            failure: None,
        };

        Self { state: Mutex::new(state), changed: Condvar::new() }
    }

    /// Changes the state and wakes everyone who may be waiting for that.
    fn update<R>(&self, change: impl FnOnce(&mut State<N, E>) -> R) -> R {
        let result = change(&mut self.lock());
        self.changed.notify_all();

        result
    }

    fn lock(&self) -> MutexGuard<'_, State<N, E>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues a section whose matches come from the shared trees.
    pub fn push_woven(&self, section: Arc<Section>, piece: Piece<N>) {
        self.update(|state| {
            let job = state.first + state.jobs.len();
            state.jobs.push_back(Job { pieces: vec![piece], stage: Stage::Woven });
            state.weave.push(job, section);
        });
    }

    /// Queues sections that need nothing but their own window.
    pub fn push_ready(&self, sections: Vec<Arc<Section>>, pieces: Vec<Piece<N>>) {
        self.update(|state| state.jobs.push_back(Job { pieces, stage: Stage::Ready(sections) }));
    }

    /// Queues the end of a stream whose data has all been queued before.
    pub fn push_ending(&self, ending: N) {
        let piece = Piece { length: 0, ending: Some(ending) };
        let job = Job { pieces: vec![piece], stage: Stage::Done(vec![Vec::new()]) };
        self.update(|state| state.jobs.push_back(job));
    }

    /// Nothing more will be queued.
    pub fn close(&self) {
        self.update(|state| state.is_closed = true);
    }

    pub fn fail(&self, error: E) {
        self.update(|state| {
            state.failure.get_or_insert(error);
            state.stop();
        });
    }

    pub fn stop(&self) {
        self.update(State::stop);
    }

    pub fn is_stopped(&self) -> bool {
        self.lock().is_stopped
    }

    /// Waits for something to do. There is nothing more once the line is stopped, or closed and
    /// all its jobs are taken.
    pub fn next_task(&self) -> Option<Task> {
        let mut state = self.lock();

        loop {
            if state.is_stopped {
                return None;
            }

            if let Some(task) = state.next_task() {
                return Some(task);
            }

            if state.is_closed && state.jobs.iter().all(Job::is_taken) {
                return None;
            }

            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub fn finish_index(&self, number: usize) {
        self.update(|state| {
            if !state.is_stopped {
                state.weave.finish_index(number);
            }
        });
    }

    pub fn finish_walk(&self, walk: Walk) {
        self.update(|state| {
            if state.is_stopped {
                return;
            }

            if let Some((job, section)) = state.weave.finish_walk(walk) {
                state.job(job).stage = Stage::Ready(vec![section]);
            }
        });
    }

    pub fn finish_encoding(&self, job: usize, outputs: Vec<Vec<u8>>) {
        self.update(|state| {
            if !state.is_stopped {
                state.job(job).stage = Stage::Done(outputs);
            }
        });
    }

    /// Waits for the oldest job, and returns nothing once all have left or one has failed.
    pub fn next_finished(&self) -> Result<Option<Vec<Packed<N>>>, E> {
        let mut state = self.lock();

        loop {
            if let Some(error) = state.failure.take() {
                return Err(error);
            }

            if state.is_stopped || (state.is_closed && state.jobs.is_empty()) {
                return Ok(None);
            }

            if let Some(finished) = state.take_finished() {
                self.changed.notify_all();

                return Ok(Some(finished));
            }

            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Lets the other threads end when one is lost, in place of waiting for it forever.
pub(crate) struct StopOnPanic<'a, N, E>(pub &'a Line<N, E>);

impl<N, E> Drop for StopOnPanic<'_, N, E> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.stop();
        }
    }
}

impl<N> Job<N> {
    fn is_taken(&self) -> bool {
        matches!(self.stage, Stage::Encoding | Stage::Done(_))
    }
}

impl<N, E> State<N, E> {
    fn job(&mut self, number: usize) -> &mut Job<N> {
        &mut self.jobs[number - self.first]
    }

    /// Lets go of all sections, so that the reading thread gets their arenas back.
    fn stop(&mut self) {
        self.is_stopped = true;
        self.jobs.clear();
        self.weave.clear();
    }

    /// Encoding goes first, since that is what sets memory free.
    fn next_task(&mut self) -> Option<Task> {
        let job_limit = self.first + self.most_waiting;

        self.next_encoding().or_else(|| self.weave.next_errand(job_limit).map(Task::Weave))
    }

    fn next_encoding(&mut self) -> Option<Task> {
        let index = self.jobs.iter().take(self.most_waiting).position(|job| matches!(job.stage, Stage::Ready(_)))?;
        let Stage::Ready(sections) = std::mem::replace(&mut self.jobs[index].stage, Stage::Encoding) else {
            unreachable!("the job was just found to be ready");
        };

        Some(Task::Encode { job: self.first + index, sections })
    }

    fn take_finished(&mut self) -> Option<Vec<Packed<N>>> {
        let job = self.jobs.pop_front_if(|job| matches!(job.stage, Stage::Done(_)))?;
        self.first += 1;
        let Stage::Done(outputs) = job.stage else {
            unreachable!("the job was just found to be done");
        };

        Some(outputs.into_iter().zip(job.pieces).map(|(bytes, source)| pack(bytes, source)).collect())
    }
}

fn pack<N>(mut bytes: Vec<u8>, source: Piece<N>) -> Packed<N> {
    if source.ending.is_some() {
        bytes.push(END_OF_STREAM);
    }

    Packed { bytes, source }
}
