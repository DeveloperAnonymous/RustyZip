use crate::bytes::common_length;
use crate::copies::{expected_byte, literal_at, longest_recent, repeat_length};
use crate::length::{LONGEST_MATCH, SHORTEST_MATCH};
use crate::literal::{Literal, LiteralContext};
use crate::matches::MatchSource;
use crate::model::{Model, Prices, RECENT_COUNT, Recent, Step, move_to_front, push_front};
use crate::parser::Parser;
use crate::price::{Price, UNREACHED};
use crate::state::State;
use crate::trees::Match;

const MOST_NODES: usize = 1 << 12;
/// Room for a match, a literal and a repeat taken from the last node.
const NODES_BEYOND: usize = 2 * LONGEST_MATCH + 2;
/// Planning stops this far before the last node, so that whole matches still fit.
const FULL_AT: usize = MOST_NODES - 64;

/// Plans many steps ahead: it prices every way to reach each of the next bytes, and then walks
/// back along the cheapest one.
pub(crate) struct OptimalParser<'a> {
    matches: MatchSource<'a>,
    nodes: Vec<Node>,
    last: usize,
    prices: Prices,
    nice_length: usize,
    steps: Vec<Step>,
}

/// The cheapest known way to reach a byte.
#[derive(Clone, Copy)]
struct Node {
    price: Price,
    arrival: Arrival,
    state: State,
    recent: Recent,
}

/// The step a node was reached by. Some steps are priced together with the ones before them,
/// since they only pay off as a group: `lead` counts the bytes of those.
#[derive(Clone, Copy)]
struct Arrival {
    origin: Origin,
    length: u32,
    lead: u32,
}

/// Where the bytes of a step come from, packed small because planning writes many of these.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Origin(u32);

impl Origin {
    const LITERAL: Origin = Origin(u32::MAX);
    const NEWEST: Origin = Origin(0);

    #[inline(always)]
    fn recent(index: usize) -> Self {
        Self(index as u32)
    }

    #[inline(always)]
    fn distance(distance: u32) -> Self {
        Self(distance + RECENT_COUNT as u32 - 1)
    }

    #[inline(always)]
    fn is_recent(self) -> bool {
        self.0 < RECENT_COUNT as u32
    }

    fn step(self, length: u32) -> Step {
        let length = length as usize;

        match self {
            Origin::LITERAL => Step::Literal,
            Origin::NEWEST if length == 1 => Step::ShortRepeat,
            Origin(index) if self.is_recent() => Step::Repeat { index: index as usize, length },
            Origin(code) => Step::Match { distance: code - (RECENT_COUNT as u32 - 1), length },
        }
    }

    #[inline(always)]
    fn update(self, recent: Recent) -> Recent {
        if self.is_recent() {
            return move_to_front(recent, self.0 as usize);
        }

        push_front(recent, self.0 - (RECENT_COUNT as u32 - 1))
    }
}

impl Arrival {
    #[inline(always)]
    fn alone(origin: Origin, length: usize) -> Self {
        Self { origin, length: length as u32, lead: 0 }
    }
}

const LITERAL_LEAD: u32 = 1;

/// A byte being planned from: its place, the cheapest way there, and what may follow.
#[derive(Clone, Copy)]
struct Spot {
    node: usize,
    position: usize,
    position_state: usize,
    price: Price,
    state: State,
    recent: Recent,
    /// Bytes left before the end of the stretch or of the nodes.
    room: usize,
}

impl<'a> OptimalParser<'a> {
    pub fn new(matches: MatchSource<'a>, nice_length: usize) -> Self {
        let unreached = Node {
            price: UNREACHED,
            arrival: Arrival::alone(Origin::LITERAL, 1),
            state: State::default(),
            recent: [1; RECENT_COUNT],
        };

        Self {
            matches,
            nodes: vec![unreached; MOST_NODES + NODES_BEYOND],
            last: 0,
            prices: Prices::new(),
            nice_length,
            steps: Vec::with_capacity(MOST_NODES),
        }
    }

