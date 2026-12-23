//! Unpacks blocks one after another, reusing its tables.

use std::io::{self, ErrorKind};
use std::mem;

use super::bits::BitReader;
use super::codes::{CodeTable, LONGEST_CODE};
use super::sorted::SortedBytes;

const MOST_TABLES: usize = 6;
/// So many symbols are read with one table.
const GROUP_SIZE: usize = 50;
/// The first symbols are the digits of a number.
const DIGITS: usize = 2;
/// No block has a run whose length takes more.
const MOST_DIGITS: u32 = 20;

/// Ancient versions of bzip2 shuffled some blocks, and the first bit tells which.
pub(super) const SHUFFLE_BITS: usize = 1;
/// How the place is told from which the sorted bytes are put in order.
pub(super) const ORIGIN_BITS: usize = 24;

const BYTE_VALUES: usize = 256;
/// The bytes in use are told by rows of so many.
const ROW_SIZE: u32 = 16;

pub(super) struct BlockDecoder {
    tables: Vec<CodeTable>,
    /// The table of each group.
    selectors: Vec<u8>,
    sorted: SortedBytes,
}

impl BlockDecoder {
    pub fn new() -> Self {
        Self { tables: vec![CodeTable::new(); MOST_TABLES], selectors: Vec::new(), sorted: SortedBytes::new() }
    }

    /// Unpacks the block that comes next, but for the counts of its runs. If it is known where the
    /// block has its `end`, it has to be there.
    pub fn decode(&mut self, mut bits: BitReader, end: Option<usize>) -> io::Result<Vec<u8>> {
        let is_shuffled = bits.number(SHUFFLE_BITS as u32) == 1;
        if is_shuffled {
            let reason = "the archive was made by a version of bzip2 that is too old";

            return Err(io::Error::new(ErrorKind::Unsupported, reason));
        }

        self.decode_sorted(&mut bits, end).ok_or_else(|| ErrorKind::InvalidData.into())
    }

    fn decode_sorted(&mut self, bits: &mut BitReader, end: Option<usize>) -> Option<Vec<u8>> {
        let origin = bits.number(ORIGIN_BITS as u32);
        self.read_symbols(bits)?;

        let is_right_end = end.is_none_or(|end| end == bits.position());
        if !is_right_end {
            return None;
        }

        self.sorted.restore(origin)
    }

    fn read_symbols(&mut self, bits: &mut BitReader) -> Option<()> {
        let recent = RecentBytes::read(bits)?;
        let symbol_count = DIGITS + recent.count;
        self.read_tables(bits, symbol_count)?;
        self.sorted.clear();
        let mut symbols =
            SymbolReader { bits, sorted: &mut self.sorted, recent, run: Run::default(), last: symbol_count - 1 };

        for selector in &self.selectors {
            let is_end = symbols.read_group(&self.tables[usize::from(*selector)])?;
            if is_end {
                return Some(());
            }
        }

        None
    }

    fn read_tables(&mut self, bits: &mut BitReader, symbol_count: usize) -> Option<()> {
        let table_count = bits.number(3);
        let group_count = bits.number(15);

        if !(2..=MOST_TABLES).contains(&table_count) {
            return None;
        }

        let mut recent = [0, 1, 2, 3, 4, 5];
        self.selectors.clear();

        for _ in 0..group_count {
            let index = (0..table_count).find(|_| bits.number(1) == 0)?;
            recent[..=index].rotate_right(1);
            self.selectors.push(recent[0]);
        }

        for table in &mut self.tables[..table_count] {
            table.load(&read_lengths(bits, symbol_count)?);
        }

        Some(())
    }
}

/// Turns symbols into the sorted bytes of a block.
struct SymbolReader<'r, 'd> {
    bits: &'r mut BitReader<'d>,
    sorted: &'r mut SortedBytes,
    recent: RecentBytes,
    run: Run,
    /// The symbol that ends the block.
    last: usize,
}

impl SymbolReader<'_, '_> {
    /// Reads the symbols of a group. Returns whether the block ends there.
    #[inline(always)]
    fn read_group(&mut self, table: &CodeTable) -> Option<bool> {
        for _ in 0..GROUP_SIZE {
            let symbol = table.read_symbol(self.bits)?;
            if symbol < DIGITS {
                self.run.add_digit(symbol)?;
                continue;
            }

            if self.run.length > 0 {
                self.sorted.push(self.recent.bytes[0], mem::take(&mut self.run).length)?;
            }

            if symbol == self.last {
                return Some(true);
            }

            self.sorted.push(self.recent.move_to_front(symbol - 1), 1)?;
        }

        Some(false)
    }
}

