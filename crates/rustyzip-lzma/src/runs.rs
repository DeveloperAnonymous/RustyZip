use std::ops::Range;

use crate::stream::Piece;

/// Histories and sections start at multiples of this in their block, since statistics depend on
/// the lowest bits of a position.
pub(crate) const ALIGNMENT: usize = 1 << 16;

/// Data of a single block, or as much of it as lies in one arena.
#[derive(PartialEq, Eq, Debug)]
pub(crate) struct Run<N> {
    pub range: Range<usize>,
    /// How much data before `range` belongs to the same block.
    pub history: usize,
    pub is_block_complete: bool,
    /// The note about the stream that ends with this run.
    pub ending: Option<N>,
}

/// Cuts data into runs, and keeps track of the current block from one arena to the next.
pub(crate) struct RunCutter {
    block: usize,
    /// How far back data may refer.
    reach: usize,
    /// How much of the current block has been cut already.
    block_position: usize,
}

impl RunCutter {
    pub fn new(block: usize, reach: usize) -> Self {
        Self { block, reach, block_position: 0 }
    }

    /// How much of the current block new data may refer back to. That is nothing where no multiple
    /// of [`ALIGNMENT`] lies within the reach.
    pub fn history(&self) -> usize {
        let start = self.block_position.saturating_sub(self.reach).next_multiple_of(ALIGNMENT);

        self.block_position.saturating_sub(start)
    }

    /// Cuts pieces that lie behind each other from `start` on. No run has data of two pieces.
    pub fn cut<N>(&mut self, pieces: Vec<Piece<N>>, start: usize) -> Vec<Run<N>> {
        let mut runs = Vec::new();
        let mut start = start;

        for Piece { length, ending } in pieces {
            runs.extend(self.cut_piece(start..start + length, ending));
            start += length;
        }

        runs
    }

    fn cut_piece<N>(&mut self, range: Range<usize>, ending: Option<N>) -> Vec<Run<N>> {
        let mut runs = Vec::new();

        let mut rest = range;
        while !rest.is_empty() {
            let history = self.history();
            let room = self.block - self.block_position;
            let is_block_complete = rest.len() >= room;
            let end = if is_block_complete { rest.start + room } else { rest.end };
            self.block_position = if is_block_complete { 0 } else { self.block_position + rest.len() };
            runs.push(Run { range: rest.start..end, history, is_block_complete, ending: None });
            rest.start = end;
        }

        if ending.is_some() {
            self.end_stream(&mut runs, rest.end, ending);
        }

        runs
    }

    fn end_stream<N>(&mut self, runs: &mut Vec<Run<N>>, at: usize, ending: Option<N>) {
        if runs.is_empty() {
            runs.push(Run { range: at..at, history: self.history(), is_block_complete: true, ending: None });
        }

        if let Some(last) = runs.last_mut() {
            last.is_block_complete = true;
            last.ending = ending;
        }

        self.block_position = 0;
    }
}

/// Cuts `range` into parts of nearly equal size, none larger than `most`.
pub(crate) fn cut_evenly(range: Range<usize>, most: usize) -> impl Iterator<Item = Range<usize>> {
    let count = range.len().div_ceil(most).max(1);
    let size = range.len().div_ceil(count).next_multiple_of(ALIGNMENT).max(ALIGNMENT);

    range.clone().step_by(size).map(move |start| start..range.end.min(start + size))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 10 * ALIGNMENT;

    fn piece(length: usize, ending: Option<char>) -> Piece<char> {
        Piece { length, ending }
    }

    #[test]
    fn a_block_goes_on_in_the_next_piece_and_the_next_arena() {
        let mut cutter = RunCutter::new(usize::MAX, 2 * ALIGNMENT + 1);
        let first = cutter.cut(vec![piece(5 * ALIGNMENT, None)], 100);
        assert_eq!(
            first,
            [Run { range: 100..100 + 5 * ALIGNMENT, history: 0, is_block_complete: false, ending: None }]
        );
        assert_eq!(cutter.history(), 2 * ALIGNMENT);

        let second = cutter.cut(vec![piece(7, None), piece(5, Some('a')), piece(9, Some('b'))], 100);
        assert_eq!(
            second,
            [
                Run { range: 100..107, history: 2 * ALIGNMENT, is_block_complete: false, ending: None },
                Run { range: 107..112, history: ALIGNMENT + 7, is_block_complete: true, ending: Some('a') },
                Run { range: 112..121, history: 0, is_block_complete: true, ending: Some('b') },
            ]
        );
        assert_eq!(cutter.history(), 0);
    }

    #[test]
    fn a_short_reach_may_leave_no_history() {
        for (reach, history) in
            [(4999, 0), (5000, 5000), (ALIGNMENT + 4999, 5000), (ALIGNMENT + 5000, ALIGNMENT + 5000)]
        {
            let mut cutter = RunCutter::new(usize::MAX, reach);
            cutter.cut(vec![piece(ALIGNMENT + 5000, None)], 0);

            assert_eq!(cutter.history(), history, "within {reach} bytes");
        }
    }

    #[test]
    fn long_streams_are_cut_into_blocks() {
        let mut cutter = RunCutter::new(BLOCK, usize::MAX);
        cutter.cut(vec![piece(BLOCK - 3, None)], 0);
        let runs = cutter.cut(vec![piece(BLOCK + 5, Some('a'))], 0);
        let cuts: Vec<_> = runs.iter().map(|run| (run.range.clone(), run.is_block_complete, run.ending)).collect();

        assert_eq!(cuts, [(0..3, true, None), (3..BLOCK + 3, true, None), (BLOCK + 3..BLOCK + 5, true, Some('a'))]);
    }

    #[test]
    fn a_stream_may_end_without_more_data() {
        let mut cutter = RunCutter::new(BLOCK, usize::MAX);
        cutter.cut(vec![piece(3, None)], 0);
        let runs = cutter.cut(vec![piece(0, Some('a'))], 5);

        assert_eq!(runs, [Run { range: 5..5, history: 3, is_block_complete: true, ending: Some('a') }]);
    }

    #[test]
    fn parts_are_even_and_aligned() {
        let parts: Vec<_> = cut_evenly(ALIGNMENT..10 * ALIGNMENT + 5, 4 * ALIGNMENT).collect();

        assert_eq!(parts, [ALIGNMENT..5 * ALIGNMENT, 5 * ALIGNMENT..9 * ALIGNMENT, 9 * ALIGNMENT..10 * ALIGNMENT + 5]);
        assert_eq!(cut_evenly(5..5, ALIGNMENT).count(), 0);
    }
}
