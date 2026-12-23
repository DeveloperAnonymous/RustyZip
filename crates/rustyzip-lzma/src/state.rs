/// Which kinds of symbols came last; literals and matches are coded differently after each.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct State(u8);

pub(crate) const STATE_COUNT: usize = 12;

const LITERAL_STATES: usize = 7;
const AFTER_LITERAL: [u8; STATE_COUNT] = [0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 4, 5];

impl State {
    pub const REPEAT_AFTER_LITERAL: State = State(8);

    #[inline(always)]
    pub fn index(self) -> usize {
        self.0 as usize % STATE_COUNT
    }

    #[inline(always)]
    pub fn follows_literal(self) -> bool {
        self.index() < LITERAL_STATES
    }

    #[inline(always)]
    pub fn after_literal(self) -> Self {
        Self(AFTER_LITERAL[self.index()])
    }

    #[inline(always)]
    pub fn after_match(self) -> Self {
        self.pick(7, 10)
    }

    #[inline(always)]
    pub fn after_repeat(self) -> Self {
        self.pick(8, 11)
    }

    #[inline(always)]
    pub fn after_short_repeat(self) -> Self {
        self.pick(9, 11)
    }

    #[inline(always)]
    fn pick(self, after_literal: u8, after_match: u8) -> Self {
        Self(if self.follows_literal() { after_literal } else { after_match })
    }
}
