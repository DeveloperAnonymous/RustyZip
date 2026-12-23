use std::hint::select_unpredictable;

use crate::Properties;
use crate::price::{Price, price_of_bit};
use crate::range::{EVEN_ODDS, Probability, RangeEncoder};
use crate::range_decoder::RangeDecoder;
use crate::tree_coder::decode_symbol;

const TREE_SIZE: usize = 0x300;
const PLAIN_NODES: usize = 0x100;
const MATCHED_OFFSET: u32 = 0x100;
const TOP_BIT: u32 = 0x100;

/// Codes single bytes, with statistics chosen by the byte before and the position.
#[derive(Clone)]
pub(crate) struct LiteralCoder {
    trees: Vec<[Probability; TREE_SIZE]>,
    properties: Properties,
}

/// A byte about to be coded, and what is known at that point.
#[derive(Clone, Copy)]
pub(crate) struct Literal {
    pub byte: u8,
    pub context: LiteralContext,
}

#[derive(Clone, Copy)]
pub(crate) struct LiteralContext {
    pub previous: u8,
    /// The byte the last match would have continued with. It is only used right after a match,
    /// when it is almost certainly wrong.
    pub matched: Option<u8>,
    pub position: usize,
}

impl LiteralCoder {
    pub fn new(properties: Properties) -> Self {
        let count = 1 << (properties.literal_context_bits + properties.literal_position_bits);

        Self { trees: vec![[EVEN_ODDS; TREE_SIZE]; count], properties }
    }

    pub fn copy_from(&mut self, other: &LiteralCoder) {
        self.trees.copy_from_slice(&other.trees);
    }

    #[inline(always)]
    fn tree_of(&self, context: LiteralContext) -> usize {
        let Properties { literal_context_bits, literal_position_bits, .. } = self.properties;
        let place = context.position & ((1 << literal_position_bits) - 1);
        let kind = usize::from(context.previous) >> (u8::BITS - literal_context_bits);

        (place << literal_context_bits) + kind
    }

    #[inline]
    pub fn encode(&mut self, coder: &mut RangeEncoder, literal: Literal) {
        let tree = self.tree_of(literal.context);
        let nodes = &mut self.trees[tree];
        match literal.context.matched {
            Some(matched) => {
                walk_matched(literal.byte, matched, |node, bit| coder.encode(&mut nodes[node % TREE_SIZE], bit));
            }
            None => walk_plain(literal.byte, |node, bit| coder.encode(&mut nodes[node % PLAIN_NODES], bit)),
        }
    }

    #[inline(always)]
    pub fn decode(&mut self, coder: &mut RangeDecoder, context: LiteralContext) -> u8 {
        let tree = self.tree_of(context);
        let nodes = &mut self.trees[tree];
        match context.matched {
            Some(matched) => decode_matched(coder, nodes, matched),
            None => decode_symbol(coder, plain_nodes(nodes)) as u8,
        }
    }

    #[inline]
    pub fn price(&self, literal: Literal) -> Price {
        let nodes = &self.trees[self.tree_of(literal.context)];
        let mut price = 0;
        match literal.context.matched {
            Some(matched) => {
                walk_matched(literal.byte, matched, |node, bit| price += price_of_bit(nodes[node % TREE_SIZE], bit));
            }
            None => walk_plain(literal.byte, |node, bit| price += price_of_bit(nodes[node % PLAIN_NODES], bit)),
        }

        price
    }
}

#[inline(always)]
fn walk_plain(byte: u8, mut visit: impl FnMut(usize, u32)) {
    let mut symbol = u32::from(byte) | TOP_BIT;

    for _ in 0..u8::BITS {
        visit((symbol >> u8::BITS) as usize, (symbol >> 7) & 1);
        symbol <<= 1;
    }
}

/// As long as the coded bits agree with `matched`, its next bit picks which statistics to use.
#[inline(always)]
fn walk_matched(byte: u8, matched: u8, mut visit: impl FnMut(usize, u32)) {
    let mut symbol = u32::from(byte) | TOP_BIT;
    let mut expected = u32::from(matched);
    let mut offset = MATCHED_OFFSET;

    for _ in 0..u8::BITS {
        expected <<= 1;
        visit((offset + (expected & offset) + (symbol >> u8::BITS)) as usize, (symbol >> 7) & 1);
        symbol <<= 1;
        offset &= !(expected ^ symbol);
    }
}

#[inline(always)]
fn plain_nodes(nodes: &mut [Probability; TREE_SIZE]) -> &mut [Probability; PLAIN_NODES] {
    nodes.first_chunk_mut().expect("the plain nodes come first")
}

/// The way of [`walk_matched`], when only `matched` is known. What comes after each bit is loaded
/// for both of its values, as in [`decode_symbol`].
#[inline(always)]
fn decode_matched(coder: &mut RangeDecoder, nodes: &mut [Probability; TREE_SIZE], matched: u8) -> u8 {
    let mut expected = usize::from(matched) << 1;
    let mut symbol = 1;
    let mut offset = MATCHED_OFFSET as usize;
    let mut node = offset + (expected & offset) + symbol;
    let mut chance = nodes[node];

    for _ in 1..u8::BITS {
        let offset_if_one = expected & offset;
        let offset_if_zero = offset - offset_if_one;
        expected <<= 1;
        let if_zero = offset_if_zero + (expected & offset_if_zero) + 2 * symbol;
        let if_one = offset_if_one + (expected & offset_if_one) + 2 * symbol + 1;
        let chances = [nodes[if_zero], nodes[if_one]];

        let is_one = coder.decode_unguessed(chance, &mut nodes[node]);
        chance = select_unpredictable(is_one, chances[1], chances[0]);
        node = select_unpredictable(is_one, if_one, if_zero);
        offset = select_unpredictable(is_one, offset_if_one, offset_if_zero);
        symbol = 2 * symbol + usize::from(is_one);
    }

    let is_one = coder.decode_unguessed(chance, &mut nodes[node]);

    (2 * symbol + usize::from(is_one)) as u8
}
