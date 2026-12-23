//! Data for the tests of the encoder and the decoders.

const KIB: usize = 1 << 10;

/// A small generator, so that every run tests the same data.
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;

        self.0 >> 16
    }

    pub fn below(&mut self, limit: usize) -> usize {
        self.next() as usize % limit
    }

    pub fn noise(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }

    pub fn words(&mut self, len: usize) -> Vec<u8> {
        let mut text = Vec::with_capacity(len + 16);
        while text.len() < len {
            text.extend(format!("{} ", self.next() % 5_000).bytes());
        }

        text.truncate(len);

        text
    }

    /// Text, noise, runs and copies of what came before, in random order and sizes.
    pub fn mixture(&mut self, len: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(len);
        while data.len() < len {
            let size = 1 + self.below(200 * KIB);
            match self.below(5) {
                0 => data.extend(self.words(size)),
                1 => data.extend(self.noise(size)),
                2 => data.extend(vec![self.next() as u8; size]),
                _ if data.is_empty() => {}
                _ => {
                    let start = self.below(data.len());
                    let end = data.len().min(start + size);
                    data.extend_from_within(start..end);
                }
            }
        }

        data.truncate(len);

        data
    }
}
