use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::positional::read_at;
use crate::progress::Progress;
use crate::volume::volume_paths;

const BUFFER_SIZE: usize = 256 * 1024;

#[derive(Debug)]
struct Volumes {
    paths: Vec<PathBuf>,
    starts: Vec<u64>,
    len: u64,
}

impl Volumes {
    fn at(&self, position: u64) -> usize {
        self.starts.partition_point(|&start| start <= position) - 1
    }

    fn end(&self, index: usize) -> u64 {
        self.starts.get(index + 1).copied().unwrap_or(self.len)
    }
}

#[derive(Debug)]
struct OpenVolume {
    index: usize,
    file: File,
}

/// Reads the volumes as one file, with one of them open at a time.
#[derive(Debug)]
struct VolumeReader {
    volumes: Arc<Volumes>,
    current: Option<OpenVolume>,
}

impl VolumeReader {
    fn read_at(&mut self, space: &mut [u8], position: u64) -> io::Result<usize> {
        let index = self.volumes.at(position);
        let start = self.volumes.starts[index];
        let left_in_volume = self.volumes.end(index) - position;
        let wanted = space.len().min(usize::try_from(left_in_volume).unwrap_or(usize::MAX));

        read_at(self.open(index)?, &mut space[..wanted], position - start)
    }

    fn open(&mut self, index: usize) -> io::Result<&File> {
        let volume = match self.current.take() {
            Some(open) if open.index == index => open,
            _ => OpenVolume { index, file: File::open(&self.volumes.paths[index])? },
        };

        Ok(&self.current.insert(volume).file)
    }
}

/// A read-only view of an archive, split or not, that fails once the job is cancelled. Clones
/// are independent and open the archive for themselves, because Windows lets only one thread
/// at a time read through the same handle.
#[derive(Debug)]
pub struct ArchiveSource<'a> {
    reader: VolumeReader,
    position: u64,
    buffer: Vec<u8>,
    buffer_start: u64,
    progress: &'a Progress,
}

impl<'a> ArchiveSource<'a> {
    pub fn open(path: &Path, progress: &'a Progress) -> io::Result<Self> {
        let paths = volume_paths(path);
        if paths.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the archive is incomplete, its first volume is missing",
            ));
        }

        let mut starts = Vec::with_capacity(paths.len());
        let mut len = 0;

        for volume in &paths {
            starts.push(len);
            len += fs::metadata(volume)?.len();
        }

        Ok(Self::at_start_of(Arc::new(Volumes { paths, starts, len }), progress))
    }

    fn at_start_of(volumes: Arc<Volumes>, progress: &'a Progress) -> Self {
        let reader = VolumeReader { volumes, current: None };

        Self { reader, position: 0, buffer: Vec::new(), buffer_start: 0, progress }
    }

    pub fn len(&self) -> u64 {
        self.reader.volumes.len
    }

    /// The job that reads the archive.
    pub fn progress(&self) -> &'a Progress {
        self.progress
    }

    /// What the buffer holds from the current position on.
    fn buffered(&self) -> &[u8] {
        let skipped = self.position.checked_sub(self.buffer_start).and_then(|skipped| usize::try_from(skipped).ok());

        skipped.and_then(|skipped| self.buffer.get(skipped..)).unwrap_or_default()
    }

    fn fill_buffer(&mut self) -> io::Result<()> {
        let mut buffer = mem::take(&mut self.buffer);
        buffer.resize(BUFFER_SIZE, 0);
        let read = self.reader.read_at(&mut buffer, self.position)?;
        buffer.truncate(read);
        self.buffer = buffer;
        self.buffer_start = self.position;

        Ok(())
    }
}

impl Clone for ArchiveSource<'_> {
    fn clone(&self) -> Self {
        let start = Self::at_start_of(self.reader.volumes.clone(), self.progress);

        Self { position: self.position, ..start }
    }
}

