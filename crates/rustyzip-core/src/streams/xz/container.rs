//! What an .xz file has around its packed data. All of it but the header of a block can only be
//! written in one way.

use super::checksum::ChecksumKind;

/// What a stream says about all its blocks.
pub(super) type StreamFlags = [u8; 2];

const STREAM_MAGIC: [u8; 6] = [0xFD, b'7', b'z', b'X', b'Z', 0];
const FOOTER_MAGIC: [u8; 2] = *b"YZ";
pub(super) const STREAM_HEADER_SIZE: usize = 12;
/// Stands where a block would have the size of its header.
pub(super) const LIST_OF_BLOCKS: u8 = 0;

pub(super) const HAS_PACKED_SIZE: u8 = 0x40;
pub(super) const HAS_UNPACKED_SIZE: u8 = 0x80;
pub(super) const LZMA2: u8 = 0x21;
const LZMA2_PROPERTIES_SIZE: u8 = 1;
/// Leaves room for the largest sizes, since the header is written before they are known.
const HEADER_WITH_SIZES: usize = 28;
const HEADER_WITHOUT_SIZES: usize = 12;

/// All parts of a file have a size that is a multiple of this.
pub(super) const ALIGNMENT: usize = 4;
pub(super) const CONTINUES: u8 = 0x80;

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct BlockSizes {
    pub packed: u64,
    pub unpacked: u64,
}

pub(super) fn stream_header(flags: StreamFlags) -> Vec<u8> {
    [&STREAM_MAGIC[..], &flags, &crc32fast::hash(&flags).to_le_bytes()].concat()
}

/// The start of a block of LZMA2 data. With `sizes` it can be unpacked next to other blocks.
/// The header has the same length whatever the sizes are.
pub(super) fn block_header(dictionary_code: u8, sizes: Option<BlockSizes>) -> Vec<u8> {
    let header_size = if sizes.is_some() { HEADER_WITH_SIZES } else { HEADER_WITHOUT_SIZES };
    let mut header = vec![(header_size / ALIGNMENT - 1) as u8];
    match sizes {
        Some(BlockSizes { packed, unpacked }) => {
            header.push(HAS_PACKED_SIZE | HAS_UNPACKED_SIZE);
            push_number(&mut header, packed);
            push_number(&mut header, unpacked);
        }
        None => header.push(0),
    }

    header.extend([LZMA2, LZMA2_PROPERTIES_SIZE, dictionary_code]);
    header.resize(header_size - size_of::<u32>(), 0);

    with_checksum(header)
}

/// What stands between the packed data of a block and the next block.
pub(super) fn block_end(packed: u64, checksum: &[u8]) -> Vec<u8> {
    [&vec![0; padding(packed)], checksum].concat()
}

/// The list of all blocks, and what comes after it.
pub(super) fn stream_end(flags: StreamFlags, blocks: &[BlockRecord]) -> Vec<u8> {
    let mut index = vec![LIST_OF_BLOCKS];
    push_number(&mut index, blocks.len() as u64);

    for block in blocks {
        push_number(&mut index, block.size_without_padding);
        push_number(&mut index, block.unpacked);
    }

    index.resize(index.len() + padding(index.len() as u64), 0);
    let index = with_checksum(index);

    let mut description = ((index.len() / ALIGNMENT - 1) as u32).to_le_bytes().to_vec();
    description.extend(flags);

    [&index, &crc32fast::hash(&description).to_le_bytes()[..], &description, &FOOTER_MAGIC].concat()
}

/// What the list of blocks says about one of them.
#[derive(Debug, Clone, Copy)]
pub(super) struct BlockRecord {
    size_without_padding: u64,
    unpacked: u64,
}

impl BlockRecord {
    pub fn new(header_size: u64, sizes: BlockSizes, checksum: ChecksumKind) -> Self {
        Self { size_without_padding: header_size + sizes.packed + checksum.size(), unpacked: sizes.unpacked }
    }
}

fn with_checksum(bytes: Vec<u8>) -> Vec<u8> {
    let checksum = crc32fast::hash(&bytes).to_le_bytes();

    [bytes, checksum.to_vec()].concat()
}

/// Seven bits per byte, the lowest first.
fn push_number(bytes: &mut Vec<u8>, number: u64) {
    let mut rest = number;
    while rest >= u64::from(CONTINUES) {
        bytes.push(rest as u8 | CONTINUES);
        rest >>= 7;
    }

    bytes.push(rest as u8);
}

pub(super) fn padding(size: u64) -> usize {
    (size.next_multiple_of(ALIGNMENT as u64) - size) as usize
}
