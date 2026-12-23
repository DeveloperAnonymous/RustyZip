use std::io::{self, Seek, SeekFrom, Write};

use crate::deflate::{Deflater, piece_size};
use crate::error::Result;
use crate::streams::StreamSettings;
use crate::streams::pieces::{PieceCodec, pack_pieces};
use crate::streams::read_ahead::ChunkReader;

use super::container::{MOST_PIECES, PieceRecord, Table};

/// Files may grow before they are packed. For every so many pieces there is room for one more.
const PIECES_PER_SPARE_ONE: u64 = 16;

pub(in crate::streams) fn encode<W: Write + Seek>(
    data: ChunkReader,
    output: W,
    settings: StreamSettings,
) -> Result<()> {
    let StreamSettings { level, threads, .. } = settings;
    let piece_size = piece_size(level);
    let expected_pieces = data.expected_size.div_ceil(piece_size as u64);
    let mut members = MemberWriter::new(output, piece_size, room_for(expected_pieces))?;
    let codec = PieceCodec { level, threads, pack: pack_piece };
    pack_pieces(data, codec, (|data| data.block(piece_size), |piece| members.add(piece)))?;

    Ok(members.end_member()?)
}

fn room_for(expected_pieces: u64) -> usize {
    let with_spare_ones = expected_pieces + expected_pieces / PIECES_PER_SPARE_ONE + 1;

    with_spare_ones.min(MOST_PIECES as u64) as usize
}

struct PackedPiece {
    bytes: Vec<u8>,
    data_size: u32,
    checksum: u32,
}

fn pack_piece(data: &[u8], level: u8) -> io::Result<PackedPiece> {
    let bytes = Deflater::new(level).pack_piece(data);

    Ok(PackedPiece { bytes, data_size: data.len() as u32, checksum: crc32fast::hash(data) })
}

/// Puts all pieces into one member, because many programs read no further than the first. Only
/// what is too much for its table goes into another one.
struct MemberWriter<W> {
    output: W,
    /// The number of pieces that fit into a table.
    room: usize,
    table: Table,
    /// Where the current member starts.
    start: u64,
}

impl<W: Write + Seek> MemberWriter<W> {
    fn new(output: W, piece_size: usize, room: usize) -> io::Result<Self> {
        let table = Table { piece_size: piece_size as u32, last_piece_size: 0, pieces: Vec::new() };
        let mut members = Self { output, room, table, start: 0 };
        members.start_member()?;

        Ok(members)
    }

    fn add(&mut self, piece: PackedPiece) -> io::Result<()> {
        if self.table.pieces.len() == self.room {
            self.end_member()?;
            self.start_member()?;
        }

        self.output.write_all(&piece.bytes)?;
        self.table.pieces.push(PieceRecord { packed_size: piece.bytes.len() as u32, checksum: piece.checksum });
        self.table.last_piece_size = piece.data_size;

        Ok(())
    }

    fn start_member(&mut self) -> io::Result<()> {
        self.start = self.output.stream_position()?;
        self.table.pieces.clear();

        self.output.write_all(&self.table.header(self.room))
    }

    /// Only now is it known what the header has to tell.
    fn end_member(&mut self) -> io::Result<()> {
        self.output.write_all(&self.table.end())?;
        let end = self.output.stream_position()?;
        self.output.seek(SeekFrom::Start(self.start))?;
        self.output.write_all(&self.table.header(self.room))?;
        self.output.seek(SeekFrom::Start(end))?;

        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::{Cursor, Read};

    use flate2::bufread::{GzDecoder, MultiGzDecoder};

    use super::*;

    pub const PIECE_SIZE: usize = 1000;

    pub fn sample(size: usize) -> Vec<u8> {
        (0..size).map(|index| (index / 9 % 251) as u8 ^ (index % 13) as u8).collect()
    }

    /// Packs `data` in small pieces.
    pub fn pack(data: &[u8], room: usize) -> Vec<u8> {
        let mut file = Cursor::new(Vec::new());
        let mut members = MemberWriter::new(&mut file, PIECE_SIZE, room).unwrap();

        for piece in data.chunks(PIECE_SIZE) {
            members.add(pack_piece(piece, 5).unwrap()).unwrap();
        }

        members.end_member().unwrap();

        file.into_inner()
    }

    #[test]
    fn all_pieces_are_in_the_first_member() {
        let data = sample(3 * PIECE_SIZE + 1);
        let mut unpacked = Vec::new();
        GzDecoder::new(&pack(&data, 4)[..]).read_to_end(&mut unpacked).unwrap();

        assert!(unpacked == data);
    }

    #[test]
    fn what_does_not_fit_into_a_table_makes_another_member() {
        let data = sample(3 * PIECE_SIZE + 1);
        let mut unpacked = Vec::new();
        MultiGzDecoder::new(&pack(&data, 3)[..]).read_to_end(&mut unpacked).unwrap();

        assert!(unpacked == data);
    }

    #[test]
    fn there_is_room_for_more_pieces_than_expected() {
        assert_eq!(room_for(0), 1);
        assert_eq!(room_for(32), 35);
        assert_eq!(room_for(u64::MAX / 2), MOST_PIECES);
    }
}
