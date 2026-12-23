use crate::Properties;
use crate::distance::{DistanceCoder, DistancePrices};
use crate::length::{LengthCoder, LengthPrices, MAX_POSITION_STATES};
use crate::literal::{Literal, LiteralCoder, LiteralContext};
use crate::price::{Price, price_of_bit, price_of_one, price_of_zero};
use crate::range::{EVEN_ODDS, Probability, RangeEncoder};
use crate::range_decoder::RangeDecoder;
use crate::state::{STATE_COUNT, State};

pub(crate) const RECENT_COUNT: usize = 4;

type PerState = [Probability; STATE_COUNT];
type PerPosition = [[Probability; MAX_POSITION_STATES]; STATE_COUNT];

/// The last four match distances, newest first. Using one again costs no distance.
pub(crate) type Recent = [u32; RECENT_COUNT];

/// One step of the encoded stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Step {
    Literal,
    /// A single byte at the newest distance.
    ShortRepeat,
    Repeat {
        index: usize,
        length: usize,
    },
    Match {
        distance: u32,
        length: usize,
    },
}

impl Step {
    #[inline(always)]
    pub fn length(self) -> usize {
        match self {
            Step::Literal | Step::ShortRepeat => 1,
            Step::Repeat { length, .. } | Step::Match { length, .. } => length,
        }
    }
}

#[inline(always)]
pub(crate) fn move_to_front(recent: Recent, index: usize) -> Recent {
    let [first, second, third, fourth] = recent;

    match index {
        0 => recent,
        1 => [second, first, third, fourth],
        2 => [third, first, second, fourth],
        _ => [fourth, first, second, third],
    }
}

#[inline(always)]
pub(crate) fn push_front(recent: Recent, distance: u32) -> Recent {
    [distance, recent[0], recent[1], recent[2]]
}

/// Everything the decoder learns along with the encoder: the adaptive probabilities, the kind
/// of the last symbols, and the recent distances.
pub(crate) struct Model {
    pub state: State,
    pub recent: Recent,
    pub properties: Properties,
    pub literals: LiteralCoder,
    choices: Choices,
}

/// The flags in front of every step, and the coders of its length and distance.
#[derive(Clone)]
struct Choices {
    is_match: PerPosition,
    is_repeat: PerState,
    is_not_first: PerState,
    is_not_second: PerState,
    is_fourth: PerState,
    is_long_first: PerPosition,
    match_length: LengthCoder,
    repeat_length: LengthCoder,
    distance: DistanceCoder,
}

impl Choices {
    fn new() -> Self {
        Self {
            is_match: [[EVEN_ODDS; MAX_POSITION_STATES]; STATE_COUNT],
            is_repeat: [EVEN_ODDS; STATE_COUNT],
            is_not_first: [EVEN_ODDS; STATE_COUNT],
            is_not_second: [EVEN_ODDS; STATE_COUNT],
            is_fourth: [EVEN_ODDS; STATE_COUNT],
            is_long_first: [[EVEN_ODDS; MAX_POSITION_STATES]; STATE_COUNT],
            match_length: LengthCoder::new(),
            repeat_length: LengthCoder::new(),
            distance: DistanceCoder::new(),
        }
    }

    #[inline(always)]
    fn decode_repeat_index(&mut self, coder: &mut RangeDecoder, state: usize) -> usize {
        if !coder.decode(&mut self.is_not_first[state]) {
            return 0;
        }

        if !coder.decode(&mut self.is_not_second[state]) {
            return 1;
        }

        2 + usize::from(coder.decode(&mut self.is_fourth[state]))
    }
}

impl Model {
    pub fn new(properties: Properties) -> Self {
        Self {
            state: State::default(),
            recent: [1; RECENT_COUNT],
            properties,
            literals: LiteralCoder::new(properties),
            choices: Choices::new(),
        }
    }