    /// The step to take without any planning: the last byte, or a match long enough.
    fn obvious_step(&mut self, model: &Model, position: usize) -> Option<Step> {
        let room = self.matches.limit(position) - position;
        if room < SHORTEST_MATCH {
            return Some(Step::Literal);
        }

        let limit = room.min(LONGEST_MATCH);

        let (index, length) = longest_recent(self.matches.window(), model.recent, (position, limit));
        if length >= self.nice_length {
            return Some(Step::Repeat { index, length });
        }

        let data = self.matches.window();
        match self.matches.at(position).last().copied() {
            Some(found) if found.length as usize >= self.nice_length => {
                Some(extend_match(data, found, (position, limit)))
            }
            None if length == 0 && expected_byte(data, position, model.recent) != Some(data[position]) => {
                Some(Step::Literal)
            }
            _ => None,
        }
    }

    /// Prices ways ahead node by node, and returns the node to stop at.
    fn plan_ahead(&mut self, model: &Model, start: usize) -> usize {
        self.last = 0;
        self.nodes[0] = Node { price: 0, state: model.state, recent: model.recent, ..self.nodes[0] };
        let mut spot = self.spot_at(0, model, start);

        loop {
            self.price_steps_from(&spot, model);

            let node = spot.node + 1;
            if node == self.last {
                return node;
            }

            if node >= FULL_AT {
                return self.cheapest_from(node);
            }

            let position = start + node;

            let longest = self.matches.at(position).last().map_or(0, |found| found.length as usize);
            if longest >= self.nice_length {
                return node;
            }

            self.settle(node);
            spot = self.spot_at(node, model, position);
        }
    }

    fn spot_at(&mut self, node: usize, model: &Model, position: usize) -> Spot {
        let Node { price, state, recent, .. } = self.nodes[node];
        let room = self.matches.limit(position) - position;

        Spot {
            node,
            position,
            position_state: model.position_state(position),
            price,
            state,
            recent,
            room: room.min(self.nodes.len() - 1 - node),
        }
    }

    fn cheapest_from(&self, node: usize) -> usize {
        (node..=self.last)
            .rev()
            .min_by_key(|node| self.nodes[*node].price)
            .expect("the last node is not before this one")
    }

    /// Works out the state and recent distances at `node` from the way it was reached.
    #[inline]
    fn settle(&mut self, node: usize) {
        let Arrival { origin, length, lead } = self.nodes[node].arrival;
        let from = self.nodes[node - (length + lead) as usize];
        let (state, recent) = match (origin, length, lead) {
            (Origin::LITERAL, ..) => (from.state.after_literal(), from.recent),
            (Origin::NEWEST, 1, 0) => (from.state.after_short_repeat(), from.recent),
            (_, _, 0) if origin.is_recent() => (from.state.after_repeat(), origin.update(from.recent)),
            (_, _, 0) => (from.state.after_match(), origin.update(from.recent)),
            _ => (State::REPEAT_AFTER_LITERAL, origin.update(from.recent)),
        };
        self.nodes[node].state = state;
        self.nodes[node].recent = recent;
    }

    /// Extends the plan so that it includes `node`.
    #[inline(always)]
    fn reach(&mut self, node: usize) {
        while self.last < node {
            self.last += 1;
            self.nodes[self.last].price = UNREACHED;
        }
    }

    #[inline(always)]
    fn offer(&mut self, node: usize, price: Price, arrival: Arrival) {
        let known = &mut self.nodes[node];
        if price < known.price {
            known.price = price;
            known.arrival = arrival;
        }
    }

    #[inline(always)]
    fn price_steps_from(&mut self, spot: &Spot, model: &Model) {
        self.reach(spot.node + 1);
        self.price_single_byte(spot, model);

        if spot.room < SHORTEST_MATCH {
            return;
        }

        let first_length = self.price_repeats(spot, model);
        self.price_matches(spot, model, first_length);
    }

