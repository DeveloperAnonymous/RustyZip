//! What the recent distances of a model offer at a position.

use crate::bytes::{common_length, starts_alike};
use crate::length::SHORTEST_MATCH;
use crate::literal::{Literal, LiteralContext};
use crate::model::Recent;
use crate::state::State;

/// The length of the copy that starts at `position` and comes from `distance` back, or 0 if it
/// is too short to be coded.
#[inline(always)]
pub(crate) fn repeat_length(data: &[u8], (position, distance): (usize, u32), limit: usize) -> usize {
    let distance = distance as usize;

    let is_possible = distance <= position && limit >= SHORTEST_MATCH;
    if !is_possible || !starts_alike(data, position - distance, position) {
        return 0;
    }

    common_length(data, (position - distance, position), SHORTEST_MATCH..limit)
}

/// The index and length of the longest copy from a recent distance.
pub(crate) fn longest_recent(data: &[u8], recent: Recent, (position, limit): (usize, usize)) -> (usize, usize) {
    let mut best = (0, 0);

    for (index, distance) in recent.into_iter().enumerate() {
        let length = repeat_length(data, (position, distance), limit);
        if length > best.1 {
            best = (index, length);
        }
    }

    best
}

/// The byte that the newest distance would continue with.
#[inline(always)]
pub(crate) fn expected_byte(data: &[u8], position: usize, recent: Recent) -> Option<u8> {
    position.checked_sub(recent[0] as usize).map(|earlier| data[earlier])
}

#[inline(always)]
pub(crate) fn literal_at(data: &[u8], position: usize, (state, recent): (State, Recent)) -> Literal {
    let previous = if position == 0 { 0 } else { data[position - 1] };
    let matched = if state.follows_literal() { None } else { expected_byte(data, position, recent) };

    Literal { byte: data[position], context: LiteralContext { previous, matched, position } }
}
