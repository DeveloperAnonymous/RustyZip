use std::ops::Range;

const TABLE_BITS: u32 = 16;
const HASH_FACTOR: u64 = 0x9E37_79B9_7F4A_7C15;
const COMPARED_BYTES: usize = 6;
const UNCOMPARED_BITS: u32 = u64::BITS - u8::BITS * COMPARED_BYTES as u32;
const HISTOGRAMS: usize = 4;
const BYTE_VALUES: usize = 256;

/// Bits per byte from which on a byte's own statistics save nothing.
const FLAT_ENTROPY: f32 = 7.99;
/// The share of repeated bytes from which on matches would be worth looking for.
const WORTHWHILE_MATCHES: f32 = 0.003;

/// Tells data that is already compressed or encrypted, which would only waste the encoder's
/// time: all byte values are equally common, and next to nothing repeats.
pub(crate) struct NoiseDetector<'a> {
    data: &'a [u8],
    origin: usize,
    newest: Vec<u32>,
}

impl<'a> NoiseDetector<'a> {
    pub fn new(data: &'a [u8], origin: usize) -> Self {
        Self { data, origin, newest: vec![0; 1 << TABLE_BITS] }
    }

    pub fn is_noise(&mut self, range: Range<usize>) -> bool {
        let block = &self.data[range.clone()];
        let most_matched = (block.len() as f32 * WORTHWHILE_MATCHES) as usize;

        // Both always run, since the table must know this block when the next one is judged.
        let matched = self.count_matched(range);

        matched < most_matched && entropy(block) >= FLAT_ENTROPY
    }

    /// How many bytes repeat something recent that is at least six bytes long.
    fn count_matched(&mut self, range: Range<usize>) -> usize {
        let mut matched = 0;

        let mut position = range.start;
        while position + size_of::<u64>() <= range.end {
            let string = self.string_at(position);
            let slot = (string.wrapping_mul(HASH_FACTOR) >> (u64::BITS - TABLE_BITS)) as usize;
            let place = (position - self.origin + 1) as u32;
            let last = std::mem::replace(&mut self.newest[slot], place) as usize;

            let is_repeat = last > 0 && self.string_at(self.origin + last - 1) == string;
            if is_repeat {
                matched += COMPARED_BYTES;
                position += COMPARED_BYTES - 1;
            }

            position += 1;
        }

        matched
    }

    #[inline(always)]
    fn string_at(&self, position: usize) -> u64 {
        let bytes = &self.data[position..position + size_of::<u64>()];

        u64::from_le_bytes(bytes.try_into().expect("the slice is a word long")) << UNCOMPARED_BITS
    }
}

fn entropy(block: &[u8]) -> f32 {
    let total = block.len() as f32;

    count_bytes(block)
        .into_iter()
        .filter(|count| *count > 0)
        .map(|count| {
            let share = count as f32 / total;

            -share * share.log2()
        })
        .sum()
}

/// Counted in four tables at once: with one, equal bytes in a row wait for each other.
fn count_bytes(block: &[u8]) -> [u32; BYTE_VALUES] {
    let mut counts = [[0u32; BYTE_VALUES]; HISTOGRAMS];

    let (groups, rest) = block.as_chunks::<HISTOGRAMS>();
    for group in groups {
        for (table, byte) in counts.iter_mut().zip(group) {
            table[usize::from(*byte)] += 1;
        }
    }

    for byte in rest {
        counts[0][usize::from(*byte)] += 1;
    }

    std::array::from_fn(|value| counts.iter().map(|table| table[value]).sum())
}
