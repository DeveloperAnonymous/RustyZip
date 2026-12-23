use std::sync::Mutex;
use std::sync::mpsc::{Receiver, sync_channel};

use rayon::Scope;

use crate::error::Result;

use super::packer::Packer;

/// The threads that pack, each with a packer of its own.
pub(super) struct Workers<'w, 'scope, 'j> {
    pub scope: &'w Scope<'scope>,
    pub packers: &'scope [Mutex<Packer<'j>>],
}

impl<'scope, 'j> Workers<'_, 'scope, 'j> {
    /// Starts a job on the next free thread.
    pub fn start<T: Send + 'scope>(
        &self,
        job: impl FnOnce(&mut Packer<'j>) -> Result<T> + Send + 'scope,
    ) -> Pending<T> {
        let (sender, receiver) = sync_channel(1);
        let packers = self.packers;
        self.scope.spawn(move |_| {
            let thread = rayon::current_thread_index().expect("jobs run on the threads of a pool");
            let mut packer = packers[thread].lock().expect("no other thread uses this packer");
            // Nobody waits for the result once writing the archive has failed.
            let _ = sender.send(job(&mut packer));
        });

        Pending(receiver)
    }
}

/// The result of a job that may still be running.
pub(super) struct Pending<T>(Receiver<Result<T>>);

impl<T> Pending<T> {
    pub fn wait(self) -> Result<T> {
        self.0.recv().expect("every job ends with a result")
    }
}
