use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread;

use rayon::Scope;
use sevenz_rust2::ArchiveEntry;

use super::block_data::BlockData;
use super::budget::Budget;
use super::decoding::{Decoders, STREAM_BUFFER};
use super::entry_meta;
use super::files::FileUnpacker;
use super::plan::{BlockPlan, Contents};
use super::units::Unit;
use crate::error::{Error, Result, keep_going};
use crate::filters::Restored;
use crate::memory::physical_memory;
use crate::output::{EntryHandler, EntryMeta};
use crate::progress::{PartProgress, Progress};
use crate::thread_pool::build_pool;

const SHARE_OF_MEMORY: u64 = 4;
const SMALLEST_UNIT: u64 = 8 << 20;
pub(super) const UNITS_AHEAD_PER_THREAD: u64 = 2;
const UNITS_FOUND_AHEAD: usize = 1;
/// How much memory the files take that wait to be written.
const WAITING_FILES_SIZE: u64 = 128 << 20;

/// How much of the computer a job may use.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    pub threads: usize,
    pub memory: u64,
    /// Smaller parts of a block are not worth a thread of their own.
    pub smallest_unit: u64,
}

impl Limits {
    pub fn of_this_computer(threads: usize) -> Self {
        let memory = physical_memory().map_or(u64::MAX, |memory| memory / SHARE_OF_MEMORY);

        Self { threads, memory, smallest_unit: SMALLEST_UNIT }
    }
}

/// What the threads share that unpack an archive together.
pub(super) struct Job<'s> {
    pub contents: &'s Contents<'s>,
    pub handler: &'s dyn EntryHandler,
    pub progress: &'s Progress,
    pub limits: Limits,
    pub memory: Budget,
    pub units_ahead: Budget,
    pub waiting_files: Budget,
    /// Set by the first file from an encrypted block that has the right checksum.
    pub password_is_right: AtomicBool,
    plans: Vec<BlockPlan>,
    next_plan: AtomicUsize,
    failure: OnceLock<Error>,
}

impl<'s> Job<'s> {
    pub fn new(contents: &'s Contents<'s>, handler: &'s dyn EntryHandler, limits: Limits) -> Self {
        Self {
            contents,
            handler,
            progress: contents.source.progress(),
            limits,
            memory: Budget::new(limits.memory),
            units_ahead: Budget::new(UNITS_AHEAD_PER_THREAD * limits.threads as u64),
            waiting_files: Budget::new(WAITING_FILES_SIZE),
            password_is_right: AtomicBool::new(false),
            plans: contents.plan_blocks(&limits),
            next_plan: AtomicUsize::new(0),
            failure: OnceLock::new(),
        }
    }

    pub fn run(self) -> Result<()> {
        let size = self.plans.iter().map(|plan| plan.size).sum();
        self.progress.set_total(size);
        self.refuse_missing_password()?;

        let decoders = build_pool(self.limits.threads.min(1 + (size / STREAM_BUFFER) as usize))?;
        let writers = build_pool(self.limits.threads.min(1 + self.contents.archive.files.len()))?;
        writers.in_place_scope(|writers| {
            self.create_folders(writers);
            decoders.in_place_scope(|decoders| self.unpack_blocks(decoders, writers));
            // They come last because a wrong password has shown up by now, and should leave no files.
            self.create_empty_files(writers);
        });

        self.failure.into_inner().map_or(Ok(()), Err)
    }

    fn refuse_missing_password(&self) -> Result<()> {
        let needs_password = self.plans.iter().any(|plan| plan.is_encrypted);
        if needs_password && !self.contents.keys.has_password() {
            return Err(Error::PasswordRequired);
        }

        Ok(())
    }

    fn create_folders(&'s self, writers: &Scope<'s>) {
        for folder in self.contents.entries_without_data().filter(|entry| entry.is_directory) {
            self.finish_entry(folder, writers, |handler, meta| handler.directory(meta));
        }
    }

    fn create_empty_files(&'s self, writers: &Scope<'s>) {
        for file in self.contents.entries_without_data().filter(|entry| !entry.is_directory) {
            self.finish_entry(file, writers, |handler, meta| handler.small_file(meta, &[]));
        }
    }

    /// Lets one of the `writers` do the last step for an entry.
    pub fn finish_entry(
        &'s self,
        entry: &'s ArchiveEntry,
        writers: &Scope<'s>,
        finish: impl FnOnce(&dyn EntryHandler, &EntryMeta) -> Result<()> + Send + 's,
    ) {
        writers.spawn(move |_| {
            let meta = entry_meta(entry);

            let finished = self.check().and_then(|()| finish(self.handler, &meta));
            if let Err(error) = keep_going(finished, meta.path, self.progress) {
                self.fail(error);
            }
        });
    }

    fn unpack_blocks(&'s self, decoders: &Scope<'s>, writers: &Scope<'s>) {
        let unpackers = self.limits.threads.min(self.plans.len());

        thread::scope(|scope| {
            for _ in 0..unpackers {
                scope.spawn(|| self.unpack_waiting_blocks(decoders, writers));
            }
        });
    }

    fn unpack_waiting_blocks(&'s self, decoders: &Scope<'s>, writers: &Scope<'s>) {
        let mut decoders = Decoders { job: self, pool: decoders, source: self.contents.source.clone() };

        while let Some(plan) = self.plans.get(self.next_plan.fetch_add(1, Ordering::Relaxed)) {
            let progress = PartProgress::new(self.progress, plan.size);
            let files = FileUnpacker { job: self, plan, writers, progress };

            let unpacked = thread::scope(|scope| {
                let units = self.find_units(plan, scope);
                let data = BlockData::new(plan, &mut decoders, units);

                files.unpack_wanted(&mut Restored::new(data, plan.filter()))
            });

            if let Err(error) = unpacked {
                return self.fail(error);
            }
        }
    }

    /// Looks for the units of a divided block in the background. Other blocks have none.
    fn find_units<'scope>(
        &'scope self,
        plan: &'scope BlockPlan,
        scope: &'scope thread::Scope<'scope, '_>,
    ) -> Receiver<Unit> {
        let (sender, found) = sync_channel(UNITS_FOUND_AHEAD);

        if let Some(units) = plan.wanted_units(self.contents.source.clone(), self.limits.smallest_unit) {
            scope.spawn(move || send_until_refused(units, &sender));
        }

        found
    }

    /// Ends the job. What fails after the first error only fails because of it.
    fn fail(&self, error: Error) {
        let _ = self.failure.set(error);
    }

    /// Fails when there is no point in going on.
    pub fn check(&self) -> Result<()> {
        if self.failure.get().is_some() || self.progress.is_cancelled() {
            return Err(Error::Cancelled);
        }

        Ok(())
    }
}

/// Goes on until nobody takes the units any more.
fn send_until_refused(mut units: impl Iterator<Item = Unit>, found: &SyncSender<Unit>) {
    let _ = units.try_for_each(|unit| found.send(unit));
}
