use std::collections::VecDeque;
use std::io::{self, Cursor, Read};
use std::ops::Range;
use std::sync::mpsc::{Receiver, sync_channel};

use super::budget::Share;
use super::decoding::{CHUNK_SIZE, ChunkResult, Decoders, Decoding, STREAM_BUFFER, damaged};
use super::plan::BlockPlan;
use super::units::{LONGEST_UNIT, Unit};
use crate::error::{Error, Result};
use crate::progress::PartProgress;

/// A unit that a decoder works on.
struct StartedUnit<'s> {
    unpacked: Range<u64>,
    /// `None` when nothing more comes, because the unit is damaged.
    chunks: Option<Receiver<ChunkResult>>,
    failure: Option<Error>,
    _memory: Share<'s>,
    _turn: Option<Share<'s>>,
}

impl StartedUnit<'_> {
    /// Notes the end of a unit that was started before `found` was, unless the data at `position`
    /// is behind it already.
    fn end_with(&mut self, found: &Unit, position: u64) {
        if found.unpacked.end > position {
            self.unpacked.end = found.unpacked.end;
        }
    }

    /// The next data of the unit, which starts at `position`, or nothing if there is none.
    fn chunk_at(&mut self, position: u64) -> Vec<u8> {
        if position < self.unpacked.start {
            return Vec::new();
        }

        let mut chunk = self.receive_chunk().unwrap_or_default();
        let left_in_unit = usize::try_from(self.unpacked.end - position).unwrap_or(usize::MAX);
        chunk.truncate(left_in_unit);

        chunk
    }

    fn receive_chunk(&mut self) -> Option<Vec<u8>> {
        let received = self.chunks.as_ref()?.recv();
        match received.unwrap_or_else(|_| Err(damaged())) {
            Ok(chunk) => Some(chunk),
            Err(error) => {
                self.failure = Some(error);
                self.chunks = None;
                None
            }
        }
    }

    /// The first who asks gets the error of the decoder, the others only suffer from it.
    fn take_failure(&mut self) -> Error {
        let failure = self.failure.take().unwrap_or_else(|| {
            let reason = "something before it in the archive could not be unpacked";
            Error::Io(io::Error::new(io::ErrorKind::InvalidData, reason))
        });
        self.failure = reason_for_all(&failure);

        failure
    }
}

/// A method that is not supported is what keeps every file of the unit from being unpacked.
fn reason_for_all(failure: &Error) -> Option<Error> {
    match failure {
        Error::Io(error) if error.kind() == io::ErrorKind::Unsupported => {
            Some(Error::Io(io::Error::new(error.kind(), error.to_string())))
        }
        _ => None,
    }
}

/// The data of a block in its order, whichever threads unpack it. Parts that nobody wants can
/// only be skipped.
pub(super) struct BlockData<'d, 't, 's> {
    plan: &'s BlockPlan,
    decoders: &'d mut Decoders<'t, 's>,
    found: Receiver<Unit>,
    /// The unit to start on next, as soon as it is found.
    next: Option<Unit>,
    /// The unit that is read from, or comes next, and those that were started before their turn.
    started: VecDeque<StartedUnit<'s>>,
    chunk: Cursor<Vec<u8>>,
    position: u64,
}

impl<'d, 't, 's> BlockData<'d, 't, 's> {
    /// `found` gets the wanted units of a divided block. The first one starts before that, so its
    /// end is only noted when it is found.
    pub fn new(plan: &'s BlockPlan, decoders: &'d mut Decoders<'t, 's>, found: Receiver<Unit>) -> Self {
        Self {
            plan,
            decoders,
            found,
            next: plan.wants_first_unit().then(|| plan.whole()),
            started: VecDeque::new(),
            chunk: Cursor::default(),
            position: 0,
        }
    }

    /// Waits for the next byte, and fails when there is no way to get it.
    pub fn wait(&mut self) -> Result<()> {
        if self.left_in_chunk() == 0 {
            self.receive_chunk()?;
        }

        if self.left_in_chunk() == 0 {
            return Err(self.started[0].take_failure());
        }

        Ok(())
    }

    /// Passes over data that nobody needs, whether it can be unpacked or not, and counts it.
    pub fn skip_to(&mut self, target: u64, progress: &PartProgress) -> Result<()> {
        while self.position < target {
            if self.left_in_chunk() == 0 {
                self.receive_chunk()?;
            }

            let start = self.position;
            match self.left_in_chunk() {
                0 => self.skip_gap(target),
                left => self.advance(left.min(target - self.position)),
            }
            progress.count(self.position - start);
        }

        Ok(())
    }