    pub fn copy_from(&mut self, other: &Model) {
        self.state = other.state;
        self.recent = other.recent;
        self.literals.copy_from(&other.literals);
        self.choices.clone_from(&other.choices);
    }

    #[inline(always)]
    pub fn position_state(&self, position: usize) -> usize {
        position & ((1 << self.properties.position_bits) - 1) & (MAX_POSITION_STATES - 1)
    }

    #[inline]
    pub fn encode_literal(&mut self, coder: &mut RangeEncoder, literal: Literal) {
        let position_state = self.position_state(literal.context.position);
        coder.encode(&mut self.choices.is_match[self.state.index()][position_state], 0);
        self.literals.encode(coder, literal);
        self.state = self.state.after_literal();
    }

    pub fn encode_match(&mut self, coder: &mut RangeEncoder, (distance, length): (u32, usize), position: usize) {
        let position_state = self.position_state(position);
        let state = self.state.index();
        let choices = &mut self.choices;
        coder.encode(&mut choices.is_match[state][position_state], 1);
        coder.encode(&mut choices.is_repeat[state], 0);
        choices.match_length.encode(coder, length, position_state);
        choices.distance.encode(coder, distance, length);
        self.recent = push_front(self.recent, distance);
        self.state = self.state.after_match();
    }

    pub fn encode_short_repeat(&mut self, coder: &mut RangeEncoder, position: usize) {
        self.encode_repeat_index(coder, 0, position);
        let position_state = self.position_state(position);
        coder.encode(&mut self.choices.is_long_first[self.state.index()][position_state], 0);
        self.state = self.state.after_short_repeat();
    }

    pub fn encode_repeat(&mut self, coder: &mut RangeEncoder, (index, length): (usize, usize), position: usize) {
        self.encode_repeat_index(coder, index, position);
        let position_state = self.position_state(position);

        if index == 0 {
            coder.encode(&mut self.choices.is_long_first[self.state.index()][position_state], 1);
        }

        self.choices.repeat_length.encode(coder, length, position_state);
        self.recent = move_to_front(self.recent, index);
        self.state = self.state.after_repeat();
    }

    fn encode_repeat_index(&mut self, coder: &mut RangeEncoder, index: usize, position: usize) {
        let position_state = self.position_state(position);
        let state = self.state.index();
        let choices = &mut self.choices;
        coder.encode(&mut choices.is_match[state][position_state], 1);
        coder.encode(&mut choices.is_repeat[state], 1);
        coder.encode(&mut choices.is_not_first[state], u32::from(index > 0));

        if index > 0 {
            coder.encode(&mut choices.is_not_second[state], u32::from(index > 1));
        }

        if index > 1 {
            coder.encode(&mut choices.is_fourth[state], u32::from(index > 2));
        }
    }

    /// Whether the next step is a literal.
    #[inline(always)]
    pub fn decode_is_literal(&mut self, coder: &mut RangeDecoder, position: usize) -> bool {
        let position_state = self.position_state(position);

        !coder.decode(&mut self.choices.is_match[self.state.index()][position_state])
    }

    #[inline(always)]
    pub fn decode_literal(&mut self, coder: &mut RangeDecoder, context: LiteralContext) -> u8 {
        self.state = self.state.after_literal();

        self.literals.decode(coder, context)
    }

    /// The distance and the length of the next step, which is no literal.
    #[inline(always)]
    pub fn decode_copy(&mut self, coder: &mut RangeDecoder, position: usize) -> (u32, usize) {
        let position_state = self.position_state(position);

        let state = self.state.index();
        if !coder.decode(&mut self.choices.is_repeat[state]) {
            let length = self.choices.match_length.decode(coder, position_state);
            let distance = self.choices.distance.decode(coder, length);
            self.recent = push_front(self.recent, distance);
            self.state = self.state.after_match();

            return (distance, length);
        }

        let index = self.choices.decode_repeat_index(coder, state);
        if index == 0 && !coder.decode(&mut self.choices.is_long_first[state][position_state]) {
            self.state = self.state.after_short_repeat();

            return (self.recent[0], 1);
        }

        let length = self.choices.repeat_length.decode(coder, position_state);
        self.recent = move_to_front(self.recent, index);
        self.state = self.state.after_repeat();

        (self.recent[0], length)
    }

