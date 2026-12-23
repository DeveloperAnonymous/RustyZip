//! Takes the encryption off packed data, wherever somebody starts to read it.

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::sync::Mutex;

use aes::Aes256;
use aes::cipher::{BlockModeDecrypt, KeyIvInit, array::Array};
use sevenz_rust2::Password;

use crate::sevenzip::encryption::{BLOCK_SIZE, Block, Key, KeySource, parse_properties};

const LARGEST_READ: usize = 64 << 10;

/// The keys for one password. Deriving them is slow on purpose, but an archive hardly ever has
/// more than one.
pub(super) struct Keys {
    password: Password,
    latest: Mutex<Option<(KeySource, Key)>>,
}

impl Keys {
    pub fn new(password: Password) -> Self {
        Self { password, latest: Mutex::new(None) }
    }

    pub fn has_password(&self) -> bool {
        !self.password.is_empty()
    }

    /// How to decrypt a stream whose coder has these `properties`. `None` if they make no sense.
    pub fn decryption(&self, properties: &[u8]) -> Option<Decryption> {
        let (source, vector) = parse_properties(properties)?;
        let mut latest = self.latest.lock().expect("key lock poisoned");
        let key = match &*latest {
            Some((known, key)) if *known == source => *key,
            _ => source.derive(self.password.as_slice()),
        };
        *latest = Some((source, key));

        Some(Decryption { key, vector })
    }
}

#[derive(Clone)]
pub(super) struct Decryption {
    key: Key,
    /// Stands in for the block before the first one.
    vector: Block,
}

/// Where a stream of packed data is in the archive.
#[derive(Clone)]
pub(super) struct PackedStream {
    pub place: Range<u64>,
    pub decryption: Option<Decryption>,
}

impl PackedStream {
    /// The packed data in `archive`, which can only be read after it is told where to start.
    pub fn open<S: Read + Seek>(&self, archive: S) -> PackedData<S> {
        match &self.decryption {
            Some(decryption) => PackedData::Encrypted(Decrypted::new(archive, self.place.clone(), decryption.clone())),
            None => PackedData::Plain(archive),
        }
    }
}

pub(super) enum PackedData<S> {
    Plain(S),
    Encrypted(Decrypted<S>),
}

impl<S: Read + Seek> PackedData<S> {
    /// Goes on reading from `position` in the archive.
    pub fn go_to(&mut self, position: u64) -> io::Result<()> {
        match self {
            PackedData::Plain(archive) => archive.seek(SeekFrom::Start(position)).map(drop),
            PackedData::Encrypted(decrypted) => {
                decrypted.position = position;
                Ok(())
            }
        }
    }
}

impl<S: Read + Seek> Read for PackedData<S> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        match self {
            PackedData::Plain(archive) => archive.read(space),
            PackedData::Encrypted(decrypted) => decrypted.read(space),
        }
    }
}

/// An encrypted stream in `archive`, whose blocks each depend on the one before them.
pub(super) struct Decrypted<S> {
    archive: S,
    place: Range<u64>,
    decryption: Decryption,
    position: u64,
    buffer: Vec<u8>,
    buffer_start: u64,
}

impl<S: Read + Seek> Decrypted<S> {
    fn new(archive: S, place: Range<u64>, decryption: Decryption) -> Self {
        Self { archive, position: place.start, decryption, buffer: Vec::new(), buffer_start: place.start, place }
    }

    /// What the buffer holds from the current position on.
    fn buffered(&self) -> &[u8] {
        let skipped = self.position.checked_sub(self.buffer_start).and_then(|skipped| usize::try_from(skipped).ok());

        skipped.and_then(|skipped| self.buffer.get(skipped..)).unwrap_or_default()
    }

    /// Decrypts the blocks with the next `wanted` bytes, or as many of them as there are.
    fn decrypt_more(&mut self, wanted: usize) -> io::Result<()> {
        let behind_start = (self.position - self.place.start) % BLOCK_SIZE as u64;
        let first = self.position - behind_start;
        let left = self.place.end.saturating_sub(first) / BLOCK_SIZE as u64 * BLOCK_SIZE as u64;
        let needed = (behind_start as usize + wanted.min(LARGEST_READ)).next_multiple_of(BLOCK_SIZE);
        self.buffer.resize(left.min(needed as u64) as usize, 0);
        self.buffer_start = first;
        let vector = self.block_before(first)?;
        self.archive.read_exact(&mut self.buffer)?;

        let (blocks, _) = Array::slice_as_chunks_mut(&mut self.buffer);
        cbc::Decryptor::<Aes256>::new(&self.decryption.key.into(), &vector.into()).decrypt_blocks(blocks);

        Ok(())
    }