    fn left_in_chunk(&self) -> u64 {
        (self.chunk.get_ref().len() as u64).saturating_sub(self.chunk.position())
    }

    /// Goes to the next place with data, but not beyond `target`.
    fn skip_gap(&mut self, target: u64) {
        let unit = &self.started[0].unpacked;
        let end = if self.position < unit.start { unit.start } else { unit.end };
        self.position = end.min(target);
    }

    fn advance(&mut self, bytes: u64) {
        self.chunk.set_position(self.chunk.position() + bytes);
        self.position += bytes;
    }

    /// Gets the chunk at the current position, which is empty when there is no data.
    fn receive_chunk(&mut self) -> Result<()> {
        self.decoders.job.check()?;
        let position = self.position;
        self.started.pop_front_if(|unit| unit.unpacked.end == position);
        self.note_found_units();

        if self.started.is_empty() {
            self.start_next_unit()?;
        }

        self.start_unit_ahead();
        self.chunk = Cursor::new(self.started[0].chunk_at(position));

        Ok(())
    }

    /// Takes the units that were found, up to the first one that is still to be started.
    fn note_found_units(&mut self) {
        while self.next.is_none()
            && let Some(unit) = self.found_unit()
        {
            match self.started.back_mut() {
                Some(last) if last.unpacked.end > unit.unpacked.start => last.end_with(&unit, self.position),
                _ => self.next = Some(unit),
            }
        }
    }

    /// The next unit that was found. When the current one is damaged, it is worth waiting for,
    /// since only that tells where there is data again.
    fn found_unit(&self) -> Option<Unit> {
        let is_damaged = self.started.front().is_some_and(|unit| unit.chunks.is_none());
        if is_damaged {
            return self.found.recv().ok();
        }

        self.found.try_recv().ok()
    }

    fn start_next_unit(&mut self) -> Result<()> {
        let unit = match self.next.take() {
            Some(unit) => unit,
            None => self.found.recv().expect("the last unit reaches to the end of the wanted data"),
        };
        let job = self.decoders.job;
        let needed = self.plan.decoder_memory(&unit) + STREAM_BUFFER;
        let memory = job.memory.reserve(needed, || job.check())?;
        let started = self.start(unit, STREAM_BUFFER, memory);
        self.started.push_back(started);

        Ok(())
    }

    /// Starts on one more unit before its turn, if there are threads and memory for it.
    fn start_unit_ahead(&mut self) {
        let Some(unit) = self.next.take_if(|unit| unit.unpacked_size() <= LONGEST_UNIT) else {
            return;
        };

        let job = self.decoders.job;
        let size = unit.unpacked_size();
        let turn = job.units_ahead.try_reserve(1);
        let memory = job.memory.try_reserve(self.plan.decoder_memory(&unit) + size);
        let (Some(turn), Some(memory)) = (turn, memory) else {
            self.next = Some(unit);

            return;
        };

        let started = StartedUnit { _turn: Some(turn), ..self.start(unit, size, memory) };
        self.started.push_back(started);
    }

    /// Starts on a unit whose decoder may be `lead` bytes ahead of this thread.
    fn start(&mut self, unit: Unit, lead: u64, mut memory: Share<'s>) -> StartedUnit<'s> {
        let unpacked = unit.unpacked.clone();
        let chunk_memory = memory.split(lead);
        let chunks_ahead = lead.div_ceil(CHUNK_SIZE) as usize;
        let (sender, receiver) = sync_channel(chunks_ahead + 1);
        let decoding = Decoding { contents: self.decoders.job.contents, plan: self.plan, unit, chunks: sender };
        self.decoders.start(decoding, memory);

        StartedUnit { unpacked, chunks: Some(receiver), failure: None, _memory: chunk_memory, _turn: None }
    }
}

impl Read for BlockData<'_, '_, '_> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        if self.position == self.plan.size {
            return Ok(0);
        }

        self.wait().map_err(io::Error::other)?;
        let chunk = &self.chunk.get_ref()[self.chunk.position() as usize..];
        let count = chunk.len().min(space.len());
        space[..count].copy_from_slice(&chunk[..count]);
        self.advance(count as u64);

        Ok(count)
    }
}
