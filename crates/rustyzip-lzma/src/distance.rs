use crate::length::SHORTEST_MATCH;
use crate::price::{Price, price_of_even_bits};
use crate::range::{EVEN_ODDS, Probability, RangeEncoder};
use crate::range_decoder::RangeDecoder;
use crate::tree_coder::{
    decode_reversed, decode_symbol, encode_reversed, encode_symbol, price_reversed, price_symbols,
};

const LENGTH_CLASSES: usize = 4;
const SLOT_COUNT: usize = 64;
const FIRST_MODELLED_SLOT: u32 = 4;
const FIRST_FAR_SLOT: u32 = 14;
const NEAR_DISTANCES: usize = 128;
const ALIGN_BITS: u32 = 4;
const ALIGN_COUNT: usize = 1 << ALIGN_BITS;

/// Codes how far back a match reaches: a slot for the top two bits, then the bits below them.
#[derive(Clone)]
pub(crate) struct DistanceCoder {
    slots: [[Probability; SLOT_COUNT]; LENGTH_CLASSES],
    near: [Probability; NEAR_DISTANCES],
    align: [Probability; ALIGN_COUNT],
}

/// Short matches keep their own statistics, since they are only worth it from nearby.
#[inline(always)]
fn length_class(length: usize) -> usize {
    (length - SHORTEST_MATCH).min(LENGTH_CLASSES - 1)
}

#[inline(always)]
fn slot_of(offset: u32) -> u32 {
    if offset < FIRST_MODELLED_SLOT {
        return offset;
    }

    let top = offset.ilog2();

    (top << 1) | ((offset >> (top - 1)) & 1)
}

/// A slot from 4 up: how many bits follow it, and the offset they are added to.
#[inline(always)]
fn slot_details(slot: u32) -> (u32, u32) {
    let bit_count = (slot >> 1) - 1;

    (bit_count, (2 | (slot & 1)) << bit_count)
}

/// Where the tree of a near slot starts in the shared array.
#[inline(always)]
fn near_tree(slot: u32, base: u32) -> usize {
    (base - slot) as usize
}

impl DistanceCoder {
    pub fn new() -> Self {
        Self {
            slots: [[EVEN_ODDS; SLOT_COUNT]; LENGTH_CLASSES],
            near: [EVEN_ODDS; NEAR_DISTANCES],
            align: [EVEN_ODDS; ALIGN_COUNT],
        }
    }

    /// `distance` counts from 1, the byte just before.
    pub fn encode(&mut self, coder: &mut RangeEncoder, distance: u32, length: usize) {
        let offset = distance - 1;
        let slot = slot_of(offset);
        encode_symbol(coder, &mut self.slots[length_class(length)], slot);

        if slot < FIRST_MODELLED_SLOT {
            return;
        }

        let (bit_count, base) = slot_details(slot);
        let rest = offset - base;

        if slot < FIRST_FAR_SLOT {
            return encode_reversed(coder, &mut self.near[near_tree(slot, base)..], (rest, bit_count));
        }

        coder.encode_evenly(rest >> ALIGN_BITS, bit_count - ALIGN_BITS);
        encode_reversed(coder, &mut self.align, (rest % ALIGN_COUNT as u32, ALIGN_BITS));
    }

    /// Returns 0 for the largest offset, which stands for the end of the data.
    #[inline(always)]
    pub fn decode(&mut self, coder: &mut RangeDecoder, length: usize) -> u32 {
        let slot = decode_symbol(coder, &mut self.slots[length_class(length)]) as u32;
        if slot < FIRST_MODELLED_SLOT {
            return slot + 1;
        }

        let (bit_count, base) = slot_details(slot);

        if slot < FIRST_FAR_SLOT {
            return base + decode_reversed(coder, &mut self.near[near_tree(slot, base)..], bit_count) + 1;
        }

        let high = coder.decode_evenly(bit_count - ALIGN_BITS) << ALIGN_BITS;
        let low = decode_reversed(coder, &mut self.align, ALIGN_BITS);

        (base + high + low).wrapping_add(1)
    }
}

pub(crate) struct DistancePrices {
    slots: [[Price; SLOT_COUNT]; LENGTH_CLASSES],
    near: [[Price; NEAR_DISTANCES]; LENGTH_CLASSES],
    align: [Price; ALIGN_COUNT],
}

impl DistancePrices {
    pub fn new() -> Self {
        Self {
            slots: [[0; SLOT_COUNT]; LENGTH_CLASSES],
            near: [[0; NEAR_DISTANCES]; LENGTH_CLASSES],
            align: [0; ALIGN_COUNT],
        }
    }

    #[inline(always)]
    pub fn of(&self, distance: u32, length: usize) -> Price {
        let class = length_class(length);

        let offset = distance - 1;
        if (offset as usize) < NEAR_DISTANCES {
            return self.near[class][offset as usize];
        }

        self.slots[class][slot_of(offset) as usize % SLOT_COUNT] + self.align[offset as usize % ALIGN_COUNT]
    }

    pub fn refresh(&mut self, coder: &DistanceCoder) {
        for (value, price) in self.align.iter_mut().enumerate() {
            *price = price_reversed(&coder.align, (value as u32, ALIGN_BITS));
        }

        for (nodes, prices) in coder.slots.iter().zip(&mut self.slots) {
            price_symbols(nodes, prices);

            for slot in FIRST_FAR_SLOT..SLOT_COUNT as u32 {
                prices[slot as usize] += price_of_even_bits(slot_details(slot).0 - ALIGN_BITS);
            }
        }

        for offset in 0..NEAR_DISTANCES as u32 {
            let slot = slot_of(offset);
            let rest = price_below_slot(coder, offset, slot);

            for (near, slots) in self.near.iter_mut().zip(&self.slots) {
                near[offset as usize] = slots[slot as usize] + rest;
            }
        }
    }
}

fn price_below_slot(coder: &DistanceCoder, offset: u32, slot: u32) -> Price {
    if slot < FIRST_MODELLED_SLOT {
        return 0;
    }

    let (bit_count, base) = slot_details(slot);

    price_reversed(&coder.near[near_tree(slot, base)..], (offset - base, bit_count))
}