    /// The encrypted block before `position`, where the archive is read from next.
    fn block_before(&mut self, position: u64) -> io::Result<Block> {
        let mut block = self.decryption.vector;

        if position == self.place.start {
            self.archive.seek(SeekFrom::Start(position))?;

            return Ok(block);
        }

        self.archive.seek(SeekFrom::Start(position - BLOCK_SIZE as u64))?;
        self.archive.read_exact(&mut block)?;

        Ok(block)
    }
}

impl<S: Read + Seek> Read for Decrypted<S> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        if self.buffered().is_empty() {
            self.decrypt_more(space.len())?;
        }

        let buffered = self.buffered();
        let count = buffered.len().min(space.len());
        space[..count].copy_from_slice(&buffered[..count]);
        self.position += count as u64;

        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::sevenzip::encryption::ArchiveKey;

    const PASSWORD: &str = "correct horse";
    const START: usize = 100;

    /// An archive with `data` encrypted somewhere in it.
    fn encrypt(data: &[u8]) -> (Vec<u8>, PackedStream) {
        let mut encryptor = ArchiveKey::new(PASSWORD).unwrap().encryptor().unwrap();
        let encrypted = encryptor.encrypt(data);
        let (end, coder) = encryptor.finish();
        let archive = [vec![0xAA; START], encrypted, end, vec![0xBB; 40]].concat();
        let place = START as u64..archive.len() as u64 - 40;
        let decryption = Keys::new(Password::from(PASSWORD)).decryption(&coder.properties);

        (archive, PackedStream { place, decryption: Some(decryption.unwrap()) })
    }

    #[test]
    fn data_is_decrypted_from_any_position() {
        let data: Vec<u8> = (0..200_000u32).flat_map(|number| (number / 3).to_le_bytes()).collect();
        let (archive, stream) = encrypt(&data);
        let mut decrypted = stream.open(Cursor::new(&archive));

        for (position, length) in [(0, 1), (1, 40), (15, 1), (16, 100_000), (799_990, 10), (5, 700_000), (0, 800_000)] {
            decrypted.go_to((START + position) as u64).unwrap();
            let mut part = vec![0; length];
            decrypted.read_exact(&mut part).unwrap();
            assert!(part == data[position..][..length], "wrong data at {position}");
        }
    }

    #[test]
    fn only_zeros_follow_the_data_up_to_the_end_of_its_block() {
        let (archive, stream) = encrypt(b"twenty bytes of text");
        let mut decrypted = Vec::new();
        stream.open(Cursor::new(&archive)).read_to_end(&mut decrypted).unwrap();

        assert_eq!(decrypted, b"twenty bytes of text\0\0\0\0\0\0\0\0\0\0\0\0");
    }

    #[test]
    fn a_stream_that_is_cut_off_ends_with_its_last_whole_block() {
        let (archive, stream) = encrypt(&[7; 100]);
        let cut_off = PackedStream { place: stream.place.start..stream.place.start + 40, ..stream };
        let mut decrypted = Vec::new();
        cut_off.open(Cursor::new(&archive)).read_to_end(&mut decrypted).unwrap();

        assert_eq!(decrypted, [7; 32]);
    }

    #[test]
    fn senseless_properties_are_refused() {
        let keys = Keys::new(Password::from(PASSWORD));
        let too_many_rounds = 60;

        for properties in [&[][..], &[0x80 | 19, 0xF0, 1, 2, 3], &[0x40 | 19, 0x0F, 1, 2, 3], &[too_many_rounds, 0]] {
            assert!(keys.decryption(properties).is_none(), "{properties:?}");
        }
    }

    /// What 7-Zip writes: no salt, and a starting value of eight bytes.
    #[test]
    fn missing_parts_of_the_properties_are_empty() {
        let (source, vector) = parse_properties(&[0x40 | 19, 0x07, 1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let (bare_source, bare_vector) = parse_properties(&[19]).unwrap();

        assert_eq!(vector, [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(bare_vector, [0; 16]);
        assert_eq!(source, bare_source);
    }
}
