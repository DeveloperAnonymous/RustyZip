/// The chance that the next bit is 0, in units of 1/2048.
pub type Probability = u16;

pub(crate) const PROBABILITY_BITS: u32 = 11;
pub(crate) const CERTAIN: u32 = 1 << PROBABILITY_BITS;
pub const EVEN_ODDS: Probability = 1 << (PROBABILITY_BITS - 1);

pub(crate) const ADAPTATION: u32 = 5;
pub(crate) const LEAST_ONE_TARGET: u32 = (1 << ADAPTATION) - 1;
pub(crate) const SMALLEST_RANGE: u32 = 1 << 24;
const FLUSHED_BYTES: usize = 5;
const CARRY_BYTE: u8 = 0xFF;

/// Turns bits into fewer ones, the better their chances are known.
pub struct RangeEncoder {
    low: u64,
    range: u32,
    held_byte: u8,
    held_count: usize,
    output: Vec<u8>,
}

impl Default for RangeEncoder {
    fn default() -> Self {
        Self { low: 0, range: u32::MAX, held_byte: 0, held_count: 1, output: Vec::new() }
    }
}

impl RangeEncoder {
    pub(crate) fn restart(&mut self) {
        self.low = 0;
        self.range = u32::MAX;
        self.held_byte = 0;
        self.held_count = 1;
        self.output.clear();
    }

    /// How long the output would be if it ended here.
    pub(crate) fn finished_len(&self) -> usize {
        self.output.len() + self.held_count + FLUSHED_BYTES - 1
    }

    /// Ends the output, and gives all of it.
    pub fn finish(&mut self) -> &[u8] {
        for _ in 0..FLUSHED_BYTES {
            self.shift_low();
        }

        &self.output
    }

    #[inline(always)]
    pub fn encode(&mut self, probability: &mut Probability, bit: u32) {
        let chance = u32::from(*probability);
        let bound = (self.range >> PROBABILITY_BITS) * chance;
        // Masks in place of branches: the bits of packed data cannot be predicted.
        let if_one = 0u32.wrapping_sub(bit);
        self.low += u64::from(bound & if_one);
        self.range = (self.range.wrapping_sub(bound) & if_one) | (bound & !if_one);

        let target = LEAST_ONE_TARGET + (!if_one & (CERTAIN - LEAST_ONE_TARGET));
        *probability = (chance as i32 + ((target as i32 - chance as i32) >> ADAPTATION)) as Probability;
        self.renormalize();
    }

    /// Writes the lowest `count` bits of `value` as they are, highest first.
    pub(crate) fn encode_evenly(&mut self, value: u32, count: u32) {
        for shift in (0..count).rev() {
            self.range >>= 1;
            self.low += u64::from(self.range & 0u32.wrapping_sub((value >> shift) & 1));
            self.renormalize();
        }
    }

    #[inline(always)]
    fn renormalize(&mut self) {
        if self.range < SMALLEST_RANGE {
            self.range <<= u8::BITS;
            self.shift_low();
        }
    }

    #[inline]
    fn shift_low(&mut self) {
        let carry = (self.low >> u32::BITS) as u8;

        let top_byte = (self.low as u32 >> 24) as u8;
        // A byte of 0xFF could still be changed by a later carry, so it has to wait.
        if top_byte != CARRY_BYTE || carry != 0 {
            self.output.push(self.held_byte.wrapping_add(carry));
            let settled = self.output.len() + self.held_count - 1;
            self.output.resize(settled, CARRY_BYTE.wrapping_add(carry));
            self.held_count = 0;
            self.held_byte = top_byte;
        }

        self.held_count += 1;
        self.low = u64::from((self.low as u32) << u8::BITS);
    }
}