/// Reads how long the codes are. Each is told by its difference from the one before.
fn read_lengths(bits: &mut BitReader, count: usize) -> Option<Vec<u8>> {
    let mut length = bits.number(5) as u8;
    let mut lengths = Vec::with_capacity(count);

    for _ in 0..count {
        length = read_length(bits, length)?;
        lengths.push(length);
    }

    Some(lengths)
}

fn read_length(bits: &mut BitReader, previous: u8) -> Option<u8> {
    let mut length = previous;
    while (1..=LONGEST_CODE).contains(&u32::from(length)) {
        let is_right = bits.number(1) == 0;
        if is_right {
            return Some(length);
        }

        let is_longer = bits.number(1) == 0;
        length = if is_longer { length + 1 } else { length - 1 };
    }

    None
}

/// How often the last byte is repeated. Its digits stand for one or two times a power of two.
#[derive(Default)]
struct Run {
    length: usize,
    digits: u32,
}

impl Run {
    #[inline(always)]
    fn add_digit(&mut self, digit: usize) -> Option<()> {
        self.length += (1 + digit) << self.digits;
        self.digits += 1;

        (self.digits <= MOST_DIGITS).then_some(())
    }
}

/// The bytes that a block uses, those that came last first.
struct RecentBytes {
    bytes: [u8; BYTE_VALUES],
    count: usize,
}

/// The first bytes as one number, which is quicker to change.
type Front = u128;
const FRONT_SIZE: usize = size_of::<Front>();

impl RecentBytes {
    /// Reads which bytes there are, or gives `None` if there are none.
    fn read(bits: &mut BitReader) -> Option<Self> {
        let mut recent = Self { bytes: [0; BYTE_VALUES], count: 0 };

        for row in ones(bits.number(ROW_SIZE)) {
            for column in ones(bits.number(ROW_SIZE)) {
                recent.bytes[recent.count] = (row * ROW_SIZE + column) as u8;
                recent.count += 1;
            }
        }

        (recent.count > 0).then_some(recent)
    }

    /// Moves the byte at `index` to the front, and gives it.
    #[inline(always)]
    fn move_to_front(&mut self, index: usize) -> u8 {
        let byte = self.bytes[index];

        if index < FRONT_SIZE {
            self.move_within_front(index);
        } else {
            self.bytes.copy_within(..index, 1);
            self.bytes[0] = byte;
        }

        byte
    }

    /// Does the same work for every `index`, so that the processor has nothing to guess.
    #[inline(always)]
    fn move_within_front(&mut self, index: usize) {
        const BITS: u32 = u8::BITS;

        let front = self.bytes.first_chunk_mut().expect("the front is not all");
        let old = Front::from_le_bytes(*front);
        let byte = old >> (BITS * index as u32) & Front::from(u8::MAX);
        let changed = Front::MAX >> (BITS * (FRONT_SIZE - 1 - index) as u32);
        let new = (old << BITS | byte) & changed | old & !changed;
        *front = new.to_le_bytes();
    }
}

/// The places of the ones in a row of bits.
fn ones(row: usize) -> impl Iterator<Item = u32> {
    (0..ROW_SIZE).filter(move |place| row >> (ROW_SIZE - 1 - place) & 1 == 1)
}

#[cfg(test)]
mod tests {
    use super::super::bits::BitWriter;
    use super::*;

    #[test]
    fn bytes_move_to_the_front_from_everywhere() {
        let mut recent = RecentBytes { bytes: std::array::from_fn(|index| index as u8), count: BYTE_VALUES };
        let mut expected = recent.bytes.to_vec();

        for index in (0..BYTE_VALUES).chain([255, 16, 15, 0, 1, 17]) {
            let byte = expected.remove(index);
            expected.insert(0, byte);

            assert_eq!(recent.move_to_front(index), byte);
            assert_eq!(recent.bytes[..], expected, "from {index}");
        }
    }

    fn lengths_in(bits: &str, count: usize) -> Option<Vec<u8>> {
        let mut writer = BitWriter::default();

        for bit in bits.chars().filter_map(|bit| bit.to_digit(2)) {
            writer.push(u64::from(bit), 1);
        }

        writer.push(0, 8);
        let bytes = writer.take_bytes();

        read_lengths(&mut BitReader::new(&bytes, 0), count)
    }

    #[test]
    fn lengths_go_up_and_down() {
        assert_eq!(lengths_in("00011 0 10 10 0 11 0", 3), Some(vec![3, 5, 4]));
    }

    #[test]
    fn impossible_lengths_are_refused() {
        for bits in ["00000", "10101", "00001 11", "10100 10"] {
            assert_eq!(lengths_in(bits, 1), None, "{bits}");
        }
    }

    #[test]
    fn blocks_of_ancient_versions_are_refused() {
        let failure = BlockDecoder::new().decode(BitReader::new(&[0x80; 100], 0), None).unwrap_err();

        assert_eq!(failure.kind(), ErrorKind::Unsupported);
    }
}