impl Read for ArchiveSource<'_> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        self.progress.check_cancelled()?;

        if self.position >= self.len() {
            return Ok(0);
        }

        let needs_data = self.buffered().is_empty();
        if needs_data && space.len() >= BUFFER_SIZE {
            let read = self.reader.read_at(space, self.position)?;
            self.position += read as u64;

            return Ok(read);
        }

        if needs_data {
            self.fill_buffer()?;
        }

        let buffered = self.buffered();
        let count = buffered.len().min(space.len());
        space[..count].copy_from_slice(&buffered[..count]);
        self.position += count as u64;

        Ok(count)
    }
}

impl Seek for ArchiveSource<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let target = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.len().checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        let Some(target) = target else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        };

        self.position = target;

        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    const DATA: &[u8] = b"The archive is split into volumes.";

    /// Splits [`DATA`] into volumes that end at `ends`, and gives the path of the first one.
    fn split(folder: &TempDir, ends: &[usize]) -> PathBuf {
        let mut start = 0;

        for (index, &end) in ends.iter().enumerate() {
            let volume = folder.path().join(format!("archive.7z.{:03}", index + 1));
            fs::write(volume, &DATA[start..end]).unwrap();
            start = end;
        }

        folder.path().join("archive.7z.001")
    }

    fn read_from(source: &mut ArchiveSource, position: u64, len: usize) -> Vec<u8> {
        source.seek(SeekFrom::Start(position)).unwrap();
        let mut data = vec![0; len];
        source.read_exact(&mut data).unwrap();

        data
    }

    #[test]
    fn volumes_are_read_as_one_file() {
        let folder = TempDir::new().unwrap();
        let path = split(&folder, &[5, 6, 20, DATA.len()]);
        let progress = Progress::default();
        let mut source = ArchiveSource::open(&path, &progress).unwrap();
        let mut data = Vec::new();
        source.read_to_end(&mut data).unwrap();

        assert_eq!(source.len(), DATA.len() as u64);
        assert_eq!(data, DATA);

        for start in [30, 4, 5, 19, 0] {
            assert_eq!(read_from(&mut source, start as u64, 4), &DATA[start..start + 4]);
        }
    }

    #[test]
    fn nothing_is_read_without_the_first_volume() {
        let folder = TempDir::new().unwrap();
        let first = split(&folder, &[10, DATA.len()]);
        fs::remove_file(&first).unwrap();
        let progress = Progress::default();
        let result = ArchiveSource::open(&first.with_extension("002"), &progress);

        assert_eq!(result.unwrap_err().to_string(), "the archive is incomplete, its first volume is missing");
    }

    #[test]
    fn seeks_inside_the_buffer_read_nothing_again() {
        let folder = TempDir::new().unwrap();
        let path = split(&folder, &[DATA.len()]);
        let progress = Progress::default();
        let mut source = ArchiveSource::open(&path, &progress).unwrap();
        read_from(&mut source, 0, 1);
        fs::write(&path, vec![b'x'; DATA.len()]).unwrap();

        assert_eq!(read_from(&mut source, 20, 5), &DATA[20..25]);
        assert_eq!(read_from(&mut source, 3, 5), &DATA[3..8]);
        assert_eq!(read_from(&mut source.clone(), 3, 5), b"xxxxx");
    }

    #[test]
    fn clones_go_on_from_the_same_place_on_their_own() {
        let folder = TempDir::new().unwrap();
        let path = split(&folder, &[10, DATA.len()]);
        let progress = Progress::default();
        let mut source = ArchiveSource::open(&path, &progress).unwrap();
        read_from(&mut source, 8, 4);
        let mut copy = source.clone();
        read_from(&mut source, 0, 4);
        let mut rest = Vec::new();
        copy.read_to_end(&mut rest).unwrap();

        assert_eq!(rest, &DATA[12..]);
        assert_eq!(source.stream_position().unwrap(), 4);
    }

    #[test]
    fn a_cancelled_job_cannot_read_on() {
        let folder = TempDir::new().unwrap();
        let path = split(&folder, &[DATA.len()]);
        let progress = Progress::default();
        let mut source = ArchiveSource::open(&path, &progress).unwrap();
        read_from(&mut source, 0, 1);
        progress.cancel();

        assert!(source.read(&mut [0]).is_err());
    }
}
