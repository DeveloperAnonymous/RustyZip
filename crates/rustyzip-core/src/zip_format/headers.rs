//! What a zip archive has around the data of its entries.

use std::time::SystemTime;

use chrono::Local;
use zip::DateTime;

use crate::error::{Error, Result};
use crate::source::SourceEntry;

const LOCAL_HEADER_MARK: u32 = 0x0403_4B50;
const DIRECTORY_HEADER_MARK: u32 = 0x0201_4B50;
const ZIP64_END_MARK: u32 = 0x0606_4B50;
const ZIP64_LOCATOR_MARK: u32 = 0x0706_4B50;
const END_MARK: u32 = 0x0605_4B50;

/// The versions of the zip format that brought a feature, times ten.
const BASIC_VERSION: u16 = 20;
const ZIP64_VERSION: u16 = 45;
const BZIP2_VERSION: u16 = 46;
const AES_VERSION: u16 = 51;
const NEWEST_VERSION: u16 = 63;

const ENCRYPTED_FLAG: u16 = 1;
const UTF8_FLAG: u16 = 1 << 11;

const ZIP64_FIELD: u16 = 1;
/// How long the first end record of a large archive is, without its mark and this size.
const ZIP64_END_SIZE: u64 = 44;

const AES_FIELD: u16 = 0x9901;
const AES_METHOD: u16 = 99;
/// The version without a checksum of the data, which would tell something about the data.
const AES_FIELD_VERSION: u16 = 2;
const AES_VENDOR: &[u8] = b"AE";
const AES_256: u8 = 3;

/// Packing and encryption make some files larger. Bzip2 is the worst, with 0.8 %.
const ROOM_TO_GROW: u64 = 64 << 20;

/// Read-only, hidden, system, folder and archive.
pub(super) const DOS_ATTRIBUTES: u32 = 0x37;

/// How the data of an entry is packed. The numbers are those of the zip format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub(super) enum Encoding {
    Stored = 0,
    Deflate = 8,
    Bzip2 = 12,
    Zstd = 93,
    Xz = 95,
}

impl Encoding {
    fn version_needed(self) -> u16 {
        match self {
            Self::Stored | Self::Deflate => BASIC_VERSION,
            Self::Bzip2 => BZIP2_VERSION,
            Self::Zstd | Self::Xz => NEWEST_VERSION,
        }
    }
}

/// What the headers say about the data of an entry.
#[derive(Debug, Clone, Copy)]
pub(super) struct Contents {
    pub encoding: Encoding,
    pub is_encrypted: bool,
    pub checksum: u32,
    pub size: u64,
    pub packed_size: u64,
}

impl Contents {
    const NONE: Self = Self { encoding: Encoding::Stored, is_encrypted: false, checksum: 0, size: 0, packed_size: 0 };

    /// Whether the packed size may turn out too large for a short number.
    fn may_be_large(&self) -> bool {
        !is_short(self.size + ROOM_TO_GROW)
    }

    fn version_needed(&self) -> u16 {
        let for_encryption = if self.is_encrypted { AES_VERSION } else { BASIC_VERSION };

        for_encryption.max(self.encoding.version_needed())
    }

    fn encryption_field(&self) -> Vec<u8> {
        if !self.is_encrypted {
            return Vec::new();
        }

        let encryption =
            Record::default().u16(AES_FIELD_VERSION).bytes(AES_VENDOR).bytes(&[AES_256]).u16(self.encoding as u16);

        extra_field(AES_FIELD, &encryption.0)
    }
}

/// An entry as its headers describe it.
#[derive(Debug)]
pub(super) struct Entry {
    name: String,
    modified: DateTime,
    attributes: u32,
    contents: Contents,
}

impl Entry {
    pub fn folder(source: &SourceEntry) -> Result<Self> {
        Self::new(source, format!("{}/", source.archive_path), Contents::NONE)
    }

    pub fn file(source: &SourceEntry, contents: Contents) -> Result<Self> {
        Self::new(source, source.archive_path.clone(), contents)
    }

    fn new(source: &SourceEntry, name: String, contents: Contents) -> Result<Self> {
        if name.len() > usize::from(u16::MAX) {
            return Err(Error::InvalidOption(format!("this name is too long for a zip archive: {name}")));
        }

        Ok(Self { name, modified: zip_time(source.modified), attributes: system::attributes(source), contents })
    }

    /// The header in front of the data. Its length does not depend on the packed size.
    pub fn local_header(&self) -> Vec<u8> {
        let Contents { size, packed_size, .. } = self.contents;
        let may_be_large = self.contents.may_be_large();
        let numbers = Numbers::new([size, packed_size], |number| !may_be_large && is_short(number));
        let extra = self.extra_fields(&numbers);

        Record::new(LOCAL_HEADER_MARK)
            .bytes(&self.shared_fields(&numbers, extra.len()))
            .bytes(self.name.as_bytes())
            .bytes(&extra)
            .0
    }

    /// The header in the directory, for an entry whose local header is at `start`.
    pub fn directory_header(&self, start: u64) -> Vec<u8> {
        let numbers = Numbers::new([self.contents.size, self.contents.packed_size, start], is_short);
        let extra = self.extra_fields(&numbers);
        let [_, _, start] = numbers.short;
        let (comment_length, volume, content_hint) = (0, 0, 0);

        Record::new(DIRECTORY_HEADER_MARK)
            .u16(system::MADE_BY)
            .bytes(&self.shared_fields(&numbers, extra.len()))
            .u16(comment_length)
            .u16(volume)
            .u16(content_hint)
            .u32(self.attributes)
            .u32(start)
            .bytes(self.name.as_bytes())
            .bytes(&extra)
            .0
    }

