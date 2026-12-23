//! Runs filters over data that comes in parts of any size.

use rustyzip_lzma::{Piece, Supply};

use super::recipe::PackedFile;
use crate::error::{Error, Result};

/// A single folder.
pub(crate) struct Parts<'a>(std::slice::Chunks<'a, u8>);

impl Supply for Parts<'_> {
    type Note = Vec<PackedFile>;
    type Error = Error;

    fn fill(&mut self, space: &mut [u8]) -> Result<Vec<Piece<Vec<PackedFile>>>> {
        let part = self.0.next().expect("nobody reads on after the end");
        space[..part.len()].copy_from_slice(part);
        let ending = (self.0.len() == 0).then(Vec::new);

        Ok(vec![Piece { length: part.len(), ending }])
    }
}

/// More than any filter needs besides the next part.
const EXTRA_ROOM: usize = 16;

/// Sends `data` through a filter in parts of `part_size` bytes. Gives all that comes out, and
/// the note about the folder.
pub(crate) fn run_filter<'a, S: Supply<Error = Error>>(
    data: &'a [u8],
    part_size: usize,
    filter: impl FnOnce(Parts<'a>) -> S,
) -> (Vec<u8>, S::Note) {
    let mut filtered = filter(Parts(data.chunks(part_size)));
    let mut output = Vec::new();

    loop {
        let mut space = vec![0; part_size + EXTRA_ROOM];
        let mut pieces = filtered.fill(&mut space).expect("there is no file that could fail");
        let piece = pieces.pop().expect("each part gives a piece");
        output.extend_from_slice(&space[..piece.length]);

        if let Some(note) = piece.ending {
            return (output, note);
        }
    }
}

/// Bytes that often look like the start of a branch, some of them near enough to be one.
pub(crate) fn branches() -> Vec<u8> {
    const OPCODES: [u8; 4] = [0xE8, 0xE9, 0x0F, 0x85];

    let mut state = 1u32;
    let mut programs = Vec::new();

    for opcode in OPCODES.into_iter().cycle().take(6000) {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
        programs.push(opcode);
        match state >> 30 {
            0 => programs.extend((state >> 18 & 0xFFF).to_le_bytes()),
            1 => programs.extend(state.to_le_bytes()),
            2 => programs.push((state >> 16) as u8),
            _ => {}
        }
    }

    programs
}
