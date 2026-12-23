use std::io;

use crate::literal::LiteralContext;
use crate::model::Model;
use crate::range_decoder::RangeDecoder;
use crate::window::{Window, WindowWriter};
use crate::{Damaged, Properties};

/// Turns packed data into literals and copies, and those into the unpacked data.
pub struct Unpacker {
    pub(crate) window: Window,
    pub(crate) model: Model,
}

/// Stands in the place of a distance, and means the end of the data.
const END_MARK: u32 = 0;

/// Where a run ends, whichever is reached first.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub unpacked: usize,
    /// No step starts behind this place in the packed data.
    pub packed: usize,
}

impl Unpacker {
    /// For copies that come from at most `reach` bytes before.
    pub(crate) fn new(reach: usize, properties: Properties) -> io::Result<Self> {
        Ok(Self { window: Window::new(reach)?, model: Model::new(properties) })
    }

    /// Unpacks up to `limits`, and returns how much that is. The window also gets what comes
    /// before any damage.
    pub(crate) fn run(&mut self, coder: &mut RangeDecoder, limits: Limits) -> Result<usize, Damaged> {
        let mut writer = self.window.writer(limits.unpacked);
        // A copy, because nothing but local values can stay in registers.
        let mut local_coder = *coder;
        let decoded = decode_steps(&mut self.model, &mut local_coder, (&mut writer, limits.packed));
        *coder = local_coder;
        let left = writer.room();
        let mark = writer.mark();
        self.window.keep(mark);

        decoded.map(|()| limits.unpacked - left)
    }

    /// Passes over the mark behind the last step, and tells whether it was there.
    pub(crate) fn skip_end_mark(&mut self, coder: &mut RangeDecoder) -> bool {
        let position = self.window.writer(0).position_in_stream();
        if self.window.has_unfinished_copy() || self.model.decode_is_literal(coder, position) {
            return false;
        }

        self.model.decode_copy(coder, position).0 == END_MARK
    }
}

#[inline(always)]
fn decode_steps(
    model: &mut Model,
    coder: &mut RangeDecoder,
    (writer, last_start): (&mut WindowWriter, usize),
) -> Result<(), Damaged> {
    writer.finish_copy()?;

    while writer.room() > 0 && coder.position() <= last_start {
        let position = writer.position_in_stream();
        if model.decode_is_literal(coder, position) {
            let context = context_of(writer, model);
            writer.push(model.decode_literal(coder, context));
        } else {
            let (distance, length) = model.decode_copy(coder, position);
            writer.copy(distance as usize, length)?;
        }
    }

    Ok(())
}

#[inline(always)]
fn context_of(writer: &WindowWriter, model: &Model) -> LiteralContext {
    let matched = if model.state.follows_literal() { None } else { Some(writer.byte_at(model.recent[0] as usize)) };

    LiteralContext { previous: writer.previous(), matched, position: writer.position_in_stream() }
}
