use std::io::{self, Write};

use super::{Deflater, piece_size};

/// Packs what is written to it into one stream, piece by piece.
pub(crate) struct DeflateWriter {
    deflater: Deflater,
    piece_size: usize,
    /// What waits until there is enough for a piece.
    waiting: Vec<u8>,
    /// What is ready so far, for the caller to take.
    pub packed: Vec<u8>,
}

impl DeflateWriter {
    pub fn new(level: u8) -> Self {
        Self { deflater: Deflater::new(level), piece_size: piece_size(level), waiting: Vec::new(), packed: Vec::new() }
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.packed.extend(self.deflater.pack_last_piece(&self.waiting));

        self.packed
    }
}

impl Write for DeflateWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.waiting.len() == self.piece_size {
            self.packed.extend(self.deflater.pack_piece(&self.waiting));
            self.waiting.clear();
        }

        let taken = data.len().min(self.piece_size - self.waiting.len());
        self.waiting.extend_from_slice(&data[..taken]);

        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use flate2::read::DeflateDecoder;

    use super::{DeflateWriter, piece_size};
    use crate::options::LEVEL_FASTEST;
    use crate::test_data::noise;

    #[test]
    fn pieces_make_one_stream() {
        let piece = piece_size(LEVEL_FASTEST);
        for size in [0, 1, piece - 1, piece, piece + 1, 2 * piece, 2 * piece + 7] {
            let data: Vec<u8> = noise(size).iter().map(|byte| byte % 9).collect();
            let mut writer = DeflateWriter::new(LEVEL_FASTEST);
            data.chunks(300_000).for_each(|chunk| writer.write_all(chunk).unwrap());
            let packed = writer.finish();

            let mut unpacked = Vec::new();
            let mut decoder = DeflateDecoder::new(&packed[..]);
            decoder.read_to_end(&mut unpacked).unwrap();
            assert!(unpacked == data, "{size}");
            assert_eq!(decoder.total_in(), packed.len() as u64, "{size}");
        }
    }
}