    #[inline(always)]
    fn price_single_byte(&mut self, spot: &Spot, model: &Model) {
        let next = spot.node + 1;
        let literal = literal_at(self.matches.window(), spot.position, (spot.state, spot.recent));
        let continues = expected_byte(self.matches.window(), spot.position, spot.recent) == Some(literal.byte);
        let flagged = spot.price + model.literal_flag_price(spot.state, spot.position_state);
        let is_hopeless = flagged >= self.nodes[next].price || (continues && self.nodes[next].price < UNREACHED);
        let literal_price = if is_hopeless { UNREACHED } else { flagged + model.literals.price(literal) };
        let is_best = literal_price < self.nodes[next].price;
        self.offer(next, literal_price, Arrival::alone(Origin::LITERAL, 1));

        if continues && spot.state.follows_literal() {
            let price = self.repeat_flag_price(spot, model) + model.short_repeat_price(spot.state, spot.position_state);
            self.offer(next, price, Arrival::alone(Origin::NEWEST, 1));
        }

        if !continues && !is_best && !is_hopeless {
            self.price_repeat_after_literal(spot, model, literal_price);
        }
    }

    #[inline(always)]
    fn repeat_flag_price(&self, spot: &Spot, model: &Model) -> Price {
        spot.price + model.match_flag_price(spot.state, spot.position_state) + model.repeat_price(spot.state)
    }

    /// A literal that costs more than the best way to the next byte, but opens a repeat.
    #[inline]
    fn price_repeat_after_literal(&mut self, spot: &Spot, model: &Model, spent: Price) {
        let room = (spot.room - 1).min(self.nice_length);

        let length = repeat_length(self.matches.window(), (spot.position + 1, spot.recent[0]), room);
        if length < SHORTEST_MATCH {
            return;
        }

        let price = spent + self.newest_repeat_price(model, (spot.state.after_literal(), spot.position + 1), length);
        let node = spot.node + 1 + length;
        self.reach(node);
        self.offer(node, price, Arrival { origin: Origin::NEWEST, length: length as u32, lead: LITERAL_LEAD });
    }

    #[inline(always)]
    fn newest_repeat_price(&self, model: &Model, (state, position): (State, usize), length: usize) -> Price {
        let position_state = model.position_state(position);

        model.match_flag_price(state, position_state)
            + model.repeat_price(state)
            + model.repeat_index_price(0, (state, position_state))
            + self.prices.repeat_length.of(length, position_state)
    }

    /// Returns the shortest length that a new match should have to be of any use.
    #[inline(always)]
    fn price_repeats(&mut self, spot: &Spot, model: &Model) -> usize {
        let limit = spot.room.min(self.nice_length);
        let mut first_length = SHORTEST_MATCH;

        for (index, distance) in spot.recent.into_iter().enumerate() {
            let length = repeat_length(self.matches.window(), (spot.position, distance), limit);
            if length < SHORTEST_MATCH {
                continue;
            }

            self.reach(spot.node + length);
            let flags = self.repeat_flag_price(spot, model)
                + model.repeat_index_price(index, (spot.state, spot.position_state));
            let origin = Origin::recent(index);

            for shorter in SHORTEST_MATCH..=length {
                let price = flags + self.prices.repeat_length.of(shorter, spot.position_state);
                self.offer(spot.node + shorter, price, Arrival::alone(origin, shorter));
            }

            let whole = flags + self.prices.repeat_length.of(length, spot.position_state);
            let copy = Copy { origin, distance, length, state: spot.state.after_repeat() };
            self.price_literal_and_repeat_after(spot, model, (copy, whole));

            if index == 0 {
                first_length = length + 1;
            }
        }

        first_length
    }

