//! Deflate by libdeflate, which packs better than zlib in less time, but only what is in memory.

mod block_walk;
mod trial;
mod writer;

use libdeflater::{CompressionLvl, Compressor};

use crate::levels::deflate_level;
use crate::options::LEVEL_ULTRA;

use block_walk::BlockWalk;
use trial::Trial;

pub(crate) use writer::DeflateWriter;

/// Makes a stream that holds the data as it is.
const STORE_LEVEL: u32 = 0;

const PIECE_SIZE: usize = 4 << 20;
/// Matches cannot cross from one piece to the next, which costs up to 0.1 % of the size.
const PIECE_SIZE_AT_ULTRA: usize = 8 << 20;

/// How much is packed at once.
pub(crate) const fn piece_size(level: u8) -> usize {
    if level == LEVEL_ULTRA { PIECE_SIZE_AT_ULTRA } else { PIECE_SIZE }
}

/// Packs data into complete streams.
struct StreamCompressor(Compressor);

impl StreamCompressor {
    fn new(level: u32) -> Self {
        let level = CompressionLvl::new(level as i32).expect("libdeflate has levels 0 to 12");

        Self(Compressor::new(level))
    }

    fn pack(&mut self, data: &[u8]) -> Vec<u8> {
        let mut packed = vec![0; self.0.deflate_compress_bound(data.len())];
        let length = self.0.deflate_compress(data, &mut packed).expect("the bound leaves enough room");
        packed.truncate(length);

        packed
    }
}

/// Packs whole files, and pieces of files that together make one stream.
pub(crate) struct Deflater {
    best: StreamCompressor,
    store: StreamCompressor,
    trial: Option<Trial>,
    walk: BlockWalk,
}

impl Deflater {
    pub fn new(level: u8) -> Self {
        Self {
            best: StreamCompressor::new(deflate_level(level)),
            store: StreamCompressor::new(STORE_LEVEL),
            trial: Trial::for_level(level),
            walk: BlockWalk::new(),
        }
    }

    /// Packs a file, or gives `None` if that is not worth the time.
    pub fn pack_file(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        self.is_promising(data).then(|| self.best.pack(data))
    }

    /// Packs a piece of a file. The next piece goes on where this one ends.
    pub fn pack_piece(&mut self, data: &[u8]) -> Vec<u8> {
        let mut packed = self.pack_last_piece(data);
        self.walk.open_end(&mut packed);

        packed
    }

    pub fn pack_last_piece(&mut self, data: &[u8]) -> Vec<u8> {
        let compressor = if self.is_promising(data) { &mut self.best } else { &mut self.store };

        compressor.pack(data)
    }

    fn is_promising(&mut self, data: &[u8]) -> bool {
        self.trial.as_mut().is_none_or(|trial| trial.is_promising(data))
    }
}

#[cfg(test)]
mod tests {
    use super::Deflater;
    use crate::options::{LEVEL_MAXIMUM, LEVEL_NORMAL};
    use crate::test_data::noise;

    const NOISE_SIZE: usize = 1 << 20;

    #[test]
    fn noise_is_stored_below_maximum() {
        let noise = noise(NOISE_SIZE);
        let blocks_of_stored_data = NOISE_SIZE.div_ceil(usize::from(u16::MAX));
        let stored_size = NOISE_SIZE + 5 * blocks_of_stored_data;

        assert!(Deflater::new(LEVEL_NORMAL).pack_file(&noise).is_none());
        assert_eq!(Deflater::new(LEVEL_NORMAL).pack_last_piece(&noise).len(), stored_size);
        assert!(Deflater::new(LEVEL_MAXIMUM).pack_file(&noise).is_some());
    }
}
