use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::positional::write_at;
use crate::progress::Progress;
use crate::volume::{FIRST_VOLUME, first_output_path, volume_path, volume_paths};

const BUFFER_SIZE: usize = 1 << 20;

/// An archive that is still being written. It has a name of its own next to the final one, so
/// that a job that fails leaves an older archive of that name alone.
#[derive(Debug)]
pub(crate) struct Draft<'a> {
    path: PathBuf,
    output: &'a Path,
    volume_size: Option<u64>,
}

impl<'a> Draft<'a> {
    pub fn new(output: &'a Path, volume_size: Option<u64>) -> Self {
        let mut path = output.as_os_str().to_owned();
        path.push(format!(".{}.part", std::process::id()));

        Self { path: PathBuf::from(path), output, volume_size }
    }

    pub fn create(&'a self, progress: &'a Progress) -> Result<VolumeWriter<'a>> {
        let mut writer = VolumeWriter::new(self, progress);
        writer.open_volume(0)?;

        Ok(writer)
    }

    /// Gives the archive its final name, in place of any older archive.
    pub fn publish(&self) -> Result<()> {
        let drafts = self.files();
        for (index, draft) in drafts.iter().enumerate() {
            let target = self.volume_of(self.output, index);
            fs::rename(draft, &target).map_err(|source| Error::Unpublished {
                draft: draft.clone(),
                output: target,
                source,
            })?;
        }

        for leftover in existing_outputs(self.output, self.volume_size).iter().skip(drafts.len()) {
            fs::remove_file(leftover).map_err(Error::at(leftover))?;
        }

        Ok(())
    }

    pub fn discard(&self) {
        for file in self.files() {
            let _ = fs::remove_file(file);
        }
    }

    fn files(&self) -> Vec<PathBuf> {
        existing_outputs(&self.path, self.volume_size)
    }

    /// The file for the volume with this index, counted from 0, of an archive called `base`.
    fn volume_of(&self, base: &Path, index: usize) -> PathBuf {
        match self.volume_size {
            Some(_) => volume_path(base, FIRST_VOLUME + index),
            None => base.to_path_buf(),
        }
    }

    /// An error that says which volume it is about, by the name that this was going to get.
    fn name_volume(&self, index: usize, source: io::Error) -> io::Error {
        io::Error::new(source.kind(), Error::at(&self.volume_of(self.output, index))(source))
    }
}

/// The file or volumes that an archive called `output` would replace.
pub(crate) fn existing_outputs(output: &Path, volume_size: Option<u64>) -> Vec<PathBuf> {
    match volume_size {
        Some(_) => volume_paths(&first_output_path(output, volume_size)),
        None if output.exists() => vec![output.to_path_buf()],
        None => Vec::new(),
    }
}

/// Writes an archive to one file, or across numbered volumes of a fixed size.
#[derive(Debug)]
pub(crate) struct VolumeWriter<'a> {
    draft: &'a Draft<'a>,
    /// The volume that was last written to, and its index.
    current: Option<(usize, File)>,
    volume_count: usize,
    /// Where the buffered bytes belong.
    buffer_start: u64,
    buffer: Vec<u8>,
    len: u64,
    progress: &'a Progress,
}

impl<'a> VolumeWriter<'a> {
    fn new(draft: &'a Draft, progress: &'a Progress) -> Self {
        let buffer = Vec::with_capacity(BUFFER_SIZE);

        Self { draft, current: None, volume_count: 0, buffer_start: 0, buffer, len: 0, progress }
    }

    fn open_volume(&mut self, index: usize) -> io::Result<&File> {
        let is_open = self.current.as_ref().is_some_and(|(current, _)| *current == index);
        if !is_open {
            let path = self.draft.volume_of(&self.draft.path, index);
            let is_new = index == self.volume_count;
            let file = OpenOptions::new()
                .write(true)
                .create_new(is_new)
                .open(path)
                .map_err(|error| self.draft.name_volume(index, error))?;
            self.volume_count += usize::from(is_new);
            self.current = Some((index, file));
        }

        let (_, file) = self.current.as_ref().expect("the volume was just opened");

        Ok(file)
    }

    fn position(&self) -> u64 {
        self.buffer_start + self.buffer.len() as u64
    }

    fn write_at(&mut self, position: u64, data: &[u8]) -> io::Result<()> {
        let volume_size = self.draft.volume_size.unwrap_or(u64::MAX);
        let mut position = position;

        let mut rest = data;
        while !rest.is_empty() {
            let index = (position / volume_size) as usize;
            let offset = position % volume_size;
            let room = (volume_size - offset).min(rest.len() as u64) as usize;
            let written = write_at(self.open_volume(index)?, &rest[..room], offset)
                .map_err(|error| self.draft.name_volume(index, error))?;
            position += written as u64;
            rest = &rest[written..];
        }

        self.len = self.len.max(position);
        self.progress.set_written(self.len);

        Ok(())
    }

    fn write_buffer(&mut self) -> io::Result<()> {
        let mut buffer = std::mem::take(&mut self.buffer);
        self.write_at(self.buffer_start, &buffer)?;
        self.buffer_start += buffer.len() as u64;
        buffer.clear();
        self.buffer = buffer;

        Ok(())
    }
}

impl Write for VolumeWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buffer.len() + data.len() > BUFFER_SIZE {
            self.write_buffer()?;
        }

        if data.len() < BUFFER_SIZE {
            self.buffer.extend_from_slice(data);
        } else {
            self.write_at(self.buffer_start, data)?;
            self.buffer_start += data.len() as u64;
        }

        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.write_buffer()
    }
}

impl Seek for VolumeWriter<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let end = self.len.max(self.position());
        let target = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position().checked_add_signed(delta),
            SeekFrom::End(delta) => end.checked_add_signed(delta),
        };
        let Some(target) = target else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        };

        if target != self.position() {
            self.write_buffer()?;
            self.buffer_start = target;
        }

        Ok(target)
    }
}
