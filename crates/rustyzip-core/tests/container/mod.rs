//! Builds 7z archives byte by byte, for contents that no archiver writes.
#![allow(dead_code)]

use std::io::Write;

use lzma_rust2::{Lzma2Options, Lzma2Writer};

const SIGNATURE_AND_VERSION: [u8; 8] = [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C, 0, 4];
/// The first byte of a number that is followed by all of its eight bytes.
const LONG_NUMBER: u8 = 0xFF;
const LARGEST_STORED_CHUNK: usize = 1 << 16;

pub const END: u8 = 0x00;
const HEADER: u8 = 0x01;
const MAIN_STREAMS: u8 = 0x04;
const FILES: u8 = 0x05;
const PACK_INFO: u8 = 0x06;
const UNPACK_INFO: u8 = 0x07;
const SUB_STREAMS: u8 = 0x08;
const SIZES: u8 = 0x09;
const CHECKSUMS: u8 = 0x0A;
const BLOCKS: u8 = 0x0B;
const UNPACKED_SIZES: u8 = 0x0C;
const FILES_PER_BLOCK: u8 = 0x0D;
const EMPTY_STREAMS: u8 = 0x0E;
const EMPTY_FILES: u8 = 0x0F;
const NAMES: u8 = 0x11;

const ALL_ARE_KNOWN: u8 = 1;
const IN_THIS_HEADER: u8 = 0;

/// How an archive names a method.
pub const STORED: &[u8] = &[0x01, 0x00];
pub const X86_FILTER: &[u8] = &[0x04, 0x03, 0x03, 0x01, 0x03];
pub const ARM_FILTER: &[u8] = &[0x04, 0x03, 0x03, 0x05, 0x01];
pub const ARM_THUMB_FILTER: &[u8] = &[0x04, 0x03, 0x03, 0x07, 0x01];
pub const ARM64_FILTER: &[u8] = &[0x01, 0x0A];
pub const IA64_FILTER: &[u8] = &[0x04, 0x03, 0x03, 0x04, 0x01];
pub const POWER_PC_FILTER: &[u8] = &[0x04, 0x03, 0x03, 0x02, 0x05];
pub const RISC_V_FILTER: &[u8] = &[0x01, 0x0B];
pub const SPARC_FILTER: &[u8] = &[0x04, 0x03, 0x03, 0x08, 0x05];
/// For sounds with two channels of two bytes.
pub const DELTA_FILTER: &[u8] = &[0x21, 0x03, 0x01, 0x03];

/// LZMA2 with the dictionary size that `property` stands for.
pub fn lzma2(property: u8) -> [u8; 4] {
    [0x21, 0x21, 0x01, property]
}

/// AES-256 with the `properties` that tell how to get the key.
pub fn encryption(properties: &[u8]) -> Vec<u8> {
    [&[0x24, 0x06, 0xF1, 0x07, 0x01, properties.len() as u8], properties].concat()
}

#[derive(Clone)]
pub struct File {
    pub name: String,
    pub data: Vec<u8>,
}

impl File {
    pub fn new(name: &str, data: impl Into<Vec<u8>>) -> Self {
        Self { name: name.to_string(), data: data.into() }
    }
}

/// What an archive says about a file.
pub struct Entry {
    pub name: String,
    pub size: usize,
    pub checksum: u32,
    /// Whether the file has a place in the block, as empty files usually do not.
    pub has_stream: bool,
}

impl From<&File> for Entry {
    fn from(file: &File) -> Self {
        Self {
            name: file.name.clone(),
            size: file.data.len(),
            checksum: crc32fast::hash(&file.data),
            has_stream: !file.data.is_empty(),
        }
    }
}

/// An archive with a single block, whose data is `packed` and should unpack to `files`. The
/// `methods` are those of unpacking, in their order.
pub fn archive(methods: &[&[u8]], packed: &[u8], files: &[File]) -> Vec<u8> {
    let entries: Vec<Entry> = files.iter().map(Entry::from).collect();

    archive_listing(methods, packed, &entries)
}

/// An archive with a single block that lists `entries`, whatever `packed` really holds.
pub fn archive_listing(methods: &[&[u8]], packed: &[u8], entries: &[Entry]) -> Vec<u8> {
    let header = header(methods, packed.len(), entries);
    let mut start = Vec::new();
    start.extend((packed.len() as u64).to_le_bytes());
    start.extend((header.len() as u64).to_le_bytes());
    start.extend(crc32fast::hash(&header).to_le_bytes());

    [&SIGNATURE_AND_VERSION, &crc32fast::hash(&start).to_le_bytes()[..], &start, packed, &header].concat()
}