    #[inline(always)]
    fn price_matches(&mut self, spot: &Spot, model: &Model, first_length: usize) {
        let flags =
            spot.price + model.match_flag_price(spot.state, spot.position_state) + model.new_match_price(spot.state);
        let most = spot.room.min(self.nice_length);
        let mut length = first_length;

        let count = self.matches.current().len();
        for index in 0..count {
            let found = self.matches.current()[index];

            let longest = (found.length as usize).min(most);
            if longest < length {
                continue;
            }

            self.reach(spot.node + longest);
            let origin = Origin::distance(found.distance);
            let mut price = 0;

            while length <= longest {
                price = flags
                    + self.prices.match_length.of(length, spot.position_state)
                    + self.prices.distance.of(found.distance, length);
                self.offer(spot.node + length, price, Arrival::alone(origin, length));
                length += 1;
            }

            let copy = Copy { origin, distance: found.distance, length: longest, state: spot.state.after_match() };
            self.price_literal_and_repeat_after(spot, model, (copy, price));
        }
    }

    /// After a copy ends at a differing byte, the same distance often fits again behind it.
    #[inline(always)]
    fn price_literal_and_repeat_after(&mut self, spot: &Spot, model: &Model, (copy, spent): (Copy, Price)) {
        if spot.room < copy.length + 1 + SHORTEST_MATCH {
            return;
        }

        let data = self.matches.window();
        let literal_position = spot.position + copy.length;
        let room = (spot.room - copy.length - 1).min(self.nice_length);

        let length = repeat_length(data, (literal_position + 1, copy.distance), room);
        if length < SHORTEST_MATCH {
            return;
        }

        let context = LiteralContext {
            previous: data[literal_position - 1],
            matched: Some(data[literal_position - copy.distance as usize]),
            position: literal_position,
        };
        let literal = Literal { byte: data[literal_position], context };
        let price = spent
            + model.literal_flag_price(copy.state, model.position_state(literal_position))
            + model.literals.price(literal)
            + self.newest_repeat_price(model, (copy.state.after_literal(), literal_position + 1), length);
        let node = spot.node + copy.length + 1 + length;
        self.reach(node);
        self.offer(
            node,
            price,
            Arrival { origin: copy.origin, length: length as u32, lead: copy.length as u32 + LITERAL_LEAD },
        );
    }

    /// Lists the steps of the cheapest way to `node`, first to last.
    fn trace_back(&mut self, node: usize) {
        self.steps.clear();

        let mut node = node;
        while node > 0 {
            let Arrival { origin, length, lead } = self.nodes[node].arrival;
            node -= (length + lead) as usize;

            match lead {
                0 => self.steps.push(origin.step(length)),
                LITERAL_LEAD => self.steps.extend([origin.step(length), Step::Literal]),
                _ => {
                    let first = origin.step(lead - LITERAL_LEAD);
                    self.steps.extend([Origin::NEWEST.step(length), Step::Literal, first]);
                }
            }
        }

        self.steps.reverse();
    }
}

impl Parser for OptimalParser<'_> {
    fn plan(&mut self, model: &Model, position: usize) -> &[Step] {
        if let Some(step) = self.obvious_step(model, position) {
            self.steps.clear();
            self.steps.push(step);

            return &self.steps;
        }

        self.prices.refresh(model);
        let node = self.plan_ahead(model, position);
        self.trace_back(node);

        &self.steps
    }

    fn planned(&self) -> &[Step] {
        &self.steps
    }

    fn note_taken(&mut self, step: Step) {
        self.prices.count(step);
    }

    fn forget_prices(&mut self) {
        self.prices.expire();
    }
}

/// A repeat or match whose bytes come from `distance` back, and the state it leaves.
#[derive(Clone, Copy)]
struct Copy {
    origin: Origin,
    distance: u32,
    length: usize,
    state: State,
}

/// Finders stop comparing at the nice length; a match taken as it is should run its course.
fn extend_match(data: &[u8], found: Match, (position, limit): (usize, usize)) -> Step {
    let earlier = position - found.distance as usize;
    let length = common_length(data, (earlier, position), found.length as usize..limit);

    Step::Match { distance: found.distance, length }
}
