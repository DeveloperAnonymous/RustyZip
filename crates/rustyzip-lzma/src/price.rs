use crate::range::{CERTAIN, PROBABILITY_BITS, Probability};

/// The cost of coding something, in sixteenths of a bit.
pub(crate) type Price = u32;

pub(crate) const PRICE_BITS: u32 = 4;
pub(crate) const UNREACHED: Price = 1 << 30;

const INDEX_SHIFT: u32 = 4;
const TABLE_SIZE: usize = (CERTAIN >> INDEX_SHIFT) as usize;
const ROUNDING: u32 = 15;

static PRICES: [u8; TABLE_SIZE] = build_prices();

/// `-log2` of each probability, by repeated squaring, as every LZMA encoder does it.
const fn build_prices() -> [u8; TABLE_SIZE] {
    let mut prices = [0; TABLE_SIZE];

    let mut index = 0;
    while index < TABLE_SIZE {
        let middle = ((index as u32) << INDEX_SHIFT) + (1 << (INDEX_SHIFT - 1));
        prices[index] = ((PROBABILITY_BITS << PRICE_BITS) - ROUNDING - scaled_log2(middle)) as u8;
        index += 1;
    }

    prices
}

const fn scaled_log2(value: u32) -> u32 {
    let mut square = value;
    let mut bits = 0;

    let mut round = 0;
    while round < PRICE_BITS {
        square *= square;
        bits <<= 1;

        while square >= 1 << 16 {
            square >>= 1;
            bits += 1;
        }

        round += 1;
    }

    bits
}

#[inline(always)]
fn look_up(probability: u32) -> Price {
    Price::from(PRICES[(probability >> INDEX_SHIFT) as usize % TABLE_SIZE])
}

#[inline(always)]
pub(crate) fn price_of_zero(probability: Probability) -> Price {
    look_up(u32::from(probability))
}

#[inline(always)]
pub(crate) fn price_of_one(probability: Probability) -> Price {
    look_up(u32::from(probability) ^ (CERTAIN - 1))
}

#[inline(always)]
pub(crate) fn price_of_bit(probability: Probability, bit: u32) -> Price {
    look_up(u32::from(probability) ^ (0u32.wrapping_sub(bit) & (CERTAIN - 1)))
}

pub(crate) const fn price_of_even_bits(count: u32) -> Price {
    count << PRICE_BITS
}