fn header(methods: &[&[u8]], packed_size: usize, entries: &[Entry]) -> Vec<u8> {
    let with_stream: Vec<&Entry> = entries.iter().filter(|entry| entry.has_stream).collect();
    let unpacked_size = with_stream.iter().map(|entry| entry.size).sum();
    let all_but_last = with_stream.iter().take(with_stream.len() - 1);

    let mut header = vec![HEADER, MAIN_STREAMS, PACK_INFO];
    header.extend([number(0), number(1), vec![SIZES], number(packed_size), vec![END]].concat());
    header.extend([vec![UNPACK_INFO, BLOCKS], number(1), vec![IN_THIS_HEADER], chain(methods)].concat());
    header.extend([vec![UNPACKED_SIZES], number(unpacked_size).repeat(methods.len()), vec![END]].concat());
    header.extend([vec![SUB_STREAMS, FILES_PER_BLOCK], number(with_stream.len()), vec![SIZES]].concat());
    header.extend(all_but_last.flat_map(|entry| number(entry.size)));
    header.extend([CHECKSUMS, ALL_ARE_KNOWN]);
    header.extend(with_stream.iter().flat_map(|entry| entry.checksum.to_le_bytes()));
    header.extend([END, END, FILES]);
    header.extend(number(entries.len()));
    header.extend(empty_files(entries));
    header.extend(names(entries));
    header.extend([END, END]);

    header
}

/// Methods of which each takes what the one before it gives.
fn chain(methods: &[&[u8]]) -> Vec<u8> {
    let bonds = (1..methods.len()).flat_map(|input| [number(input), number(input - 1)].concat());

    number(methods.len()).into_iter().chain(methods.concat()).chain(bonds).collect()
}

fn empty_files(entries: &[Entry]) -> Vec<u8> {
    let is_empty: Vec<bool> = entries.iter().map(|entry| !entry.has_stream).collect();

    let empty_count = is_empty.iter().filter(|is_empty| **is_empty).count();
    if empty_count == 0 {
        return Vec::new();
    }

    let empty_streams = bits(&is_empty);
    let empty_files = bits(&vec![true; empty_count]);

    [
        vec![EMPTY_STREAMS],
        number(empty_streams.len()),
        empty_streams,
        vec![EMPTY_FILES],
        number(empty_files.len()),
        empty_files,
    ]
    .concat()
}

fn names(entries: &[Entry]) -> Vec<u8> {
    let mut names = vec![IN_THIS_HEADER];

    for entry in entries {
        names.extend(entry.name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    }

    [vec![NAMES], number(names.len()), names].concat()
}

fn number(value: usize) -> Vec<u8> {
    [&[LONG_NUMBER][..], &(value as u64).to_le_bytes()].concat()
}

fn bits(values: &[bool]) -> Vec<u8> {
    let byte = |values: &[bool]| (0..8).filter(|&bit| values.get(bit) == Some(&true)).map(|bit| 0x80 >> bit).sum();

    values.chunks(8).map(byte).collect()
}

/// An LZMA2 stream of `data` that starts over at its start. More of them may follow, but the
/// last one needs an [`END`].
pub fn packed_unit(data: &[u8]) -> Vec<u8> {
    let mut writer = Lzma2Writer::new(Vec::new(), Lzma2Options::with_preset(0));
    writer.write_all(data).unwrap();
    let mut stream = writer.finish().unwrap();
    assert_eq!(stream.pop(), Some(END));

    stream
}

/// An LZMA2 stream that stores each of `units` as it is, and starts over with every one.
pub fn stored_units(units: &[&[u8]]) -> Vec<u8> {
    const STARTS_OVER: u8 = 1;
    const GOES_ON: u8 = 2;
    let mut stream = Vec::new();

    for unit in units {
        for (index, chunk) in unit.chunks(LARGEST_STORED_CHUNK).enumerate() {
            stream.push(if index == 0 { STARTS_OVER } else { GOES_ON });
            stream.extend(((chunk.len() - 1) as u16).to_be_bytes());
            stream.extend(chunk);
        }
    }

    stream.push(END);

    stream
}
