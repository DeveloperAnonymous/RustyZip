use std::io::{self, Read};
use std::sync::atomic::Ordering;

use crc32fast::Hasher;
use rayon::Scope;
use sevenz_rust2::ArchiveEntry;

use super::block_data::BlockData;
use super::decoding::{damaged, is_damage};
use super::entry_meta;
use super::job::Job;
use super::plan::BlockPlan;
use crate::error::{Error, Result, keep_going};
use crate::filters::Restored;
use crate::progress::PartProgress;

/// Files up to this size are unpacked in memory and written by other threads, because creating
/// many files one by one is slower than unpacking them.
const SMALL_FILE: u64 = 8 << 20;
const WAITING_FILE_OVERHEAD: u64 = 4 << 10;

/// Takes the files of one block out of its data.
pub(super) struct FileUnpacker<'t, 's> {
    pub job: &'s Job<'s>,
    pub plan: &'s BlockPlan,
    pub writers: &'t Scope<'s>,
    pub progress: PartProgress<'s>,
}

impl<'s> FileUnpacker<'_, 's> {
    pub fn unpack_wanted(&self, block: &mut Restored<BlockData<'_, '_, 's>>) -> Result<()> {
        let mut end = 0;

        for file in self.plan.files.clone() {
            let entry = &self.job.contents.archive.files[file];
            end += entry.size;

            if self.job.contents.wants_data_of(file) {
                let unpacked = self.unpack(file, block).map_err(|error| self.blame_password(error));
                keep_going(unpacked, &entry.name, self.job.progress)?;
            }

            // Under a filter all data is wanted, and nothing can be made of what follows damage.
            if let Restored::Unfiltered(data) = block {
                data.skip_to(end, &self.progress)?;
            }
        }

        block.filtered().skip_to(end, &self.progress)?;
        self.progress.finish();

        Ok(())
    }

    fn unpack(&self, file: usize, block: &mut Restored<BlockData<'_, '_, 's>>) -> Result<()> {
        let entry = &self.job.contents.archive.files[file];
        let mut data = FileData {
            left: entry.size,
            block,
            checksum: self.job.contents.checksum(file),
            hasher: Hasher::new(),
            is_verified: false,
        };
        let unpacked = match entry.size {
            0..=SMALL_FILE => self.unpack_small(entry, &mut data),
            _ => self.unpack_large(entry, &mut data),
        };
        unpacked.map_err(unwrap_error)?;

        if self.plan.is_encrypted && data.is_verified {
            self.job.password_is_right.store(true, Ordering::Relaxed);
        }

        Ok(())
    }

    fn unpack_small(&self, entry: &'s ArchiveEntry, data: &mut FileData<'_, '_, '_, 's>) -> Result<()> {
        let needed = entry.size + WAITING_FILE_OVERHEAD;
        let memory = self.job.waiting_files.reserve(needed, || self.job.check())?;
        let mut content = Vec::with_capacity(entry.size as usize);
        data.read_to_end(&mut content)?;
        let progress = self.progress.split(entry.size);
        self.job.finish_entry(entry, self.writers, move |handler, meta| {
            let written = handler.small_file(meta, &content);
            drop(memory);
            progress.finish();

            written
        });

        Ok(())
    }

    fn unpack_large(&self, entry: &ArchiveEntry, data: &mut FileData) -> Result<()> {
        data.block.filtered().wait()?;
        let written = self.job.handler.file(&entry_meta(entry), &mut self.progress.follow(&mut *data));
        data.take_rest_out_of_filter(&self.progress);

        written
    }

    /// Data that was encrypted turns into garbage under a wrong password.
    fn blame_password(&self, error: Error) -> Error {
        let is_password_in_doubt = self.plan.is_encrypted && !self.job.password_is_right.load(Ordering::Relaxed);
        if is_password_in_doubt && is_damage(&error) {
            return Error::WrongPassword;
        }

        error
    }
}

/// Our own error, which had to go through a reader as an I/O error.
fn unwrap_error(error: Error) -> Error {
    match error {
        Error::Io(error) => error.downcast().unwrap_or_else(Error::Io),
        other => other,
    }
}

/// The data of one file, which only ends well if it has the right checksum.
struct FileData<'a, 'd, 't, 's> {
    block: &'a mut Restored<BlockData<'d, 't, 's>>,
    left: u64,
    checksum: Option<u32>,
    hasher: Hasher,
    is_verified: bool,
}

impl FileData<'_, '_, '_, '_> {
    /// A filter only gets to the next file through all of this one, even if nobody wrote it.
    fn take_rest_out_of_filter(&mut self, progress: &PartProgress) {
        if matches!(self.block, Restored::Unfiltered(_)) {
            return;
        }

        // Damage in here only matters to the next file, which will run into it again.
        let _ = io::copy(&mut progress.follow(self.block.take(self.left)), &mut io::sink());
    }

    fn verify(&mut self) -> io::Result<()> {
        let Some(expected) = self.checksum else {
            return Ok(());
        };

        self.is_verified = self.hasher.clone().finalize() == expected;

        if !self.is_verified {
            return Err(io::Error::other(damaged()));
        }

        Ok(())
    }
}

impl Read for FileData<'_, '_, '_, '_> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            self.verify()?;

            return Ok(0);
        }

        let wanted = usize::try_from(self.left).map_or(space.len(), |left| left.min(space.len()));
        let read = self.block.read(&mut space[..wanted])?;
        self.hasher.update(&space[..read]);
        self.left -= read as u64;

        Ok(read)
    }
}
