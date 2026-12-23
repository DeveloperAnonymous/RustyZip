//! The header at the end of a 7z, which describes everything in the archive.

use super::recipe::{Folder, PackedFile, Step};
use crate::file_time::file_time;
use crate::source::SourceEntry;

mod id {
    pub const END: u8 = 0x00;
    pub const HEADER: u8 = 0x01;
    pub const MAIN_STREAMS: u8 = 0x04;
    pub const FILES: u8 = 0x05;
    pub const PACKED_STREAMS: u8 = 0x06;
    pub const UNPACKING: u8 = 0x07;
    pub const FILES_OF_FOLDERS: u8 = 0x08;
    pub const SIZES: u8 = 0x09;
    pub const CHECKSUMS: u8 = 0x0A;
    pub const FOLDERS: u8 = 0x0B;
    pub const UNPACKED_SIZES: u8 = 0x0C;
    pub const FILE_COUNTS: u8 = 0x0D;
    pub const WITHOUT_DATA: u8 = 0x0E;
    pub const EMPTY_FILES: u8 = 0x0F;
    pub const NAMES: u8 = 0x11;
    pub const MODIFIED_TIMES: u8 = 0x14;
    pub const ATTRIBUTES: u8 = 0x15;
    pub const PACKED_HEADER: u8 = 0x17;
}

/// Follows a list that has a value for each entry.
const ALL_DEFINED: u8 = 1;
/// The list is right here, not in a stream of its own.
const INLINE: u8 = 0;

const HAS_PROPERTIES: u8 = 0x20;
const HAS_MANY_STREAMS: u8 = 0x10;

/// Describes `folders`, whose files are among `sources`, and `without_data`, the folders and
/// empty files.
pub(crate) fn encode_header(sources: &[SourceEntry], folders: &[Folder], without_data: &[usize]) -> Vec<u8> {
    let mut header = Header::default();
    header.byte(id::HEADER);

    if !folders.is_empty() {
        header.byte(id::MAIN_STREAMS);
        header.streams(0, folders);
        header.files_of_folders(folders);
        header.byte(id::END);
    }

    let with_data = folders.iter().flat_map(|folder| &folder.files).map(|file| file.source);
    let entries: Vec<&SourceEntry> =
        without_data.iter().copied().chain(with_data).map(|source| &sources[source]).collect();
    header.files(&entries, without_data.len());
    header.byte(id::END);

    header.0
}

/// Describes a header that is itself packed, as the only file of `folder`, whose packed data
/// starts `position` bytes after the start of all packed data.
pub(crate) fn encode_packed_header(position: u64, folder: &Folder) -> Vec<u8> {
    let mut header = Header::default();
    header.byte(id::PACKED_HEADER);
    header.streams_with_checksums(position, std::slice::from_ref(folder));
    header.byte(id::END);

    header.0
}

#[derive(Default)]
struct Header(Vec<u8>);

impl Header {
    fn byte(&mut self, value: u8) {
        self.0.push(value);
    }

    /// The first byte starts with a one bit for each byte that follows it. Whatever room is left
    /// in it holds the highest bits of the number.
    fn number(&mut self, value: u64) {
        let mut marker = 0x80;
        let mut first = 0;

        for followers in 0..8 {
            if value < 1 << (7 * (followers + 1)) {
                self.byte(first | (value >> (8 * followers)) as u8);
                self.0.extend(&value.to_le_bytes()[..followers]);

                return;
            }

            first |= marker;
            marker >>= 1;
        }

        self.byte(first);
        self.0.extend(value.to_le_bytes());
    }

    fn numbers(&mut self, values: impl Iterator<Item = u64>) {
        values.for_each(|value| self.number(value));
    }

