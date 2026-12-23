use std::collections::VecDeque;
use std::sync::Arc;

use crate::section::{SHARE_BITS, Section};
use crate::trees::Roots;

const SHARE_COUNT: usize = 1 << SHARE_BITS;

/// Which strings go into the shared trees next. Every share of the trees must take the sections
/// in order, but does not have to wait for the other shares.
pub(crate) struct Weave {
    /// The sections that some share has yet to walk.
    sections: VecDeque<Woven>,
    /// The number of the first of them.
    first: usize,
    next_to_index: usize,
    shares: Vec<ShareState>,
    most_ahead: usize,
}

struct Woven {
    job: usize,
    section: Arc<Section>,
    is_indexed: bool,
    walks_left: usize,
}

struct ShareState {
    /// The number of the section to walk next.
    next: usize,
    /// Away while a thread walks with them.
    roots: Option<Roots>,
}

/// What to do for the trees.
pub(crate) enum Errand {
    Index { number: usize, section: Arc<Section> },
    Walk(Walk),
}

pub(crate) struct Walk {
    pub section: Arc<Section>,
    pub share: usize,
    pub roots: Roots,
}

impl Weave {
    /// No share gets `most_ahead` sections ahead of another.
    pub fn new(tree_bits: u32, most_ahead: usize) -> Self {
        let shares = (0..SHARE_COUNT).map(|_| ShareState { next: 0, roots: Some(Roots::new(tree_bits, SHARE_BITS)) });

        Self { sections: VecDeque::new(), first: 0, next_to_index: 0, shares: shares.collect(), most_ahead }
    }

    pub fn push(&mut self, job: usize, section: Arc<Section>) {
        self.sections.push_back(Woven { job, section, is_indexed: false, walks_left: SHARE_COUNT });
    }

    pub fn clear(&mut self) {
        self.sections.clear();
    }

    /// Only looks at jobs before `job_limit`.
    pub fn next_errand(&mut self, job_limit: usize) -> Option<Errand> {
        self.next_index(job_limit).or_else(|| self.next_walk())
    }

    fn next_index(&mut self, job_limit: usize) -> Option<Errand> {
        let number = self.next_to_index;
        let ahead = number - self.first;
        let woven = self.sections.get(ahead).filter(|woven| ahead < self.most_ahead && woven.job < job_limit)?;
        self.next_to_index += 1;

        Some(Errand::Index { number, section: woven.section.clone() })
    }

    fn next_walk(&mut self) -> Option<Errand> {
        let is_indexed = |next: usize| self.sections.get(next - self.first).is_some_and(|woven| woven.is_indexed);
        let share = (0..SHARE_COUNT)
            .filter(|share| self.shares[*share].roots.is_some() && is_indexed(self.shares[*share].next))
            .min_by_key(|share| self.shares[*share].next)?;
        let section = self.sections[self.shares[share].next - self.first].section.clone();
        let roots = self.shares[share].roots.take()?;

        Some(Errand::Walk(Walk { section, share, roots }))
    }

    pub fn finish_index(&mut self, number: usize) {
        self.sections[number - self.first].is_indexed = true;
    }

    /// Returns the section and its job once no share has to walk it any more.
    pub fn finish_walk(&mut self, walk: Walk) -> Option<(usize, Arc<Section>)> {
        let state = &mut self.shares[walk.share];
        let woven = &mut self.sections[state.next - self.first];
        woven.walks_left -= 1;
        state.next += 1;
        state.roots = Some(walk.roots);

        let is_first_done = self.sections.front().is_some_and(|woven| woven.walks_left == 0);
        if !is_first_done {
            return None;
        }

        self.first += 1;

        self.sections.pop_front().map(|woven| (woven.job, woven.section))
    }
}