    #[inline(always)]
    pub fn literal_flag_price(&self, state: State, position_state: usize) -> Price {
        price_of_zero(self.choices.is_match[state.index()][position_state % MAX_POSITION_STATES])
    }

    #[inline(always)]
    pub fn match_flag_price(&self, state: State, position_state: usize) -> Price {
        price_of_one(self.choices.is_match[state.index()][position_state % MAX_POSITION_STATES])
    }

    #[inline(always)]
    pub fn new_match_price(&self, state: State) -> Price {
        price_of_zero(self.choices.is_repeat[state.index()])
    }

    #[inline(always)]
    pub fn repeat_price(&self, state: State) -> Price {
        price_of_one(self.choices.is_repeat[state.index()])
    }

    #[inline(always)]
    pub fn short_repeat_price(&self, state: State, position_state: usize) -> Price {
        let state = state.index();

        price_of_zero(self.choices.is_not_first[state])
            + price_of_zero(self.choices.is_long_first[state][position_state % MAX_POSITION_STATES])
    }

    #[inline(always)]
    pub fn repeat_index_price(&self, index: usize, (state, position_state): (State, usize)) -> Price {
        let state = state.index();
        let choices = &self.choices;

        if index == 0 {
            return price_of_zero(choices.is_not_first[state])
                + price_of_one(choices.is_long_first[state][position_state % MAX_POSITION_STATES]);
        }

        let not_first = price_of_one(choices.is_not_first[state]);

        if index == 1 {
            return not_first + price_of_zero(choices.is_not_second[state]);
        }

        let is_fourth = u32::from(index > 2);

        not_first + price_of_one(choices.is_not_second[state]) + price_of_bit(choices.is_fourth[state], is_fourth)
    }
}

const STEPS_BETWEEN_REFRESHES: u32 = 64;

/// Prices of lengths and distances, which cost too much to work out afresh at every use.
pub(crate) struct Prices {
    pub match_length: LengthPrices,
    pub repeat_length: LengthPrices,
    pub distance: DistancePrices,
    matches_since_refresh: u32,
    repeats_since_refresh: u32,
}

impl Prices {
    pub fn new() -> Self {
        Self {
            match_length: LengthPrices::new(),
            repeat_length: LengthPrices::new(),
            distance: DistancePrices::new(),
            matches_since_refresh: STEPS_BETWEEN_REFRESHES,
            repeats_since_refresh: STEPS_BETWEEN_REFRESHES,
        }
    }

    pub fn expire(&mut self) {
        self.matches_since_refresh = STEPS_BETWEEN_REFRESHES;
        self.repeats_since_refresh = STEPS_BETWEEN_REFRESHES;
    }

    #[inline(always)]
    pub fn count(&mut self, step: Step) {
        match step {
            Step::Match { .. } => self.matches_since_refresh += 1,
            Step::Repeat { .. } => self.repeats_since_refresh += 1,
            Step::Literal | Step::ShortRepeat => {}
        }
    }

    pub fn refresh(&mut self, model: &Model) {
        let position_states = 1 << model.properties.position_bits;

        if self.matches_since_refresh >= STEPS_BETWEEN_REFRESHES {
            self.match_length.refresh(&model.choices.match_length, position_states);
            self.distance.refresh(&model.choices.distance);
            self.matches_since_refresh = 0;
        }

        if self.repeats_since_refresh >= STEPS_BETWEEN_REFRESHES {
            self.repeat_length.refresh(&model.choices.repeat_length, position_states);
            self.repeats_since_refresh = 0;
        }
    }
}
