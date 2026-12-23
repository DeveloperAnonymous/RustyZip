//! Cuts data so that each part of it fills a block.

use super::super::read_ahead::ChunkReader;
use crate::error::Result;

const BLOCK_SIZE_UNIT: usize = 100_000;
/// This much of a block stays free.
const RESERVE: usize = 19;
/// So many equal bytes and more are stored as four of them and a count.
const SHORTEST_COUNTED_RUN: usize = 4;
const COUNTED_RUN_SIZE: usize = 5;
const LONGEST_RUN: usize = 255;
const READ_SIZE: usize = 1 << 20;

pub(super) struct BlockCutter {
    /// How much a block takes.
    room: usize,
    waiting: Vec<u8>,
    /// How much of the waiting data is counted, up to the end of a run of equal bytes.
    counted: usize,
    /// How much of a block the counted data takes.
    size: usize,
}

impl BlockCutter {
    pub fn new(block_size: u8) -> Self {
        let room = BLOCK_SIZE_UNIT * usize::from(block_size) - RESERVE;

        Self { room, waiting: Vec::new(), counted: 0, size: 0 }
    }

    /// The data of the next block. There is none at the end.
    pub fn next_block(&mut self, data: &mut ChunkReader) -> Result<Vec<u8>> {
        while !self.count_runs() {
            let more = data.block(READ_SIZE)?;
            if more.is_empty() {
                self.counted = self.waiting.len();
                break;
            }

            self.waiting.extend_from_slice(&more);
        }

        let rest = self.waiting.split_off(self.counted);
        self.counted = 0;
        self.size = 0;

        Ok(std::mem::replace(&mut self.waiting, rest))
    }

    /// Counts what is waiting. Tells whether that is enough for a block.
    fn count_runs(&mut self) -> bool {
        while self.size < self.room {
            let rest = &self.waiting[self.counted..];
            let Some(length) = first_run(&rest[..rest.len().min(LONGEST_RUN)]) else {
                return false;
            };

            self.counted += length;
            self.size += if length < SHORTEST_COUNTED_RUN { length } else { COUNTED_RUN_SIZE };
        }

        true
    }
}

/// How many bytes at the start of `data` are equal, unless they may go on behind its end.
#[inline(always)]
fn first_run(data: &[u8]) -> Option<usize> {
    let first = *data.first()?;
    if data.get(1).is_some_and(|second| *second != first) {
        return Some(1);
    }

    let end = data.iter().position(|byte| *byte != first);

    end.or((data.len() == LONGEST_RUN).then_some(LONGEST_RUN))
}
