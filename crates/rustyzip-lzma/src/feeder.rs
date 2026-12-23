use std::ops::Range;
use std::sync::Arc;

use crate::arena::{Arena, ArenaPool};
use crate::line::{Line, StopOnPanic};
use crate::repeats::{Repeat, RepeatFinder};
use crate::runs::{Run, RunCutter, cut_evenly};
use crate::section::{Section, Site};
use crate::stream::{Piece, StreamSettings, Supply};

/// While threads still work on one arena, the next is filled.
pub(crate) const ARENA_COUNT: usize = 2;

/// Reads the data arena by arena, finds its far repeats, and queues it section by section.
pub(crate) struct Feeder<'a, S: Supply> {
    settings: &'a StreamSettings,
    line: &'a Line<S::Note, S::Error>,
    supply: S,
    pool: ArenaPool,
    last: Option<Filled>,
    cutter: RunCutter,
    finder: RepeatFinder,
    /// How much data came before, and how much of it was not in small blocks.
    position: u64,
    large_position: u64,
    small: SmallBlocks<S::Note>,
}

struct Filled {
    arena: Arc<Arena>,
    end: usize,
}

/// Whole blocks of no more than a section, which are not worth a job each.
struct SmallBlocks<N> {
    sections: Vec<Arc<Section>>,
    pieces: Vec<Piece<N>>,
    size: usize,
}

impl<N> SmallBlocks<N> {
    const NONE: Self = Self { sections: Vec::new(), pieces: Vec::new(), size: 0 };

    fn add(&mut self, section: Section, ending: Option<N>) {
        let length = section.site.range.len();
        self.size += length;
        self.sections.push(Arc::new(section));
        self.pieces.push(Piece { length, ending });
    }

    fn send<E>(&mut self, line: &Line<N, E>) {
        let Self { sections, pieces, .. } = std::mem::replace(self, Self::NONE);
        if !sections.is_empty() {
            line.push_ready(sections, pieces);
        }
    }
}

impl<'a, S: Supply> Feeder<'a, S> {
    pub fn new(settings: &'a StreamSettings, line: &'a Line<S::Note, S::Error>, supply: S) -> Self {
        let arena_size = settings.reach + settings.batch;

        Self {
            settings,
            line,
            supply,
            pool: ArenaPool::new(ARENA_COUNT, arena_size),
            last: None,
            cutter: RunCutter::new(settings.block, settings.reach),
            finder: RepeatFinder::new(settings.repeats, (settings.reach, arena_size), settings.threads),
            position: 0,
            large_position: 0,
            small: SmallBlocks::NONE,
        }
    }

    pub fn run(mut self) {
        let _guard = StopOnPanic(self.line);
        match self.feed() {
            Ok(()) => self.line.close(),
            Err(error) => self.line.fail(error),
        }
    }

    fn feed(&mut self) -> Result<(), S::Error> {
        loop {
            let mut space = self.pool.take();

            if self.line.is_stopped() {
                return Ok(());
            }

            self.bring_history(&mut space);

            let pieces = self.supply.fill(&mut space[self.settings.reach..])?;
            if pieces.is_empty() {
                return Ok(());
            }

            let runs = self.cutter.cut(pieces, self.settings.reach);
            let arena = Arc::new(self.pool.seal(space));
            let end = runs.last().map_or(self.settings.reach, |run| run.range.end);
            self.last = Some(Filled { arena: arena.clone(), end });

            for run in runs {
                self.queue(&arena, run);
            }

            self.small.send(self.line);
        }
    }

    /// Copies the data that new data may refer back to.
    fn bring_history(&self, space: &mut [u8]) {
        let Some(Filled { arena, end }) = &self.last else {
            return;
        };

        let history = self.cutter.history();
        let start = self.settings.reach;
        space[start - history..start].copy_from_slice(&arena[end - history..*end]);
    }

    fn queue(&mut self, arena: &Arc<Arena>, run: Run<S::Note>) {
        let window = run.range.start - run.history..run.range.end;
        let repeats = self.finder.find(&arena[window.clone()], run.history, self.position - run.history as u64);
        self.position += run.range.len() as u64;

        let is_small = run.history == 0 && run.is_block_complete && run.range.len() <= self.settings.section;
        let site = Site {
            arena: arena.clone(),
            range: run.history..window.len(),
            window,
            position: 0,
            is_window_complete: run.is_block_complete,
        };

        if is_small && !run.range.is_empty() {
            self.queue_small(Section::new(site, repeats), run.ending);
        } else {
            self.queue_large(site, &repeats, run.ending);
        }
    }

    fn queue_small(&mut self, section: Section, ending: Option<S::Note>) {
        self.small.add(section, ending);

        if self.small.size >= self.settings.section {
            self.small.send(self.line);
        }
    }

    /// Queues the part `whole.range` of a block, cut into sections.
    fn queue_large(&mut self, whole: Site, repeats: &[Repeat], ending: Option<S::Note>) {
        self.small.send(self.line);
        let mut ending = ending;
        let is_woven = self.settings.parsing.needs_trees();
        let position = self.large_position - whole.range.start as u64;

        for range in cut_evenly(whole.range.clone(), self.settings.section) {
            let piece = Piece { length: range.len(), ending: ending.take_if(|_| range.end == whole.range.end) };
            let repeats = repeats_within(repeats, &range);
            let section = Arc::new(Section::new(Site { range, position, ..whole.clone() }, repeats));

            if is_woven {
                self.line.push_woven(section, piece);
            } else {
                self.line.push_ready(vec![section], vec![piece]);
            }
        }

        self.large_position += whole.range.len() as u64;

        if let Some(ending) = ending {
            self.line.push_ending(ending);
        }
    }
}

/// The parts of `repeats`, which are in order, that lie inside `range`.
fn repeats_within(repeats: &[Repeat], range: &Range<usize>) -> Vec<Repeat> {
    let first = repeats.partition_point(|repeat| repeat.end() <= range.start);

    repeats[first..].iter().map_while(|repeat| repeat.within(range.start, range.end)).collect()
}
