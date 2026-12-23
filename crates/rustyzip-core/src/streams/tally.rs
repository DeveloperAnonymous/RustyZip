use std::sync::Mutex;

use crate::progress::Progress;

use super::read_ahead::Chunk;

/// Follows an encoder. It works on a stream that has more in it than files, such as the headers
/// of a tar, but the user is told how far the job is in the files.
#[derive(Debug)]
pub(crate) struct Tally<'p> {
    pub progress: &'p Progress,
    counts: Mutex<Counts>,
}

#[derive(Debug, Default)]
struct Counts {
    taken: Amount,
    encoded: Amount,
    packed: Amount,
}

/// A number of bytes of the stream, and how many of them come from files.
#[derive(Debug, Default, Clone, Copy)]
struct Amount {
    stream_bytes: u64,
    file_bytes: u64,
}

impl Amount {
    /// Adds a part of what was taken, and returns how many bytes from files are in it. That is
    /// exact once everything taken was added.
    fn add_part(&mut self, stream_bytes: u64, taken: Amount) -> u64 {
        self.stream_bytes += stream_bytes;
        let share = self.stream_bytes as f64 / taken.stream_bytes.max(1) as f64;
        let file_bytes = (taken.file_bytes as f64 * share) as u64;
        let more = file_bytes.saturating_sub(self.file_bytes);
        self.file_bytes += more;

        more
    }
}

impl<'p> Tally<'p> {
    pub fn new(progress: &'p Progress) -> Self {
        Self { progress, counts: Mutex::default() }
    }

    pub fn take(&self, chunk: &Chunk) {
        let mut counts = self.counts.lock().expect("tally lock poisoned");
        counts.taken.stream_bytes += chunk.bytes.len() as u64;
        counts.taken.file_bytes += chunk.file_bytes;
    }

    /// Notes that the encoder is done with `stream_bytes` more of the stream.
    pub fn add_encoded(&self, stream_bytes: u64) {
        let mut counts = self.counts.lock().expect("tally lock poisoned");
        let taken = counts.taken;
        self.progress.advance(counts.encoded.add_part(stream_bytes, taken));
    }

    /// Notes that `stream_bytes` more of the stream are in the archive.
    pub fn add_packed(&self, stream_bytes: u64) {
        let mut counts = self.counts.lock().expect("tally lock poisoned");
        let taken = counts.taken;
        self.progress.add_packed(counts.packed.add_part(stream_bytes, taken));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_every_byte_of_the_files_and_no_other() {
        let progress = Progress::default();
        let tally = Tally::new(&progress);

        for (stream_bytes, file_bytes) in [(512, 0), (1536, 1001), (1024, 0)] {
            tally.take(&Chunk { bytes: vec![0; stream_bytes], file_bytes });
        }

        for part in [1, 1000, 71, 2000] {
            tally.add_encoded(part);
            assert!(progress.done() <= 1001);
        }

        assert_eq!(progress.done(), 1001);
    }
}
