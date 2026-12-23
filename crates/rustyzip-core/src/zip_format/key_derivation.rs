//! PBKDF2 with SHA-1, which makes the keys of an encrypted entry from the password. That takes
//! thousands of hashes for every entry, which is most of the work for an archive of small files.

use pbkdf2::pbkdf2_hmac;
use sha1::Sha1;

const ROUNDS: u32 = 1000;

/// Fills `keys`, which are at most those of AES-256.
pub(super) fn derive_keys(password: &str, salt: &[u8], keys: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("sha") && is_x86_feature_detected!("sse4.1") {
        // SAFETY: the processor has the instructions that this needs.
        return unsafe { side_by_side::derive_keys(password.as_bytes(), salt, keys) };
    }

    pbkdf2_hmac::<Sha1>(password.as_bytes(), salt, ROUNDS, keys);
}

/// The keys are made in parts that do not depend on each other. A processor would often wait for its
/// own results while it makes one part, so it makes four of them at a time, which takes half as long.
#[cfg(target_arch = "x86_64")]
mod side_by_side {
    use std::arch::x86_64::*;
    use std::array;
    use std::ops::Range;

    use pbkdf2::pbkdf2_hmac;
    use sha1::block_api::compress;
    use sha1::{Digest, Sha1};

    use super::ROUNDS;

    const PARTS: usize = 4;
    const WORD_SIZE: usize = 4;
    const WORDS_PER_HASH: usize = 5;
    const HASH_SIZE: usize = WORDS_PER_HASH * WORD_SIZE;
    const BLOCK_SIZE: usize = 64;

    const FIRST_STATE: Hash = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    /// What the key is mixed with before the data and before the hash of that.
    const INNER_PAD: u8 = 0x36;
    const OUTER_PAD: u8 = 0x5C;

    type Hash = [u32; WORDS_PER_HASH];
    type PerPart = [__m128i; PARTS];
    /// Sixteen words, the first ones highest.
    type Block = [PerPart; 4];

    #[target_feature(enable = "sha,sse4.1")]
    pub fn derive_keys(password: &[u8], salt: &[u8], keys: &mut [u8]) {
        assert!(keys.len() <= PARTS * HASH_SIZE);

        let [inner, outer] = [INNER_PAD, OUTER_PAD].map(|pad| Hashes::load([state_after_key(password, pad); PARTS]));
        let mut hashes = Hashes::load(first_round(password, salt));
        let mut mixed = hashes;

        for _ in 1..ROUNDS {
            hashes = outer.after(inner.after(hashes.as_block()).as_block());
            mixed.mix_with(&hashes);
        }

        let bytes = mixed.store().into_iter().flatten().flat_map(u32::to_be_bytes);
        keys.iter_mut().zip(bytes).for_each(|(key, byte)| *key = byte);
    }

    fn first_round(password: &[u8], salt: &[u8]) -> [Hash; PARTS] {
        let mut bytes = [0; PARTS * HASH_SIZE];
        pbkdf2_hmac::<Sha1>(password, salt, 1, &mut bytes);
        let word = |index: usize| u32::from_be_bytes(array::from_fn(|byte| bytes[index * WORD_SIZE + byte]));

        array::from_fn(|part| array::from_fn(|index| word(part * WORDS_PER_HASH + index)))
    }

    fn state_after_key(password: &[u8], pad: u8) -> Hash {
        let hash_of_long = Sha1::digest(password);
        let key = if password.len() > BLOCK_SIZE { &hash_of_long } else { password };
        let mut block = [pad; BLOCK_SIZE];
        block.iter_mut().zip(key).for_each(|(byte, key)| *byte ^= key);
        let mut state = FIRST_STATE;
        compress(&mut state, &[block]);

        state
    }

    /// The hash of every part. Its first four words are together, and the last one is the highest
    /// of the others, which are zero.
    #[derive(Clone, Copy)]
    struct Hashes {
        starts: PerPart,
        ends: PerPart,
    }

    impl Hashes {
        #[target_feature(enable = "sha,sse4.1")]
        fn load(hashes: [Hash; PARTS]) -> Self {
            let words = hashes.map(|hash| hash.map(|word| word as i32));

            Self {
                starts: words.map(|[first, second, third, fourth, _]| _mm_set_epi32(first, second, third, fourth)),
                ends: words.map(|[.., last]| _mm_set_epi32(last, 0, 0, 0)),
            }
        }

