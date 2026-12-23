//! Symbols coded as walks down a binary tree with one probability per node. Node 1 is the
//! root, and the children of node `n` are `2n` and `2n + 1`.

use std::hint::select_unpredictable;

use crate::price::{Price, price_of_bit, price_of_one, price_of_zero};
use crate::range::{Probability, RangeEncoder};
use crate::range_decoder::RangeDecoder;

pub(crate) fn encode_symbol(coder: &mut RangeEncoder, nodes: &mut [Probability], symbol: u32) {
    let mut node = 1;

    for shift in (0..nodes.len().ilog2()).rev() {
        let bit = (symbol >> shift) & 1;
        coder.encode(&mut nodes[node], bit);
        node = (node << 1) | bit as usize;
    }
}

/// Both children of a node are loaded before it is known which one is needed. Otherwise every
/// bit would have to wait for the memory.
#[inline(always)]
pub(crate) fn decode_symbol<const COUNT: usize>(coder: &mut RangeDecoder, nodes: &mut [Probability; COUNT]) -> usize {
    let mut node = 1;
    let mut chance = nodes[node];

    for _ in 1..COUNT.ilog2() {
        let [if_zero, if_one] = nodes.as_chunks().0[node % (COUNT / 2)];
        let is_one = coder.decode_unguessed(chance, &mut nodes[node % COUNT]);
        chance = select_unpredictable(is_one, if_one, if_zero);
        node = 2 * node + usize::from(is_one);
    }

    let is_one = coder.decode_unguessed(chance, &mut nodes[node % COUNT]);

    2 * node + usize::from(is_one) - COUNT
}

/// Fills `prices` with the price of every symbol of the tree.
pub(crate) fn price_symbols(nodes: &[Probability], prices: &mut [Price]) {
    let count = nodes.len();
    prices[0] = 0;

    let mut width = 1;
    while width < count {
        for index in (0..width).rev() {
            let spent = prices[index];
            let node = nodes[width + index];
            prices[2 * index] = spent + price_of_zero(node);
            prices[2 * index + 1] = spent + price_of_one(node);
        }

        width *= 2;
    }
}

/// The nodes a value coded lowest bit first passes through, each with the bit taken there.
fn reversed_walk(value: u32, bit_count: u32) -> impl Iterator<Item = (usize, u32)> {
    let mut node = 1;

    (0..bit_count).map(move |shift| {
        let bit = (value >> shift) & 1;
        let step = (node, bit);
        node = (node << 1) | bit as usize;

        step
    })
}

pub(crate) fn encode_reversed(coder: &mut RangeEncoder, nodes: &mut [Probability], (value, bit_count): (u32, u32)) {
    for (node, bit) in reversed_walk(value, bit_count) {
        coder.encode(&mut nodes[node], bit);
    }
}

#[inline(always)]
pub(crate) fn decode_reversed(coder: &mut RangeDecoder, nodes: &mut [Probability], bit_count: u32) -> u32 {
    let mut node = 1;
    let mut value = 0;

    for shift in 0..bit_count {
        let probability = &mut nodes[node];
        let is_one = coder.decode_unguessed(*probability, probability);
        value |= u32::from(is_one) << shift;
        node = 2 * node + usize::from(is_one);
    }

    value
}

pub(crate) fn price_reversed(nodes: &[Probability], (value, bit_count): (u32, u32)) -> Price {
    reversed_walk(value, bit_count).map(|(node, bit)| price_of_bit(nodes[node], bit)).sum()
}