    fn extra_fields<const N: usize>(&self, numbers: &Numbers<N>) -> Vec<u8> {
        [numbers.zip64_field.clone(), self.contents.encryption_field()].concat()
    }

    fn shared_fields<const N: usize>(&self, numbers: &Numbers<N>, extra_length: usize) -> Vec<u8> {
        let Contents { encoding, is_encrypted, checksum, .. } = self.contents;
        let encryption_flag = if is_encrypted { ENCRYPTED_FLAG } else { 0 };
        let name_flag = if self.name.is_ascii() { 0 } else { UTF8_FLAG };

        Record::default()
            .u16(self.contents.version_needed().max(numbers.version_needed()))
            .u16(encryption_flag | name_flag)
            .u16(if is_encrypted { AES_METHOD } else { encoding as u16 })
            .u16(self.modified.timepart())
            .u16(self.modified.datepart())
            .u32(if is_encrypted { 0 } else { checksum })
            .u32(numbers.short[1])
            .u32(numbers.short[0])
            .u16(self.name.len() as u16)
            .u16(extra_length as u16)
            .0
    }
}

/// Zip stores local time from 1980 on; earlier times are clamped to its first instant.
fn zip_time(time: SystemTime) -> DateTime {
    let local = chrono::DateTime::<Local>::from(time).naive_local();

    DateTime::try_from(local).unwrap_or_default()
}

#[cfg(windows)]
mod system {
    use super::{DOS_ATTRIBUTES, NEWEST_VERSION, SourceEntry};

    pub const MADE_BY: u16 = (zip::System::Dos as u16) << 8 | NEWEST_VERSION;

    pub fn attributes(source: &SourceEntry) -> u32 {
        source.attributes & DOS_ATTRIBUTES
    }
}

#[cfg(unix)]
mod system {
    use super::{NEWEST_VERSION, SourceEntry};

    pub const MADE_BY: u16 = (zip::System::Unix as u16) << 8 | NEWEST_VERSION;

    const FOLDER: u32 = 0x10;

    pub fn attributes(source: &SourceEntry) -> u32 {
        let folder = if source.is_dir { FOLDER } else { 0 };

        source.mode << 16 | folder
    }
}

/// The directory that lists all entries of an archive.
#[derive(Debug, Clone, Copy)]
pub(super) struct Directory {
    pub entries: u64,
    pub start: u64,
    pub size: u64,
}

impl Directory {
    /// The records after the directory, by which a reader finds it.
    pub fn end(&self) -> Vec<u8> {
        let [size, start] = [self.size, self.start].map(shorten);
        let entries = self.entries.min(u64::from(u16::MAX)) as u16;
        let (volume, comment_length) = (0, 0);
        let end = Record::new(END_MARK)
            .u16(volume)
            .u16(volume)
            .u16(entries)
            .u16(entries)
            .u32(size)
            .u32(start)
            .u16(comment_length);

        [self.zip64_end(), end.0].concat()
    }

    fn zip64_end(&self) -> Vec<u8> {
        let is_small = self.entries < u64::from(u16::MAX) && is_short(self.size) && is_short(self.start);
        if is_small {
            return Vec::new();
        }

        let (volume, volumes) = (0, 1);

        Record::new(ZIP64_END_MARK)
            .u64(ZIP64_END_SIZE)
            .u16(system::MADE_BY)
            .u16(ZIP64_VERSION)
            .u32(volume)
            .u32(volume)
            .u64(self.entries)
            .u64(self.entries)
            .u64(self.size)
            .u64(self.start)
            .u32(ZIP64_LOCATOR_MARK)
            .u32(volume)
            .u64(self.start + self.size)
            .u32(volumes)
            .0
    }
}

/// Whether four bytes are enough for `number`. Their largest value is a mark that says no.
fn is_short(number: u64) -> bool {
    number < u64::from(u32::MAX)
}

fn shorten(number: u64) -> u32 {
    if is_short(number) { number as u32 } else { u32::MAX }
}

/// The numbers of a header, which has four bytes for each. Those that need more get a mark
/// there, and stand in an extra field.
struct Numbers<const N: usize> {
    short: [u32; N],
    zip64_field: Vec<u8>,
}

impl<const N: usize> Numbers<N> {
    fn new(numbers: [u64; N], is_short: impl Fn(u64) -> bool) -> Self {
        let long: Vec<u8> =
            numbers.into_iter().filter(|&number| !is_short(number)).flat_map(u64::to_le_bytes).collect();
        let zip64_field = if long.is_empty() { long } else { extra_field(ZIP64_FIELD, &long) };

        Self { short: numbers.map(|number| if is_short(number) { number as u32 } else { u32::MAX }), zip64_field }
    }

    fn version_needed(&self) -> u16 {
        if self.zip64_field.is_empty() { BASIC_VERSION } else { ZIP64_VERSION }
    }
}

fn extra_field(kind: u16, data: &[u8]) -> Vec<u8> {
    Record::default().u16(kind).u16(data.len() as u16).bytes(data).0
}

/// Collects numbers the way the format stores them, the lowest byte first.
#[derive(Default)]
struct Record(Vec<u8>);

impl Record {
    fn new(mark: u32) -> Self {
        Self::default().u32(mark)
    }

    fn u16(self, number: u16) -> Self {
        self.bytes(&number.to_le_bytes())
    }

    fn u32(self, number: u32) -> Self {
        self.bytes(&number.to_le_bytes())
    }

    fn u64(self, number: u64) -> Self {
        self.bytes(&number.to_le_bytes())
    }

    fn bytes(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);

        self
    }
}