        #[target_feature(enable = "sha,sse4.1")]
        fn store(&self) -> [Hash; PARTS] {
            array::from_fn(|part| {
                let (start, end) = (self.starts[part], self.ends[part]);
                let words = [
                    _mm_extract_epi32::<3>(start),
                    _mm_extract_epi32::<2>(start),
                    _mm_extract_epi32::<1>(start),
                    _mm_extract_epi32::<0>(start),
                    _mm_extract_epi32::<3>(end),
                ];

                words.map(|word| word as u32)
            })
        }

        /// The hashes as data that follows a block with the key: the hash, a bit that marks its
        /// end, and the number of all bits.
        #[target_feature(enable = "sha,sse4.1")]
        #[inline]
        fn as_block(&self) -> Block {
            const BITS: i32 = 8 * (BLOCK_SIZE + HASH_SIZE) as i32;

            let end_mark = _mm_set_epi32(0, i32::MIN, 0, 0);

            [
                self.starts,
                self.ends.map(|end| _mm_or_si128(end, end_mark)),
                [_mm_setzero_si128(); PARTS],
                [_mm_set_epi32(0, 0, 0, BITS); PARTS],
            ]
        }

        #[target_feature(enable = "sha,sse4.1")]
        #[inline]
        fn mix_with(&mut self, other: &Self) {
            for part in 0..PARTS {
                self.starts[part] = _mm_xor_si128(self.starts[part], other.starts[part]);
                self.ends[part] = _mm_xor_si128(self.ends[part], other.ends[part]);
            }
        }

        /// The hashes once `block` is hashed as well.
        #[target_feature(enable = "sha,sse4.1")]
        #[inline]
        fn after(&self, block: Block) -> Self {
            let first_state = array::from_fn(|part| {
                _mm_sha1rnds4_epu32::<0>(self.starts[part], _mm_add_epi32(self.ends[part], block[0][part]))
            });
            let mut hashing = Hashing { words: block, before: self.starts, state: first_state };
            hashing.run::<0>(1..5);
            hashing.run::<1>(5..10);
            hashing.run::<2>(10..15);
            hashing.run::<3>(15..20);

            Self {
                starts: array::from_fn(|part| _mm_add_epi32(self.starts[part], hashing.state[part])),
                ends: array::from_fn(|part| _mm_sha1nexte_epu32(hashing.before[part], self.ends[part])),
            }
        }
    }

    /// A block on its way through the 80 steps of SHA-1. They are taken four at a time, and every
    /// twenty of them use another function.
    struct Hashing {
        words: Block,
        /// The state before the last four steps, which the last word of the hash comes from.
        before: PerPart,
        state: PerPart,
    }

    impl Hashing {
        #[target_feature(enable = "sha,sse4.1")]
        #[inline]
        fn run<const FUNCTION: i32>(&mut self, steps: Range<usize>) {
            for step in steps {
                if step >= self.words.len() {
                    self.renew_words(step);
                }

                for part in 0..PARTS {
                    let words = _mm_sha1nexte_epu32(self.before[part], self.words[step % 4][part]);
                    self.before[part] = self.state[part];
                    self.state[part] = _mm_sha1rnds4_epu32::<FUNCTION>(self.state[part], words);
                }
            }
        }

        /// Replaces the oldest words by those that this step needs.
        #[target_feature(enable = "sha,sse4.1")]
        #[inline]
        fn renew_words(&mut self, step: usize) {
            let [oldest, second, third, latest] = array::from_fn(|age| self.words[(step + age) % 4]);
            self.words[step % 4] = array::from_fn(|part| {
                let mixed = _mm_xor_si128(_mm_sha1msg1_epu32(oldest[part], second[part]), third[part]);

                _mm_sha1msg2_epu32(mixed, latest[part])
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_those_of_the_plain_way() {
        const LARGEST_KEYS: usize = 66;

        for password_length in [0, 1, 13, 63, 64, 65, 200] {
            let password = "a long password, ".repeat(12)[..password_length].to_string();

            for (salt_size, keys_size) in [(8, 34), (12, 50), (16, LARGEST_KEYS), (16, 1)] {
                let salt = &b"some random salt"[..salt_size];
                let (mut keys, mut expected) = (vec![0; keys_size], vec![0; keys_size]);
                derive_keys(&password, salt, &mut keys);
                pbkdf2_hmac::<Sha1>(password.as_bytes(), salt, ROUNDS, &mut expected);

                assert_eq!(keys, expected, "{password_length} letters, {salt_size} bytes of salt");
            }
        }
    }
}
