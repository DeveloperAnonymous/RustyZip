use std::io;

use rustyzip_lzma::dictionary_from_code;

use super::container::{BlockSizes, CONTINUES, HAS_PACKED_SIZE, HAS_UNPACKED_SIZE, LZMA2};
use super::{damaged, not_supported};
use crate::filters::Filter;

const FILTER_COUNT: u8 = 0x03;
const RESERVED: u8 = 0x3C;
const LARGEST_NUMBER_BITS: u32 = 63;
const BITS_PER_BYTE: usize = 7;

/// What stands in front of a block.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct BlockHeader {
    pub size: u64,
    pub packed: Option<u64>,
    pub unpacked: Option<u64>,
    /// In the order in which they have to be undone.
    pub filters: Vec<Filter>,
    pub dictionary: u32,
}

impl BlockHeader {
    pub fn parse(header: &[u8]) -> io::Result<Self> {
        let (content, checksum) = header.split_last_chunk().ok_or_else(damaged)?;
        if crc32fast::hash(content).to_le_bytes() != *checksum {
            return Err(damaged());
        }

        let [_, flags, fields @ ..] = content else {
            return Err(damaged());
        };

        Fields(fields).header(*flags, header.len() as u64).ok_or_else(not_supported)
    }

    pub fn sizes(&self) -> Option<BlockSizes> {
        Some(BlockSizes { packed: self.packed?, unpacked: self.unpacked? })
    }

    /// How far back the packed data can refer.
    pub fn window_size(&self) -> u64 {
        u64::from(self.dictionary).min(self.unpacked.unwrap_or(u64::MAX))
    }

    /// What it takes to unpack the whole block at once, as far as the header tells.
    pub fn memory(&self) -> u64 {
        let sizes = self.packed.into_iter().chain(self.unpacked);

        sizes.fold(self.window_size(), u64::saturating_add)
    }
}

/// The part of a header that has no fixed layout. Its functions give `None` for what is not
/// known.
struct Fields<'h>(&'h [u8]);

impl<'h> Fields<'h> {
    fn header(mut self, flags: u8, size: u64) -> Option<BlockHeader> {
        let packed = if flags & HAS_PACKED_SIZE == 0 { None } else { Some(self.number()?) };
        let unpacked = if flags & HAS_UNPACKED_SIZE == 0 { None } else { Some(self.number()?) };
        let mut filters = (0..flags & FILTER_COUNT).map(|_| self.filter()).collect::<Option<Vec<_>>>()?;
        filters.reverse();
        let dictionary = self.dictionary()?;
        let is_all_known = flags & RESERVED == 0 && self.0.iter().all(|&byte| byte == 0);

        is_all_known.then_some(BlockHeader { size, packed, unpacked, filters, dictionary })
    }

    fn filter(&mut self) -> Option<Filter> {
        match self.method()? {
            (0x03, &[distance]) => Some(Filter::Delta { distance: usize::from(distance) + 1 }),
            (0x04, []) => Some(Filter::X86),
            (0x05, []) => Some(Filter::PowerPc),
            (0x06, []) => Some(Filter::Ia64),
            (0x07, []) => Some(Filter::Arm),
            (0x08, []) => Some(Filter::ArmThumb),
            (0x09, []) => Some(Filter::Sparc),
            (0x0A, []) => Some(Filter::Arm64),
            (0x0B, []) => Some(Filter::RiscV),
            _ => None,
        }
    }

    fn dictionary(&mut self) -> Option<u32> {
        match self.method()? {
            (id, &[code]) if id == u64::from(LZMA2) => dictionary_from_code(code),
            _ => None,
        }
    }

    /// The id and the properties of the next method.
    fn method(&mut self) -> Option<(u64, &'h [u8])> {
        let id = self.number()?;
        let size = usize::try_from(self.number()?).ok()?;
        let (properties, rest) = self.0.split_at_checked(size)?;
        self.0 = rest;

        Some((id, properties))
    }

    /// Seven bits per byte, the lowest first.
    fn number(&mut self) -> Option<u64> {
        let mut number = 0;

        for shift in (0..LARGEST_NUMBER_BITS).step_by(BITS_PER_BYTE) {
            let (&byte, rest) = self.0.split_first()?;
            self.0 = rest;
            number |= u64::from(byte & !CONTINUES) << shift;

            if byte & CONTINUES == 0 {
                return Some(number);
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::super::container::{ALIGNMENT, block_header};
    use super::*;

    /// A header with the right size and checksum around `fields`.
    fn header_with(fields: &[u8]) -> Vec<u8> {
        let size = (1 + fields.len()).next_multiple_of(ALIGNMENT);
        let mut header = vec![(size / ALIGNMENT) as u8];
        header.extend(fields);
        header.resize(size, 0);
        let checksum = crc32fast::hash(&header);
        header.extend(checksum.to_le_bytes());

        header
    }

    #[test]
    fn our_own_headers_are_understood() {
        let sizes = BlockSizes { packed: 127, unpacked: 5 << 40 };
        let header = BlockHeader::parse(&block_header(24, Some(sizes))).unwrap();

        assert_eq!((header.packed, header.unpacked), (Some(127), Some(5 << 40)));
        assert_eq!((header.size, header.dictionary, header.filters), (28, 16 << 20, Vec::new()));

        let header = BlockHeader::parse(&block_header(40, None)).unwrap();

        assert_eq!((header.packed, header.unpacked, header.dictionary), (None, None, u32::MAX));
    }

    #[test]
    fn the_last_filter_is_undone_first() {
        let header = BlockHeader::parse(&header_with(&[2, 0x03, 1, 3, 0x04, 0, 0x21, 1, 0])).unwrap();

        assert_eq!(header.filters, [Filter::X86, Filter::Delta { distance: 4 }]);
        assert_eq!(header.dictionary, 4 << 10);
    }

    #[test]
    fn what_is_not_known_is_not_guessed() {
        const LZMA2_WITH_4_KIB: [u8; 3] = [0x21, 1, 0];
        let unknown: [&[u8]; 9] = [
            &[],
            &[0],
            &[0, 0x21, 1, 41],
            &[0, 0x04, 0],
            &[1, 0x0C, 0, 0x21, 1, 0],
            &[1, 0x04, 4, 0, 1, 0, 0, 0x21, 1, 0],
            &[1, 0x21, 1, 0, 0x21, 1, 0],
            &[0x10, 0x21, 1, 0],
            &[0, 0x21, 1, 0, 1],
        ];

        assert!(BlockHeader::parse(&header_with(&[&[0], &LZMA2_WITH_4_KIB[..]].concat())).is_ok());

        for fields in unknown {
            let error = BlockHeader::parse(&header_with(fields)).unwrap_err();
            assert!(matches!(error.kind(), ErrorKind::Unsupported | ErrorKind::InvalidData), "{fields:?}: {error}");
        }

        let endless_number = [&[0x40], &[0xFF; 9][..], &[0], &LZMA2_WITH_4_KIB].concat();
        assert_eq!(BlockHeader::parse(&header_with(&endless_number)).unwrap_err().kind(), ErrorKind::Unsupported);
    }

    #[test]
    fn damage_is_noticed() {
        let mut header = block_header(24, None);
        header[4] ^= 1;

        assert_eq!(BlockHeader::parse(&header).unwrap_err().kind(), ErrorKind::InvalidData);
    }
}
