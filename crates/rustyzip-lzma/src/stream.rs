use std::thread::scope;

use crate::encoder::SectionEncoder;
use crate::feeder::{ARENA_COUNT, Feeder};
use crate::line::{Line, StopOnPanic, Task};
use crate::repeats::{RepeatFinder, RepeatSearch};
use crate::section::{SHARE_BITS, Section};
use crate::trees::{Links, Roots, SearchLimits};
use crate::weave::{Errand, Walk, Weave};
use crate::{Cancelled, Properties};

/// How the encoder looks for matches and chooses between them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Parsing {
    /// Takes good matches as they come, after trying `depth` candidates for each.
    Quick { depth: u32 },
    /// Weighs all matches against each other. Those of `nice_length` bytes are taken at once.
    Optimal { nice_length: usize, depth: u32 },
}

impl Parsing {
    pub(crate) fn needs_trees(self) -> bool {
        matches!(self, Parsing::Optimal { .. })
    }
}

/// The most that a reach and a batch may add up to, since positions are numbers of 32 bits.
pub const LARGEST_WINDOW: usize = u32::MAX as usize;

/// How to turn data into LZMA2 streams.
#[derive(Clone, Debug)]
pub struct StreamSettings {
    pub properties: Properties,
    pub parsing: Parsing,
    /// The longest distance a match may have: the size of the decoder's dictionary.
    pub reach: usize,
    /// How much data the search trees may cover, a power of two. All matches within it are
    /// found, farther ones only if they are long. Sections must be much smaller.
    pub tree_span: usize,
    /// How many search trees there may be, a power of two. With fewer, more strings that have
    /// nothing in common share a tree, which takes longer.
    pub tree_count: usize,
    pub repeats: RepeatSearch,
    /// Streams start over after this many bytes, so that decoders can use several threads.
    pub block: usize,
    /// How much of a block one thread encodes at a time, a multiple of 64 KiB.
    pub section: usize,
    /// How much data is asked for at a time.
    pub batch: usize,
    pub threads: usize,
}

/// Gives the encoder its data.
pub trait Supply: Send {
    /// What the output has to know about a stream once it is complete.
    type Note: Send;
    type Error: From<Cancelled> + Send;

    /// Fills `space` from its start with the data that comes next, and says what it is. Pieces are
    /// encoded apart, though they may refer to those before them in their stream. No pieces mean
    /// that there is no more data.
    fn fill(&mut self, space: &mut [u8]) -> Result<Vec<Piece<Self::Note>>, Self::Error>;
}

impl<S: Supply> Supply for &mut S {
    type Note = S::Note;
    type Error = S::Error;

    fn fill(&mut self, space: &mut [u8]) -> Result<Vec<Piece<S::Note>>, S::Error> {
        (**self).fill(space)
    }
}

/// The data of one stream, or the next part of it.
#[derive(Debug)]
pub struct Piece<N> {
    pub length: usize,
    /// The note about the stream if it ends with this piece.
    pub ending: Option<N>,
}

/// The next bytes of the output, and the piece of data they stand for.
#[derive(Debug)]
pub struct Packed<N> {
    pub bytes: Vec<u8>,
    pub source: Piece<N>,
}

/// Called with the number of bytes just encoded; an error stops the encoder.
pub type Report<'r> = &'r (dyn Fn(usize) -> Result<(), Cancelled> + Sync);

/// How many sections some of the trees may be ahead of others.
const WEAVE_AHEAD: usize = 3;
const SMALLEST_TREE_BITS: u32 = 16;
const LARGEST_LINK_BITS: u32 = 30;

/// Encodes everything the supply has. The output comes in order, on the calling thread.
pub fn encode<S: Supply>(
    settings: &StreamSettings,
    supply: S,
    report: Report,
    output: impl FnMut(Packed<S::Note>) -> Result<(), S::Error>,
) -> Result<(), S::Error> {
    assert!(settings.reach + settings.batch <= LARGEST_WINDOW, "a window is too large");
    let trees = SharedTrees::new(settings);
    let weave = Weave::new(trees.root_bits, WEAVE_AHEAD);
    let line = Line::new(weave, settings.most_waiting());

    scope(|scope| {
        scope.spawn(|| Feeder::new(settings, &line, supply).run());

        for _ in 0..settings.threads {
            scope.spawn(|| Worker::new(settings, (&trees, &line), report).run());
        }

        write_all(&line, output)
    })
}

fn write_all<N, E>(line: &Line<N, E>, mut output: impl FnMut(Packed<N>) -> Result<(), E>) -> Result<(), E> {
    let _guard = StopOnPanic(line);

    while let Some(finished) = line.next_finished()? {
        for packed in finished {
            output(packed).inspect_err(|_| line.stop())?;
        }
    }

    Ok(())
}

/// What the matches of one byte take on average, on data that has a lot of them.
const BYTES_OF_MATCHES: usize = 32;

