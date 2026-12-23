//! What a gzip member has around its data, and the table of its pieces.

use crc32fast::Hasher;

use crate::deflate::piece_size;
use crate::options::LEVEL_ULTRA;

/// The magic number, Deflate, a flag for extra fields, no time, no hints and no system.
const HEADER_START: [u8; 10] = [0x1F, 0x8B, 8, 4, 0, 0, 0, 0, 0, 0xFF];
const FIELD_NAME: [u8; 2] = *b"RZ";
/// The name of an extra field, and its size.
const FIELD_START_SIZE: usize = FIELD_NAME.len() + size_of::<u16>();
/// What comes before the table: the start, the size of all extra fields, and the start of ours.
pub(super) const PREFIX_SIZE: usize = HEADER_START.len() + size_of::<u16>() + FIELD_START_SIZE;

/// What comes before the records: how much data is in the pieces, and how much in the last one.
const DATA_SIZES_SIZE: usize = 2 * size_of::<u32>();
const RECORD_SIZE: usize = 2 * size_of::<u32>();
const LARGEST_TABLE: usize = u16::MAX as usize - FIELD_START_SIZE;
/// How many pieces a table can hold.
pub(super) const MOST_PIECES: usize = (LARGEST_TABLE - DATA_SIZES_SIZE) / RECORD_SIZE;
const LARGEST_PIECE: usize = piece_size(LEVEL_ULTRA);

/// An empty last block. A piece ends at a whole byte, and without such a block.
pub(super) const END_OF_STREAM: [u8; 2] = [3, 0];
/// The end of the stream, and the checksum and the size of the data.
pub(super) const END_SIZE: usize = END_OF_STREAM.len() + 2 * size_of::<u32>();

/// Tells where the pieces of a member are. In the file, records that are not used are zero.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Table {
    /// How much data is in every piece but the last one.
    pub piece_size: u32,
    pub last_piece_size: u32,
    pub pieces: Vec<PieceRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PieceRecord {
    pub packed_size: u32,
    pub checksum: u32,
}

impl Table {
    /// The header of a member. Its size depends only on the `room`, which is a number of pieces.
    pub fn header(&self, room: usize) -> Vec<u8> {
        let size = DATA_SIZES_SIZE + room * RECORD_SIZE;
        let mut header = [
            &HEADER_START[..],
            &((FIELD_START_SIZE + size) as u16).to_le_bytes(),
            &FIELD_NAME,
            &(size as u16).to_le_bytes(),
            &self.piece_size.to_le_bytes(),
            &self.last_piece_size.to_le_bytes(),
        ]
        .concat();
        header.extend(self.pieces.iter().flat_map(|piece| piece.to_bytes()));
        header.resize(PREFIX_SIZE + size, 0);

        header
    }

    /// The size of the table, if `prefix` is the start of a header that has one.
    pub fn size(prefix: &[u8]) -> Option<usize> {
        let (all_fields_size, field) = prefix.strip_prefix(&HEADER_START)?.split_first_chunk()?;
        let size = usize::from(u16::from_le_bytes(*field.strip_prefix(&FIELD_NAME)?.first_chunk()?));
        let is_only_field = usize::from(u16::from_le_bytes(*all_fields_size)) == FIELD_START_SIZE + size;

        is_only_field.then_some(size)
    }

    /// `None` if this cannot be a table.
    pub fn parse(table: &[u8]) -> Option<Self> {
        let (piece_size, table) = table.split_first_chunk()?;
        let (last_piece_size, records) = table.split_first_chunk()?;
        let [piece_size, last_piece_size] = [piece_size, last_piece_size].map(|size| u32::from_le_bytes(*size));
        let (records, rest) = records.as_chunks();
        let pieces: Vec<_> = records.iter().map(PieceRecord::parse).filter(|piece| piece.packed_size > 0).collect();
        let largest_packed = pieces.iter().map(|piece| piece.packed_size as usize).max()?;
        let largest = piece_size.max(last_piece_size) as usize;
        let is_plausible = rest.is_empty() && largest <= LARGEST_PIECE && largest_packed <= 2 * LARGEST_PIECE;

        is_plausible.then_some(Self { piece_size, last_piece_size, pieces })
    }

    /// How much data is in the piece with this index.
    pub fn data_size(&self, index: usize) -> u32 {
        let is_last = index + 1 == self.pieces.len();

        if is_last { self.last_piece_size } else { self.piece_size }
    }

    /// What comes after the pieces.
    pub fn end(&self) -> Vec<u8> {
        let mut checksum = Hasher::new();
        let mut size: u32 = 0;

        for (index, piece) in self.pieces.iter().enumerate() {
            let piece_size = self.data_size(index);
            checksum.combine(&Hasher::new_with_initial_len(piece.checksum, u64::from(piece_size)));
            size = size.wrapping_add(piece_size);
        }

        [&END_OF_STREAM[..], &checksum.finalize().to_le_bytes(), &size.to_le_bytes()].concat()
    }
}

impl PieceRecord {
    fn to_bytes(self) -> [u8; RECORD_SIZE] {
        (u64::from(self.checksum) << u32::BITS | u64::from(self.packed_size)).to_le_bytes()
    }

    fn parse(record: &[u8; RECORD_SIZE]) -> Self {
        let record = u64::from_le_bytes(*record);

        Self { packed_size: record as u32, checksum: (record >> u32::BITS) as u32 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_tells_where_the_pieces_are() {
        let pieces =
            vec![PieceRecord { packed_size: 7, checksum: 1 << 31 }, PieceRecord { packed_size: 9, checksum: 0 }];
        let table = Table { piece_size: 100, last_piece_size: 5, pieces };

        for room in [2, 3, MOST_PIECES] {
            let header = table.header(room);
            assert_eq!(Table::size(&header[..PREFIX_SIZE]), Some(header.len() - PREFIX_SIZE));
            assert_eq!(Table::parse(&header[PREFIX_SIZE..]).as_ref(), Some(&table));
        }
    }

    #[test]
    fn only_a_plausible_table_counts() {
        let is_plausible = |[piece_size, last_piece_size, packed_size]: [usize; 3]| {
            let pieces = vec![PieceRecord { packed_size: packed_size as u32, checksum: 1 }];
            let table = Table { piece_size: piece_size as u32, last_piece_size: last_piece_size as u32, pieces };

            Table::parse(&table.header(1)[PREFIX_SIZE..]).is_some()
        };

        assert!(is_plausible([LARGEST_PIECE, LARGEST_PIECE, 2 * LARGEST_PIECE]));
        assert!(!is_plausible([LARGEST_PIECE + 1, 1, 1]));
        assert!(!is_plausible([1, LARGEST_PIECE + 1, 1]));
        assert!(!is_plausible([1, 1, 2 * LARGEST_PIECE + 1]));
        assert!(!is_plausible([1, 1, 0]));
    }

    #[test]
    fn the_checksums_of_the_pieces_make_that_of_the_data() {
        let data = b"some data in three pieces";
        let record = |piece: &[u8]| PieceRecord { packed_size: 1, checksum: crc32fast::hash(piece) };
        let table = Table { piece_size: 10, last_piece_size: 5, pieces: data.chunks(10).map(record).collect() };

        let checksum_and_size = [crc32fast::hash(data).to_le_bytes(), (data.len() as u32).to_le_bytes()].concat();

        assert_eq!(table.end(), [&END_OF_STREAM[..], &checksum_and_size].concat());
    }
}
