use std::io::Read;

use rayon::prelude::*;

use super::{EntryHandler, EntryMeta, OwnedMeta};
use crate::error::{Result, keep_going};
use crate::progress::Progress;

const BATCH_BYTES: u64 = 64 << 20;
const BATCH_FILES: usize = 1024;

/// A file that is unpacked, but only in memory.
struct BufferedFile {
    meta: OwnedMeta,
    data: Vec<u8>,
}

/// For formats that decode entries one after another: small files are read into memory and
/// written in batches on all threads, since creating many files one by one is slower than
/// decoding them.
pub(crate) struct BatchedFiles<'h> {
    handler: &'h dyn EntryHandler,
    progress: &'h Progress,
    pending: Vec<BufferedFile>,
    pending_bytes: u64,
}

impl<'h> BatchedFiles<'h> {
    pub fn new(handler: &'h dyn EntryHandler, progress: &'h Progress) -> Self {
        Self { handler, progress, pending: Vec::new(), pending_bytes: 0 }
    }

    pub fn add(&mut self, entry: &EntryMeta, size: u64, data: &mut dyn Read) -> Result<()> {
        let is_worth_buffering = size <= BATCH_BYTES && self.handler.writes_files();
        if !is_worth_buffering {
            self.write_pending()?;

            return keep_going(self.handler.file(entry, data), entry.path, self.progress);
        }

        let mut buffer = Vec::with_capacity(size as usize);
        data.read_to_end(&mut buffer)?;
        self.pending_bytes += size;
        self.pending.push(BufferedFile { meta: OwnedMeta::from(entry), data: buffer });

        let batch_full = self.pending_bytes >= BATCH_BYTES || self.pending.len() >= BATCH_FILES;
        if batch_full {
            self.write_pending()?;
        }

        Ok(())
    }

    pub fn directory(&self, entry: &EntryMeta) -> Result<()> {
        keep_going(self.handler.directory(entry), entry.path, self.progress)
    }

    pub fn hard_link(&mut self, entry: &EntryMeta, original: &str) -> Result<()> {
        self.write_pending()?;

        keep_going(self.handler.hard_link(entry, original), entry.path, self.progress)
    }

    fn write_pending(&mut self) -> Result<()> {
        let batch = std::mem::take(&mut self.pending);
        self.pending_bytes = 0;

        batch.par_iter().try_for_each(|file| {
            let entry = file.meta.borrow();
            keep_going(self.handler.small_file(&entry, &file.data), entry.path, self.progress)
        })
    }

    pub fn finish(mut self) -> Result<()> {
        self.write_pending()
    }
}
