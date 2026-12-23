use crate::price::{Price, price_of_one, price_of_zero};
use crate::range::{EVEN_ODDS, Probability, RangeEncoder};
use crate::range_decoder::RangeDecoder;
use crate::tree_coder::{decode_symbol, encode_symbol, price_symbols};

pub(crate) const SHORTEST_MATCH: usize = 2;
pub(crate) const LONGEST_MATCH: usize = SHORTEST_MATCH + LENGTH_COUNT - 1;
pub(crate) const MAX_POSITION_STATES: usize = 16;

const NEAR_COUNT: usize = 8;
const FAR_COUNT: usize = 256;
const LENGTH_COUNT: usize = 2 * NEAR_COUNT + FAR_COUNT;

/// Codes match lengths: 8 short and 8 medium ones per position state, and 256 long ones.
#[derive(Clone)]
pub(crate) struct LengthCoder {
    is_beyond_short: Probability,
    is_beyond_medium: Probability,
    short: [[Probability; NEAR_COUNT]; MAX_POSITION_STATES],
    medium: [[Probability; NEAR_COUNT]; MAX_POSITION_STATES],
    long: [Probability; FAR_COUNT],
}

impl LengthCoder {
    pub fn new() -> Self {
        Self {
            is_beyond_short: EVEN_ODDS,
            is_beyond_medium: EVEN_ODDS,
            short: [[EVEN_ODDS; NEAR_COUNT]; MAX_POSITION_STATES],
            medium: [[EVEN_ODDS; NEAR_COUNT]; MAX_POSITION_STATES],
            long: [EVEN_ODDS; FAR_COUNT],
        }
    }

    pub fn encode(&mut self, coder: &mut RangeEncoder, length: usize, position_state: usize) {
        let index = length - SHORTEST_MATCH;
        if index < NEAR_COUNT {
            coder.encode(&mut self.is_beyond_short, 0);

            return encode_symbol(coder, &mut self.short[position_state], index as u32);
        }

        coder.encode(&mut self.is_beyond_short, 1);

        let index = index - NEAR_COUNT;
        if index < NEAR_COUNT {
            coder.encode(&mut self.is_beyond_medium, 0);

            return encode_symbol(coder, &mut self.medium[position_state], index as u32);
        }

        coder.encode(&mut self.is_beyond_medium, 1);
        encode_symbol(coder, &mut self.long, (index - NEAR_COUNT) as u32);
    }

    #[inline(always)]
    pub fn decode(&mut self, coder: &mut RangeDecoder, position_state: usize) -> usize {
        if !coder.decode(&mut self.is_beyond_short) {
            return SHORTEST_MATCH + decode_symbol(coder, &mut self.short[position_state]);
        }

        if !coder.decode(&mut self.is_beyond_medium) {
            return SHORTEST_MATCH + NEAR_COUNT + decode_symbol(coder, &mut self.medium[position_state]);
        }

        SHORTEST_MATCH + 2 * NEAR_COUNT + decode_symbol(coder, &mut self.long)
    }
}

/// The price of every length in every position state.
pub(crate) struct LengthPrices {
    by_state: [[Price; LENGTH_COUNT]; MAX_POSITION_STATES],
}

impl LengthPrices {
    pub fn new() -> Self {
        Self { by_state: [[0; LENGTH_COUNT]; MAX_POSITION_STATES] }
    }

    #[inline(always)]
    pub fn of(&self, length: usize, position_state: usize) -> Price {
        self.by_state[position_state % MAX_POSITION_STATES][length - SHORTEST_MATCH]
    }

    pub fn refresh(&mut self, coder: &LengthCoder, position_states: usize) {
        let beyond_short = price_of_one(coder.is_beyond_short);
        let medium_base = beyond_short + price_of_zero(coder.is_beyond_medium);
        let long_base = beyond_short + price_of_one(coder.is_beyond_medium);
        let mut long = [0; FAR_COUNT];
        price_symbols(&coder.long, &mut long);

        for (state, prices) in self.by_state[..position_states].iter_mut().enumerate() {
            let (short, rest) = prices.split_at_mut(NEAR_COUNT);
            let (medium, far) = rest.split_at_mut(NEAR_COUNT);
            price_symbols(&coder.short[state], short);
            price_symbols(&coder.medium[state], medium);
            far.copy_from_slice(&long);
            raise(short, price_of_zero(coder.is_beyond_short));
            raise(medium, medium_base);
            raise(far, long_base);
        }
    }
}

fn raise(prices: &mut [Price], by: Price) {
    for price in prices {
        *price += by;
    }
}