    fn checksums<'f>(&mut self, files: impl Iterator<Item = &'f PackedFile>) {
        self.byte(id::CHECKSUMS);
        self.byte(ALL_DEFINED);
        files.for_each(|file| self.0.extend(file.crc.to_le_bytes()));
    }

    fn streams(&mut self, position: u64, folders: &[Folder]) {
        self.packed_streams(position, folders);
        self.unpacking(folders);
        self.byte(id::END);
    }

    fn streams_with_checksums(&mut self, position: u64, folders: &[Folder]) {
        self.packed_streams(position, folders);
        self.unpacking(folders);
        self.checksums(folders.iter().flat_map(|folder| &folder.files));
        self.byte(id::END);
    }

    fn packed_streams(&mut self, position: u64, folders: &[Folder]) {
        let sizes = || folders.iter().flat_map(|folder| &folder.packed_sizes).copied();
        self.byte(id::PACKED_STREAMS);
        self.number(position);
        self.number(sizes().count() as u64);
        self.byte(id::SIZES);
        self.numbers(sizes());
        self.byte(id::END);
    }

    fn unpacking(&mut self, folders: &[Folder]) {
        self.byte(id::UNPACKING);
        self.byte(id::FOLDERS);
        self.number(folders.len() as u64);
        self.byte(INLINE);
        folders.iter().for_each(|folder| self.folder(folder));
        self.byte(id::UNPACKED_SIZES);
        self.numbers(folders.iter().flat_map(|folder| &folder.steps).map(|step| step.unpacked_size));
    }

    fn folder(&mut self, folder: &Folder) {
        self.number(folder.steps.len() as u64);
        folder.steps.iter().for_each(|step| self.step(step));

        for (input, step) in &folder.bonds {
            self.number(*input as u64);
            self.number(*step as u64);
        }

        if folder.packed_inputs.len() > 1 {
            self.numbers(folder.packed_inputs.iter().map(|input| *input as u64));
        }
    }

    fn step(&mut self, step: &Step) {
        let coder = &step.coder;
        let mut flags = coder.id.len() as u8;

        if !coder.properties.is_empty() {
            flags |= HAS_PROPERTIES;
        }

        if coder.inputs > 1 {
            flags |= HAS_MANY_STREAMS;
        }

        self.byte(flags);
        self.0.extend(coder.id);

        if coder.inputs > 1 {
            self.number(coder.inputs as u64);
            self.number(1);
        }

        if !coder.properties.is_empty() {
            self.number(coder.properties.len() as u64);
            self.0.extend(&coder.properties);
        }
    }

    fn files_of_folders(&mut self, folders: &[Folder]) {
        self.byte(id::FILES_OF_FOLDERS);
        self.byte(id::FILE_COUNTS);
        self.numbers(folders.iter().map(|folder| folder.files.len() as u64));
        self.byte(id::SIZES);
        let all_but_the_last = folders.iter().flat_map(|folder| &folder.files[..folder.files.len() - 1]);
        self.numbers(all_but_the_last.map(|file| file.size));
        self.checksums(folders.iter().flat_map(|folder| &folder.files));
        self.byte(id::END);
    }

    /// Describes `entries`, of which the first `without_data` are folders and empty files.
    fn files(&mut self, entries: &[&SourceEntry], without_data: usize) {
        self.byte(id::FILES);
        self.number(entries.len() as u64);

        if without_data > 0 {
            self.property(id::WITHOUT_DATA, &bits((0..entries.len()).map(|index| index < without_data)));
            self.property(id::EMPTY_FILES, &bits(entries[..without_data].iter().map(|entry| !entry.is_dir)));
        }

        let names = entries.iter().flat_map(|entry| entry.archive_path.encode_utf16().chain([0]));
        self.property(id::NAMES, &list([INLINE], names.flat_map(u16::to_le_bytes)));

        let times = entries.iter().flat_map(|entry| file_time(entry.modified).to_le_bytes());
        self.property(id::MODIFIED_TIMES, &list([ALL_DEFINED, INLINE], times));

        let attributes = entries.iter().flat_map(|entry| attributes(entry).to_le_bytes());
        self.property(id::ATTRIBUTES, &list([ALL_DEFINED, INLINE], attributes));
        self.byte(id::END);
    }

    fn property(&mut self, id: u8, value: &[u8]) {
        self.byte(id);
        self.number(value.len() as u64);
        self.0.extend(value);
    }
}

fn list<const N: usize>(start: [u8; N], values: impl Iterator<Item = u8>) -> Vec<u8> {
    start.into_iter().chain(values).collect()
}

/// One bit per flag, the first one highest.
fn bits(flags: impl Iterator<Item = bool>) -> Vec<u8> {
    let mut bytes = Vec::new();

    for (index, flag) in flags.enumerate() {
        if index % 8 == 0 {
            bytes.push(0);
        }

        if let Some(last) = bytes.last_mut() {
            *last |= u8::from(flag) << (7 - index % 8);
        }
    }

    bytes
}

/// Read-only, hidden, system, folder and archive. The others say how a file is stored on this
/// disk, or mean something else in an archive.
#[cfg(windows)]
const KEPT_ATTRIBUTES: u32 = 0x37;

#[cfg(windows)]
fn attributes(entry: &SourceEntry) -> u32 {
    entry.attributes & KEPT_ATTRIBUTES
}

#[cfg(unix)]
fn attributes(entry: &SourceEntry) -> u32 {
    const READ_ONLY: u32 = 0x01;
    const FOLDER: u32 = 0x10;
    const ARCHIVE: u32 = 0x20;
    const HAS_UNIX_MODE: u32 = 0x8000;
    const UNIX_MODE_SHIFT: u32 = 16;
    const WRITABLE_BY_ANYONE: u32 = 0o222;

    let kind = if entry.is_dir { FOLDER } else { ARCHIVE };
    let read_only = if entry.mode & WRITABLE_BY_ANYONE == 0 { READ_ONLY } else { 0 };

    kind | read_only | HAS_UNIX_MODE | entry.mode << UNIX_MODE_SHIFT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(value: u64) -> Vec<u8> {
        let mut header = Header::default();
        header.number(value);

        header.0
    }

    #[test]
    fn numbers_take_as_few_bytes_as_they_can() {
        assert_eq!(number(0), [0]);
        assert_eq!(number(0x7F), [0x7F]);
        assert_eq!(number(0x80), [0x80, 0x80]);
        assert_eq!(number(0x3FFF), [0xBF, 0xFF]);
        assert_eq!(number(0x4000), [0xC0, 0x00, 0x40]);
        assert_eq!(number((1 << 56) - 1), [0xFE, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(number(1 << 56), [0xFF, 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(number(u64::MAX), [0xFF; 9]);
    }

    #[test]
    fn flags_start_at_the_highest_bit() {
        let flags = [true, false, true, false, false, false, false, true, true];

        assert_eq!(bits(flags.into_iter()), [0b1010_0001, 0b1000_0000]);
    }
}
