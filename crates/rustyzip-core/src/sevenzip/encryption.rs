//! AES-256, as 7z uses it.

use std::io;

use aes::Aes256;
use aes::cipher::{BlockModeEncrypt, KeyIvInit, array::Array};
use sha2::{Digest, Sha256};

use super::recipe::Coder;

const CODER_ID: &[u8] = &[0x06, 0xF1, 0x07, 0x01];
/// The key takes `1 << 19` rounds of hashing, which slows down whoever tries passwords. 7-Zip
/// does as many.
const ROUNDS_EXPONENT: u8 = 19;
/// More than this only an archive asks for that is made to keep computers busy.
const LARGEST_ROUNDS_EXPONENT: u8 = 24;
const ROUNDS_EXPONENT_BITS: u8 = 0x3F;
const HAS_SALT: u8 = 0x80;
const HAS_VECTOR: u8 = 0x40;
/// Both sizes less one, in half a byte each.
const SIZES_OF_SALT_AND_VECTOR: u8 = 0xFF;

pub(super) const BLOCK_SIZE: usize = 16;
pub(super) type Block = [u8; BLOCK_SIZE];
pub(super) type Key = [u8; 32];

/// What a key is made of besides the password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct KeySource {
    salt: Vec<u8>,
    rounds_exponent: u8,
}

impl KeySource {
    /// Takes the `password` in UTF-16.
    pub fn derive(&self, password: &[u8]) -> Key {
        let mut hash = Sha256::new();

        for round in 0..1u64 << self.rounds_exponent {
            hash.update(&self.salt);
            hash.update(password);
            hash.update(round.to_le_bytes());
        }

        hash.finalize().into()
    }

    fn properties(&self, vector: Block) -> Vec<u8> {
        let start = [HAS_SALT | HAS_VECTOR | self.rounds_exponent, SIZES_OF_SALT_AND_VECTOR];

        [&start[..], &self.salt, &vector].concat()
    }
}

/// What the properties of a coder say about the key and the starting value of its stream. `None`
/// if they make no sense.
pub(super) fn parse_properties(properties: &[u8]) -> Option<(KeySource, Block)> {
    let (&first, rest) = properties.split_first()?;
    let (&sizes, rest) = rest.split_first().unwrap_or((&0, rest));
    let salt_size = usize::from(first & HAS_SALT != 0) + usize::from(sizes >> 4);
    let vector_size = usize::from(first & HAS_VECTOR != 0) + usize::from(sizes & 0x0F);
    let (salt, rest) = rest.split_at_checked(salt_size)?;
    let mut vector = Block::default();
    vector[..vector_size].copy_from_slice(rest.get(..vector_size)?);
    let source = KeySource { salt: salt.to_vec(), rounds_exponent: first & ROUNDS_EXPONENT_BITS };

    (source.rounds_exponent <= LARGEST_ROUNDS_EXPONENT).then_some((source, vector))
}

/// Encrypts all streams of an archive. Deriving it is slow on purpose, so there is only one.
pub(crate) struct ArchiveKey {
    key: Key,
    source: KeySource,
}

impl ArchiveKey {
    pub fn new(password: &str) -> io::Result<Self> {
        let source = KeySource { salt: random_block()?.to_vec(), rounds_exponent: ROUNDS_EXPONENT };
        let password: Vec<u8> = password.encode_utf16().flat_map(u16::to_le_bytes).collect();

        Ok(Self { key: source.derive(&password), source })
    }

    /// Starts a stream. Each has its own starting value, so equal data looks different.
    pub fn encryptor(&self) -> io::Result<Encryptor> {
        let vector = random_block()?;

        Ok(Encryptor {
            cipher: cbc::Encryptor::new(&self.key.into(), &vector.into()),
            incomplete: Vec::new(),
            coder: Coder::new(CODER_ID, self.source.properties(vector)),
        })
    }
}

fn random_block() -> io::Result<Block> {
    let mut block = Block::default();
    getrandom::fill(&mut block)?;

    Ok(block)
}

pub(crate) struct Encryptor {
    cipher: cbc::Encryptor<Aes256>,
    /// The last bytes, which do not fill a block yet.
    incomplete: Vec<u8>,
    coder: Coder,
}

impl Encryptor {
    /// Takes the next part of the stream, and gives back what is ready.
    pub fn encrypt(&mut self, data: &[u8]) -> Vec<u8> {
        let mut data = [std::mem::take(&mut self.incomplete).as_slice(), data].concat();
        let (blocks, rest) = Array::slice_as_chunks_mut(&mut data);
        self.cipher.encrypt_blocks(blocks);
        self.incomplete = rest.to_vec();
        data.truncate(data.len() - self.incomplete.len());

        data
    }

    /// The end of the stream, filled up with zeros, and how to decrypt it.
    pub fn finish(mut self) -> (Vec<u8>, Coder) {
        let missing = self.incomplete.len().next_multiple_of(BLOCK_SIZE) - self.incomplete.len();
        let end = self.encrypt(&vec![0; missing]);

        (end, self.coder)
    }
}