impl StreamSettings {
    /// About how much memory it takes to encode more data than fits into it.
    pub fn memory(&self) -> usize {
        let arena = self.reach + self.batch;
        let sections = (self.threads + WEAVE_AHEAD) * self.section;
        let trees = match self.parsing {
            Parsing::Quick { .. } => 0,
            Parsing::Optimal { .. } => {
                (Links::BYTES_PER_NODE << self.link_bits())
                    + (Roots::BYTES_PER_TREE << self.root_bits())
                    + sections * BYTES_OF_MATCHES
            }
        };

        ARENA_COUNT * arena + RepeatFinder::memory(self.repeats, (self.reach, arena)) + trees
    }

    /// Trees over more than the reach are useless, but some of them run ahead by a few sections.
    fn link_bits(&self) -> u32 {
        let useful = self.reach + self.weave_lead();

        bits_for(self.tree_span.min(useful)).min(LARGEST_LINK_BITS)
    }

    /// More trees than there are nodes would be of no use.
    fn root_bits(&self) -> u32 {
        bits_for(self.tree_count).min(self.link_bits()).max(SMALLEST_TREE_BITS)
    }

    fn weave_lead(&self) -> usize {
        WEAVE_AHEAD * self.section
    }

    /// Finished sections may wait for as much data as is in memory anyway.
    fn most_waiting(&self) -> usize {
        (2 * self.batch / self.section).max(2 * self.threads + WEAVE_AHEAD)
    }
}

/// The search trees over the most recent data, which all threads build together.
struct SharedTrees {
    links: Links,
    limits: SearchLimits,
    root_bits: u32,
}

impl SharedTrees {
    /// Some trees run ahead and give the oldest nodes to new strings, so those are off limits.
    fn new(settings: &StreamSettings) -> Self {
        let Parsing::Optimal { nice_length, depth } = settings.parsing else {
            let limits = SearchLimits { nice_length: 0, depth: 0, reach: 0 };

            return Self { links: Links::new(0), limits, root_bits: SHARE_BITS };
        };

        let link_bits = settings.link_bits();
        let reach = settings.reach.min((1usize << link_bits).saturating_sub(settings.weave_lead()));

        Self {
            links: Links::new(link_bits),
            limits: SearchLimits { nice_length, depth, reach },
            root_bits: settings.root_bits(),
        }
    }
}

/// How many bits it takes to number `count` things.
fn bits_for(count: usize) -> u32 {
    count.next_power_of_two().ilog2()
}

/// One of the threads that do most of the work.
struct Worker<'a, N, E> {
    trees: &'a SharedTrees,
    line: &'a Line<N, E>,
    encoder: SectionEncoder,
    report: Report<'a>,
}

impl<'a, N, E: From<Cancelled>> Worker<'a, N, E> {
    fn new(settings: &StreamSettings, (trees, line): (&'a SharedTrees, &'a Line<N, E>), report: Report<'a>) -> Self {
        let encoder = SectionEncoder::new(settings.properties, settings.parsing, settings.reach);

        Self { trees, line, encoder, report }
    }

    fn run(&mut self) {
        let _guard = StopOnPanic(self.line);

        while let Some(task) = self.line.next_task() {
            if self.perform(task).is_err() {
                self.line.fail(E::from(Cancelled));
            }
        }
    }

    fn perform(&mut self, task: Task) -> Result<(), Cancelled> {
        match task {
            Task::Weave(Errand::Index { number, section }) => {
                section.index(self.trees.limits.nice_length, SHARE_BITS);
                self.line.finish_index(number);
            }
            Task::Weave(Errand::Walk(walk)) => self.walk(walk)?,
            Task::Encode { job, sections } => {
                let outputs = sections.iter().map(|section| self.encode(section)).collect::<Result<_, _>>()?;
                drop(sections);
                self.line.finish_encoding(job, outputs);
            }
        }

        Ok(())
    }

    fn walk(&self, walk: Walk) -> Result<(), Cancelled> {
        (self.report)(0)?;
        let mut walk = walk;
        walk.section.walk(walk.share, &mut walk.roots, (&self.trees.links, self.trees.limits));
        self.line.finish_walk(walk);

        Ok(())
    }

    fn encode(&mut self, section: &Section) -> Result<Vec<u8>, Cancelled> {
        let is_alone = self.encoder.parsing().needs_trees() && !section.is_indexed();
        if is_alone {
            find_matches_alone(section, self.trees.limits);
        }

        self.encoder.encode(section, self.report)
    }
}

/// Finds the matches of a whole block with trees of its own.
fn find_matches_alone(section: &Section, limits: SearchLimits) {
    let bits = bits_for(section.window().len());
    section.index(limits.nice_length, 0);
    section.walk(0, &mut Roots::new(bits, 0), (&Links::new(bits), limits));
}
