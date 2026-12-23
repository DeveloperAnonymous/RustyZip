//! The codes of a block, which are the shorter the more often their symbols come up.

use std::ops::Range;

use super::bits::BitReader;

pub(super) const LONGEST_CODE: u32 = 20;
/// Codes up to this length are looked up at once.
const SHORT_CODE: u32 = 11;
const NUMBER_COUNT: usize = 1 << LONGEST_CODE;

/// The code of a symbol. A length of zero stands for no code.
#[derive(Clone, Copy, Default)]
struct Code {
    symbol: u16,
    length: u8,
}

/// Tells symbols by the numbers of 20 bits that start with their codes.
#[derive(Clone)]
pub(super) struct CodeTable {
    /// The short codes, by the first bits of the numbers.
    short: Vec<Code>,
    /// The others, each with the first of its numbers.
    long: Vec<(usize, Code)>,
}

impl CodeTable {
    pub fn new() -> Self {
        Self { short: vec![Code::default(); 1 << SHORT_CODE], long: Vec::new() }
    }

    /// Takes over the codes of symbols with the given `lengths`. Short codes come first, and those
    /// of the same length in the order of their symbols. If there are too many, the last ones never
    /// come up.
    pub fn load(&mut self, lengths: &[u8]) {
        let of_length = |length| {
            let symbols = (0..).zip(lengths).filter(move |(_, own)| **own == length);

            symbols.map(move |(symbol, _)| Code { symbol, length })
        };

        self.short.fill(Code::default());
        self.long.clear();
        let mut start = 0;

        for code in (1..=LONGEST_CODE as u8).flat_map(of_length) {
            let end = start + (NUMBER_COUNT >> code.length);
            if end > NUMBER_COUNT {
                return;
            }

            self.add(start..end, code);
            start = end;
        }
    }

    fn add(&mut self, numbers: Range<usize>, code: Code) {
        const HIDDEN_BITS: u32 = LONGEST_CODE - SHORT_CODE;

        if u32::from(code.length) > SHORT_CODE {
            self.long.push((numbers.start, code));

            return;
        }

        let places = numbers.start >> HIDDEN_BITS..numbers.end >> HIDDEN_BITS;
        self.short[places].fill(code);
    }

    /// Reads a symbol, or gives `None` if there is no such code.
    #[inline(always)]
    pub fn read_symbol(&self, bits: &mut BitReader) -> Option<usize> {
        bits.refill();

        let mut code = self.short[bits.peek(SHORT_CODE)];
        if code.length == 0 {
            code = self.long_code(bits.peek(LONGEST_CODE))?;
        }

        bits.skip(u32::from(code.length));

        Some(usize::from(code.symbol))
    }

    #[cold]
    fn long_code(&self, number: usize) -> Option<Code> {
        let index = self.long.partition_point(|(start, _)| *start <= number).checked_sub(1)?;
        let (start, code) = self.long[index];
        let end = start + (NUMBER_COUNT >> code.length);

        (number < end).then_some(code)
    }
}

#[cfg(test)]
mod tests {
    use super::super::bits::BitWriter;
    use super::*;

    fn table(lengths: &[u8]) -> CodeTable {
        let mut table = CodeTable::new();
        table.load(lengths);

        table
    }

    #[test]
    fn codes_of_all_lengths_are_read() {
        let lengths: Vec<u8> = (1..=LONGEST_CODE as u8).chain([LONGEST_CODE as u8]).collect();
        let last = lengths.len() - 1;
        let symbols = [0, 5, 10, 11, last, 1, 12, last - 1, 0, last];
        let mut writer = BitWriter::default();

        for symbol in symbols {
            // Each code has a one more than the one before it, and ends with a zero.
            let ones = (1 << lengths[symbol]) - 1;
            writer.push(if symbol == last { ones } else { ones - 1 }, usize::from(lengths[symbol]));
        }

        writer.push(0, 8);
        let bytes = writer.take_bytes();
        let mut bits = BitReader::new(&bytes, 0);
        let table = table(&lengths);

        assert_eq!(symbols.map(|_| table.read_symbol(&mut bits).unwrap()), symbols);
    }

    #[test]
    fn codes_beyond_the_last_one_are_never_used() {
        for lengths in [&[1, 1, 1][..], &[1, 2, 3, 3, 11], &[1, 1, 20]] {
            let table = table(lengths);
            let symbols = [0x00, 0xFF].map(|byte| table.read_symbol(&mut BitReader::new(&[byte; 10], 0)).unwrap());

            assert!(symbols[0] == 0 && symbols[1] < lengths.len() - 1, "{lengths:?}: {symbols:?}");
        }
    }

    #[test]
    fn what_is_no_code_is_noticed() {
        for lengths in [[2, 2, 2], [20, 20, 20]] {
            assert_eq!(table(&lengths).read_symbol(&mut BitReader::new(&[0xFF; 10], 0)), None);
        }
    }
}
