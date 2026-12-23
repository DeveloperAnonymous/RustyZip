use std::ops::Range;

use crate::chunks::{Chunks, PACKED_CHUNK_HEADER};
use crate::copies::literal_at;
use crate::literal::Literal;
use crate::matches::MatchSource;
use crate::model::{Model, Step};
use crate::optimal::OptimalParser;
use crate::parser::Parser;
use crate::quick::QuickParser;
use crate::range::RangeEncoder;
use crate::section::Section;
use crate::stretch::Stretch;
use crate::{Cancelled, Parsing, Properties, Report};

const LARGEST_PACKED_CHUNK: usize = 1 << 16;
const LARGEST_UNPACKED_CHUNK: usize = 1 << 21;
/// One plan covers up to this much, so chunks end early enough to fit it.
const PLAN_MARGIN: usize = 6 << 10;

/// Encodes sections one after another, reusing its tables.
pub(crate) struct SectionEncoder {
    properties: Properties,
    parsing: Parsing,
    /// The longest distance a match may have.
    reach: usize,
    model: Model,
    before_chunk: Model,
    coder: RangeEncoder,
}

impl SectionEncoder {
    pub fn new(properties: Properties, parsing: Parsing, reach: usize) -> Self {
        Self {
            properties,
            parsing,
            reach,
            model: Model::new(properties),
            before_chunk: Model::new(properties),
            coder: RangeEncoder::default(),
        }
    }

    pub fn parsing(&self) -> Parsing {
        self.parsing
    }

    /// The section as LZMA2 chunks. For the optimal parser its matches must be found already.
    pub fn encode(&mut self, section: &Section, report: Report) -> Result<Vec<u8>, Cancelled> {
        self.model = Model::new(self.properties);

        match self.parsing {
            Parsing::Quick { depth } => {
                let stretches = section.split();
                let parser = QuickParser::new(section, &stretches, (self.reach, depth));

                self.encode_stretches(&stretches, parser, (section, report))
            }
            Parsing::Optimal { nice_length, .. } => {
                let parser = OptimalParser::new(MatchSource::new(section, self.reach), nice_length);

                self.encode_stretches(section.stretches(), parser, (section, report))
            }
        }
    }

    fn encode_stretches(
        &mut self,
        stretches: &[Stretch],
        mut parser: impl Parser,
        (section, report): (&Section, Report),
    ) -> Result<Vec<u8>, Cancelled> {
        let mut chunks = Chunks::new(section.window(), section.site.range.start);

        for stretch in stretches {
            if stretch.is_noise {
                chunks.write_raw(stretch.range.clone());
                report(stretch.range.len())?;
                continue;
            }

            let mut start = stretch.range.start;
            while start < stretch.range.end {
                let end = self.encode_chunk(&mut parser, start..stretch.range.end, &mut chunks);
                report(end - start)?;
                start = end;
            }
        }

        Ok(chunks.finish())
    }

    /// Encodes as much of `range` as fits into one chunk, and returns where that ends.
    fn encode_chunk(&mut self, parser: &mut impl Parser, range: Range<usize>, chunks: &mut Chunks) -> usize {
        self.before_chunk.copy_from(&self.model);
        self.coder.restart();
        let last_start = range.end.min(range.start + LARGEST_UNPACKED_CHUNK - PLAN_MARGIN);

        let mut position = range.start;
        while position < last_start && self.coder.finished_len() < LARGEST_PACKED_CHUNK - PLAN_MARGIN {
            position = self.encode_plan(parser, chunks.window(), position);
        }

        let unpacked = range.start..position;
        let packed = self.coder.finish();

        let is_smaller = packed.len() + PACKED_CHUNK_HEADER < unpacked.len();
        if is_smaller && packed.len() <= LARGEST_PACKED_CHUNK {
            chunks.write_packed(unpacked.len(), packed, self.properties);
        } else {
            self.model.copy_from(&self.before_chunk);
            parser.forget_prices();
            chunks.write_raw(unpacked);
        }

        position
    }

    #[inline(always)]
    fn encode_plan(&mut self, parser: &mut impl Parser, window: &[u8], start: usize) -> usize {
        let mut position = start;

        let count = parser.plan(&self.model, position).len();
        for index in 0..count {
            let step = parser.planned()[index];
            self.encode_step(step, window, position);
            parser.note_taken(step);
            position += step.length();
        }

        position
    }

    #[inline(always)]
    fn encode_step(&mut self, step: Step, window: &[u8], position: usize) {
        self.check_copy(step, window, position);
        let (model, coder) = (&mut self.model, &mut self.coder);
        match step {
            Step::Literal => {
                let literal: Literal = literal_at(window, position, (model.state, model.recent));
                model.encode_literal(coder, literal);
            }
            Step::ShortRepeat => model.encode_short_repeat(coder, position),
            Step::Repeat { index, length } => model.encode_repeat(coder, (index, length), position),
            Step::Match { distance, length } => model.encode_match(coder, (distance, length), position),
        }
    }

    /// The parsers rely on lengths that were not always compared byte by byte. A wrong one must
    /// stop the program, for it would ruin the archive.
    #[inline(always)]
    fn check_copy(&self, step: Step, window: &[u8], position: usize) {
        let distance = match step {
            Step::Literal => return,
            Step::ShortRepeat => self.model.recent[0],
            Step::Repeat { index, .. } => self.model.recent[index],
            Step::Match { distance, .. } => distance,
        } as usize;
        let copied = &window[position - distance..position - distance + step.length()];
        assert!(copied == &window[position..position + step.length()], "a copy differs from its source");
    }
}
