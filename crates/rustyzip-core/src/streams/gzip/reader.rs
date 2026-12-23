use std::io::{self, BufRead, Cursor, Read};

use flate2::bufread::{DeflateDecoder, MultiGzDecoder};
use libdeflater::Decompressor;

use crate::streams::pieces::{Failure, Pieces, Unpacked};
use crate::streams::{damaged, ends_too_early};

use super::container::{END_OF_STREAM, END_SIZE, PREFIX_SIZE, PieceRecord, Table};

/// The members of a gzip file. From the first one without a table on, the file has to be unpacked
/// in order.
pub(in crate::streams) struct Members<R> {
    source: R,
    /// The table of the current member.
    table: Option<Table>,
    pieces_read: usize,
    found_any: bool,
    /// The start of the part that has to be unpacked in order.
    rest: Vec<u8>,
}

impl<R: BufRead> Members<R> {
    pub fn new(source: R) -> Self {
        Self { source, table: None, pieces_read: 0, found_any: false, rest: Vec::new() }
    }

    /// The table of the next member. If it has none, what was read of it is the start of the rest.
    fn read_table(&mut self) -> io::Result<Option<Table>> {
        let mut header = Vec::new();
        self.source.by_ref().take(PREFIX_SIZE as u64).read_to_end(&mut header)?;

        if let Some(size) = Table::size(&header) {
            self.source.by_ref().take(size as u64).read_to_end(&mut header)?;
        }

        let table = header.get(PREFIX_SIZE..).and_then(Table::parse);
        if table.is_none() {
            self.rest = header;
        }

        Ok(table)
    }

    /// Gives `None` if no table tells where the next piece is.
    fn read_piece(&mut self) -> io::Result<Option<Piece>> {
        let Some(table) = &self.table else {
            return Ok(None);
        };

        let record = table.pieces[self.pieces_read];
        let packed_size = record.packed_size as usize;
        let mut bytes = Vec::with_capacity(packed_size + END_OF_STREAM.len());
        self.source.by_ref().take(packed_size as u64).read_to_end(&mut bytes)?;

        if bytes.is_empty() {
            return Err(ends_too_early());
        }

        let data_size = table.data_size(self.pieces_read) as usize;
        self.pieces_read += 1;

        Ok(Some(Piece { bytes, record, data_size }))
    }

    fn check_end(&mut self, table: &Table) -> io::Result<()> {
        let mut end = [0; END_SIZE];
        self.source.read_exact(&mut end)?;
        self.found_any = true;

        if table.end() == end { Ok(()) } else { Err(damaged()) }
    }
}

impl<R: BufRead> Pieces for Members<R> {
    type Piece = Piece;

    fn next_piece(&mut self) -> io::Result<Option<Piece>> {
        if let Some(table) = self.table.take_if(|table| self.pieces_read == table.pieces.len()) {
            self.check_end(&table)?;
        }

        if self.table.is_none() {
            self.table = self.read_table()?;
            self.pieces_read = 0;
        }

        self.read_piece()
    }

    fn memory(piece: &Piece) -> u64 {
        (piece.bytes.len() + piece.data_size) as u64
    }

    fn data_size(piece: &Piece) -> u64 {
        piece.data_size as u64
    }

    fn unpack(mut piece: Piece) -> Unpacked {
        let is_cut_off = piece.bytes.len() < piece.record.packed_size as usize;
        if is_cut_off {
            return piece.unpack_until(ends_too_early());
        }

        match piece.unpack_intact() {
            Some(data) => Box::new(Cursor::new(data)),
            None => piece.unpack_until(damaged()),
        }
    }

    fn unpack_rest<'r>(self) -> io::Result<Option<Box<dyn Read + 'r>>>
    where
        Self: 'r,
    {
        let mut rest = Cursor::new(self.rest).chain(self.source);

        let is_at_end = rest.fill_buf()?.is_empty();
        if is_at_end && self.found_any {
            return Ok(None);
        }

        Ok(Some(Box::new(MultiGzDecoder::new(rest))))
    }
}

/// A piece of a member. Where the file is cut off, it has fewer bytes than its record tells.
pub(in crate::streams) struct Piece {
    bytes: Vec<u8>,
    record: PieceRecord,
    data_size: usize,
}

impl Piece {
    /// Gives `None` if the piece is damaged.
    fn unpack_intact(&mut self) -> Option<Vec<u8>> {
        self.bytes.extend(END_OF_STREAM);
        let mut data = vec![0; self.data_size];
        let size = Decompressor::new().deflate_decompress(&self.bytes, &mut data).ok()?;
        let is_intact = size == data.len() && crc32fast::hash(&data) == self.record.checksum;

        is_intact.then_some(data)
    }

    /// Gives the data that comes before the damage, and then the error.
    fn unpack_until(self, error: io::Error) -> Unpacked {
        Box::new(DeflateDecoder::new(Cursor::new(self.bytes)).chain(Failure::new(error)))
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::super::container::MOST_PIECES;
    use super::super::writer::tests::{PIECE_SIZE, pack, sample};
    use super::*;
    use crate::progress::Progress;
    use crate::streams::DecoderSettings;
    use crate::streams::loaded::Loaded;
    use crate::streams::pieces::PieceReader;

    /// What can be unpacked, and why there is no more.
    fn unpack(file: &[u8]) -> (Vec<u8>, Option<ErrorKind>) {
        let progress = Progress::default();
        let settings = DecoderSettings { threads: 2, progress: &progress };
        let mut data = Vec::new();
        let read = PieceReader::new(Members::new(file), (settings, Loaded::default())).unwrap().read_to_end(&mut data);

        (data, read.err().map(|error| error.kind()))
    }

    #[test]
    fn a_file_is_cut_into_its_pieces() {
        let data = sample(3 * PIECE_SIZE + 1);

        for room in [2, 4, MOST_PIECES] {
            let file = pack(&data, room);
            let mut members = Members::new(&file[..]);

            for piece in data.chunks(PIECE_SIZE) {
                let mut unpacked = Vec::new();
                Members::<&[u8]>::unpack(members.next_piece().unwrap().unwrap()).read_to_end(&mut unpacked).unwrap();
                assert!(unpacked == piece, "room for {room}");
            }

            assert!(members.next_piece().unwrap().is_none());
            assert!(members.unpack_rest().unwrap().is_none());
        }
    }

    #[test]
    fn a_file_can_go_on_without_a_table() {
        let data = sample(2 * PIECE_SIZE);
        let mut other = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        io::Write::write_all(&mut other, b"something else").unwrap();

        let file = [pack(&data, 2), other.finish().unwrap(), pack(&data, 2)].concat();

        assert!(unpack(&file) == ([&data, &b"something else"[..], &data].concat(), None));
    }

    #[test]
    fn everything_before_the_damage_is_unpacked() {
        let data = sample(3 * PIECE_SIZE);
        let file = pack(&data, 3);
        let second_piece = file.len() / 2;
        let with_wrong = |place: usize| {
            let mut damaged = file.clone();
            damaged[place] ^= 1;

            unpack(&damaged)
        };

        for place in file.len() - END_SIZE..file.len() {
            assert!(with_wrong(place) == (data.clone(), Some(ErrorKind::InvalidData)), "{place}");
        }

        for (unpacked, error) in [with_wrong(second_piece), unpack(&file[..second_piece])] {
            assert!(unpacked.len() >= PIECE_SIZE && unpacked[..PIECE_SIZE] == data[..PIECE_SIZE]);
            assert!(error.is_some());
        }
    }
}
