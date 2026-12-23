//! AES the way WinZip and 7-Zip use it for the data of an entry. The salt and two bytes to check
//! the password with stand before the data, and a seal stands after it.

use std::io::{self, ErrorKind, Read, Take};

use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256, Block};
use pbkdf2::hmac::{Hmac, Mac};
use sha1::Sha1;

use crate::error::{Error, Result};

use super::key_derivation::derive_keys;

/// For AES-256, the only kind that is written here.
const SALT_SIZE: usize = 16;
const KEY_BYTES_PER_SALT_BYTE: usize = 2;
const PASSWORD_CHECK_SIZE: usize = 2;
const SEAL_SIZE: usize = 10;

const BLOCKS_AT_ONCE: usize = 128;

type PasswordCheck = [u8; PASSWORD_CHECK_SIZE];
type Seal = [u8; SEAL_SIZE];

/// What is made of a password and a salt.
struct Keys {
    key_stream: KeyStream,
    sealer: Sealer,
    /// Tells a reader early that a password is wrong.
    password_check: PasswordCheck,
}

impl Keys {
    /// The size of the salt tells which kind of AES it is for.
    fn derive(password: &str, salt: &[u8]) -> Self {
        let key_size = salt.len() * KEY_BYTES_PER_SALT_BYTE;
        let mut keys = vec![0; 2 * key_size + PASSWORD_CHECK_SIZE];
        derive_keys(password, salt, &mut keys);
        let (cipher_key, keys) = keys.split_at(key_size);
        let (seal_key, password_check) = keys.split_at(key_size);

        Self {
            key_stream: KeyStream::new(cipher_key),
            sealer: Sealer(Hmac::new_from_slice(seal_key).expect("a key may have any size")),
            password_check: password_check.try_into().expect("the check is what the keys leave"),
        }
    }
}

/// Makes the seal from the encrypted data. It proves that nobody changed that.
#[derive(Clone)]
struct Sealer(Hmac<Sha1>);

impl Sealer {
    fn add(&mut self, encrypted: &[u8]) {
        self.0.update(encrypted);
    }

    fn seal(self) -> Seal {
        *self.0.finalize().into_bytes().first_chunk().expect("a seal is a part of a checksum")
    }
}

enum Cipher {
    Aes128(Aes128),
    Aes192(Aes192),
    Aes256(Aes256),
}

impl Cipher {
    /// Each kind of AES only takes a key of its own size.
    fn new(key: &[u8]) -> Self {
        Aes256::new_from_slice(key)
            .map(Self::Aes256)
            .or_else(|_| Aes192::new_from_slice(key).map(Self::Aes192))
            .or_else(|_| Aes128::new_from_slice(key).map(Self::Aes128))
            .expect("the key has one of the sizes of AES")
    }

    fn encrypt(&self, blocks: &mut [Block]) {
        match self {
            Self::Aes128(cipher) => cipher.encrypt_blocks(blocks),
            Self::Aes192(cipher) => cipher.encrypt_blocks(blocks),
            Self::Aes256(cipher) => cipher.encrypt_blocks(blocks),
        }
    }
}

/// Bytes that are mixed with the data, once to encrypt it and once more to decrypt it.
struct KeyStream {
    cipher: Cipher,
    blocks_used: u128,
    ready: [Block; BLOCKS_AT_ONCE],
    ready_used: usize,
}

impl KeyStream {
    fn new(key: &[u8]) -> Self {
        Self {
            cipher: Cipher::new(key),
            blocks_used: 0,
            ready: [Block::default(); BLOCKS_AT_ONCE],
            ready_used: size_of::<[Block; BLOCKS_AT_ONCE]>(),
        }
    }

    /// Takes the next part of the data, which may have any length.
    fn mix_with(&mut self, data: &mut [u8]) {
        let mut rest = data;
        while !rest.is_empty() {
            let unused = self.unused();
            let count = rest.len().min(unused.len());
            let (part, after) = rest.split_at_mut(count);
            part.iter_mut().zip(unused).for_each(|(byte, key)| *byte ^= key);
            self.ready_used += count;
            rest = after;
        }
    }

    fn unused(&mut self) -> &[u8] {
        if self.ready_used == size_of_val(&self.ready) {
            self.renew();
        }

        &Array::slice_as_flattened(&self.ready)[self.ready_used..]
    }

    fn renew(&mut self) {
        for block in &mut self.ready {
            self.blocks_used += 1;
            *block = self.blocks_used.to_le_bytes().into();
        }

        self.cipher.encrypt(&mut self.ready);
        self.ready_used = 0;
    }
}

/// Encrypts the data of one entry.
pub(super) struct Encryption {
    salt: [u8; SALT_SIZE],
    keys: Keys,
}

impl Encryption {
    pub fn new(password: &str) -> Result<Self> {
        let mut salt = [0; SALT_SIZE];
        getrandom::fill(&mut salt).map_err(|error| io::Error::other(error.to_string()))?;

        Ok(Self { salt, keys: Keys::derive(password, &salt) })
    }

