use sha2::{Digest, Sha256};

use super::container::StreamFlags;

/// Which checksum follows the data of every block in a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChecksumKind {
    None,
    Crc32,
    Crc64,
    Sha256,
}

impl ChecksumKind {
    /// `None` for flags that no program uses so far.
    pub fn from_flags(flags: StreamFlags) -> Option<Self> {
        let kinds = [ChecksumKind::None, ChecksumKind::Crc32, ChecksumKind::Crc64, ChecksumKind::Sha256];

        kinds.into_iter().find(|kind| kind.flags() == flags)
    }

    pub fn flags(self) -> StreamFlags {
        match self {
            ChecksumKind::None => [0, 0],
            ChecksumKind::Crc32 => [0, 1],
            ChecksumKind::Crc64 => [0, 4],
            ChecksumKind::Sha256 => [0, 10],
        }
    }

    pub fn size(self) -> u64 {
        match self {
            ChecksumKind::None => 0,
            ChecksumKind::Crc32 => 4,
            ChecksumKind::Crc64 => 8,
            ChecksumKind::Sha256 => 32,
        }
    }
}

/// The checksum of the data so far.
pub(super) enum Checksum {
    None,
    Crc32(crc32fast::Hasher),
    Crc64(u64),
    Sha256(Sha256),
}

impl Checksum {
    pub fn new(kind: ChecksumKind) -> Self {
        match kind {
            ChecksumKind::None => Checksum::None,
            ChecksumKind::Crc32 => Checksum::Crc32(crc32fast::Hasher::new()),
            ChecksumKind::Crc64 => Checksum::Crc64(0),
            ChecksumKind::Sha256 => Checksum::Sha256(Sha256::new()),
        }
    }

    pub fn add(&mut self, data: &[u8]) {
        match self {
            Checksum::None => {}
            Checksum::Crc32(hasher) => hasher.update(data),
            Checksum::Crc64(checksum) => *checksum = crc64(data, *checksum),
            Checksum::Sha256(hasher) => hasher.update(data),
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        match self {
            Checksum::None => Vec::new(),
            Checksum::Crc32(hasher) => hasher.finalize().to_le_bytes().to_vec(),
            Checksum::Crc64(checksum) => checksum.to_le_bytes().to_vec(),
            Checksum::Sha256(hasher) => hasher.finalize().to_vec(),
        }
    }
}

pub(super) fn crc64(data: &[u8], before: u64) -> u64 {
    // SAFETY: the pointer and the length describe `data`.
    unsafe { liblzma_sys::lzma_crc64(data.as_ptr(), data.len(), before) }
}
