use std::hint::select_unpredictable;

use crate::Damaged;
use crate::range::{ADAPTATION, CERTAIN, LEAST_ONE_TARGET, PROBABILITY_BITS, Probability, SMALLEST_RANGE};

/// Turns what a [`RangeEncoder`](crate::RangeEncoder) wrote back into bits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RangeDecoder<'p> {
    range: u32,
    code: u32,
    packed: &'p [u8],
    position: usize,
}

impl<'p> RangeDecoder<'p> {
    pub const START_SIZE: usize = 5;

    /// Fails unless the first byte is zero, as encoders always make it.
    pub fn new(packed: &'p [u8]) -> Result<Self, Damaged> {
        if packed.first() != Some(&0) {
            return Err(Damaged);
        }

        let mut decoder = Self { range: u32::MAX, code: 0, packed, position: 0 };

        for _ in 0..Self::START_SIZE {
            decoder.shift_in_byte();
        }

        Ok(decoder)
    }

    /// Goes on in `packed`, which starts with the first byte that was not read yet.
    pub fn continue_in(self, packed: &[u8]) -> RangeDecoder<'_> {
        RangeDecoder { packed, position: 0, ..self }
    }

    /// How many bytes were read. After the end of damaged data that is more than there are.
    #[inline(always)]
    pub fn position(&self) -> usize {
        self.position
    }

    /// Whether the data ends here, as every end that was written by an encoder does.
    pub fn is_finished(mut self) -> bool {
        self.renormalize();

        self.code == 0 && self.position == self.packed.len()
    }

    #[inline(always)]
    fn renormalize(&mut self) {
        if self.range < SMALLEST_RANGE {
            self.range <<= u8::BITS;
            self.shift_in_byte();
        }
    }

    /// Past the end there are zeros.
    #[inline(always)]
    fn shift_in_byte(&mut self) {
        let byte = self.packed.get(self.position).copied().unwrap_or(0);
        self.code = (self.code << u8::BITS) | u32::from(byte);
        self.position += 1;
    }

    /// The next bit, for bits that the processor can often guess.
    #[inline(always)]
    pub fn decode(&mut self, probability: &mut Probability) -> bool {
        self.renormalize();
        let chance = u32::from(*probability);

        let bound = (self.range >> PROBABILITY_BITS) * chance;
        if self.code < bound {
            self.range = bound;
            *probability = adapted(chance, CERTAIN);

            return false;
        }

        self.range -= bound;
        self.code -= bound;
        *probability = adapted(chance, LEAST_ONE_TARGET);

        true
    }

    /// The next bit without any branch, for the bits of symbols. `chance` is the value of
    /// `probability`, which the caller could load while the bit before was decoded.
    #[inline(always)]
    pub fn decode_unguessed(&mut self, chance: Probability, probability: &mut Probability) -> bool {
        self.renormalize();
        let chance = u32::from(chance);
        let bound = (self.range >> PROBABILITY_BITS) * chance;
        let is_zero = self.split_range(bound, self.range.wrapping_sub(bound));
        *probability = adapted(chance, select_unpredictable(is_zero, CERTAIN, LEAST_ONE_TARGET));

        !is_zero
    }

    /// Goes on in the part of the range that the code is in, and tells whether that is the lower one.
    #[inline(always)]
    fn split_range(&mut self, lower: u32, upper: u32) -> bool {
        let (rest, is_in_lower) = self.code.overflowing_sub(lower);
        self.range = select_unpredictable(is_in_lower, lower, upper);
        self.code = select_unpredictable(is_in_lower, self.code, rest);

        is_in_lower
    }

    /// `count` bits that were written as they are, highest first.
    #[inline(always)]
    pub fn decode_evenly(&mut self, count: u32) -> u32 {
        let mut value = 0;

        for _ in 0..count {
            self.renormalize();
            let half = self.range >> 1;
            let is_zero = self.split_range(half, half);
            value = 2 * value + u32::from(!is_zero);
        }

        value
    }
}

#[inline(always)]
fn adapted(chance: u32, target: u32) -> Probability {
    (chance as i32 + ((target as i32 - chance as i32) >> ADAPTATION)) as Probability
}