    /// What stands before the data.
    pub fn start(&self) -> Vec<u8> {
        [&self.salt[..], &self.keys.password_check].concat()
    }

    /// Encrypts the next part of the data, which may have any length.
    pub fn encrypt(&mut self, data: &mut [u8]) {
        self.keys.key_stream.mix_with(data);
        self.keys.sealer.add(data);
    }

    /// What stands after the data.
    pub fn end(self) -> Vec<u8> {
        self.keys.sealer.seal().to_vec()
    }
}

/// Decrypts the data of one entry while it is read. If somebody changed it, it ends with an error.
pub(super) struct Decrypted<R> {
    encrypted: Take<R>,
    keys: Keys,
    /// The size of the data that is still to come.
    left: u64,
    is_genuine: bool,
}

impl<R: Read> Decrypted<R> {
    /// Takes all that the archive has for the entry.
    pub fn new(encrypted: Take<R>, salt_size: usize, password: &str) -> Result<Self> {
        let mut encrypted = encrypted;
        let mut salt = vec![0; salt_size];
        let mut password_check = PasswordCheck::default();
        encrypted.read_exact(&mut salt)?;
        encrypted.read_exact(&mut password_check)?;

        let keys = Keys::derive(password, &salt);
        if keys.password_check != password_check {
            return Err(Error::WrongPassword);
        }

        let left = encrypted.limit().checked_sub(SEAL_SIZE as u64);
        let left = left.ok_or_else(|| io::Error::from(ErrorKind::UnexpectedEof))?;

        Ok(Self { encrypted, keys, left, is_genuine: false })
    }

    fn check_seal(&mut self) -> io::Result<()> {
        let mut seal = Seal::default();
        self.encrypted.read_exact(&mut seal)?;
        self.is_genuine = seal == self.keys.sealer.clone().seal();

        if self.is_genuine { Ok(()) } else { Err(ErrorKind::InvalidData.into()) }
    }
}

impl<R: Read> Read for Decrypted<R> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 && !self.is_genuine {
            self.check_seal()?;
        }

        let most = self.left.min(space.len() as u64) as usize;

        let read = self.encrypted.read(&mut space[..most])?;
        if read == 0 && most > 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }

        let data = &mut space[..read];
        self.keys.sealer.add(data);
        self.keys.key_stream.mix_with(data);
        self.left -= read as u64;

        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_data::noise;

    const PASSWORD: &str = "correct horse";

    /// What an entry has in the archive, encrypted in parts of odd sizes.
    fn encrypted(data: &[u8]) -> Vec<u8> {
        let mut encryption = Encryption::new(PASSWORD).unwrap();
        let mut entry = encryption.start();

        for part in data.chunks(777) {
            let mut part = part.to_vec();
            encryption.encrypt(&mut part);
            entry.extend(part);
        }

        entry.extend(encryption.end());

        entry
    }

    fn decrypted(entry: &[u8]) -> Result<Decrypted<&[u8]>> {
        Decrypted::new(entry.take(entry.len() as u64), SALT_SIZE, PASSWORD)
    }

    fn read_in_steps(entry: &[u8], step: usize) -> io::Result<Vec<u8>> {
        let mut source = decrypted(entry).unwrap();
        let mut data = Vec::new();
        let mut space = vec![0; step];

        loop {
            match source.read(&mut space)? {
                0 => return Ok(data),
                read => data.extend(&space[..read]),
            }
        }
    }

    #[test]
    fn data_of_every_size_comes_back() {
        let data = noise(5000);
        for size in [0, 1, 15, 16, 17, 2047, 2048, 2049, data.len()] {
            let entry = encrypted(&data[..size]);

            for step in [1, 7, 16, 3000, 10_000] {
                assert_eq!(read_in_steps(&entry, step).unwrap(), &data[..size], "{size} bytes in steps of {step}");
            }
        }
    }

    #[test]
    fn a_change_anywhere_is_noticed() {
        let entry = encrypted(&noise(100));
        for place in 0..entry.len() {
            let mut changed = entry.clone();
            changed[place] ^= 1;

            let is_noticed = decrypted(&changed).is_err() || read_in_steps(&changed, 64).is_err();
            assert!(is_noticed, "byte {place} of {}", entry.len());
        }
    }

    #[test]
    fn a_missing_end_is_noticed() {
        let entry = encrypted(&noise(100));
        for length in 0..entry.len() {
            for listed_size in [length, entry.len()] {
                let opened = Decrypted::new(entry[..length].take(listed_size as u64), SALT_SIZE, PASSWORD);
                let read = opened.map(|mut source| source.read_to_end(&mut Vec::new()));

                assert!(!matches!(read, Ok(Ok(_))), "{length} bytes, listed as {listed_size}");
            }
        }
    }

    #[test]
    fn a_wrong_password_is_noticed_at_once() {
        let entry = encrypted(b"data");
        let opened = Decrypted::new(entry.take(entry.len() as u64), SALT_SIZE, "another one");

        assert!(matches!(opened.err(), Some(Error::WrongPassword)));
    }
}
