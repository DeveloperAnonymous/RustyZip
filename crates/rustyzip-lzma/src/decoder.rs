use std::io::{self, Read};
use std::mem;

use crate::Damaged;
use crate::unpacker::Unpacker;

/// Packed data in one of the formats.
pub trait PackedStream {
    /// Unpacks a stretch of data, and tells whether there was any left.
    fn unpack_more(&mut self, unpacker: &mut Unpacker) -> io::Result<bool>;
}

/// Unpacks a stream. Where that is damaged, everything before the place comes out, and then an
/// error.
pub struct Decoder<S> {
    stream: S,
    unpacker: Unpacker,
    is_at_end: bool,
    failure: Option<io::Error>,
}

impl<S: PackedStream> Decoder<S> {
    pub(crate) fn unpacking(stream: S, unpacker: Unpacker) -> Self {
        Self { stream, unpacker, is_at_end: false, failure: None }
    }
}

impl<S: PackedStream> Read for Decoder<S> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        loop {
            let size = self.unpacker.window.take(space);
            if size > 0 || space.is_empty() || self.is_at_end {
                return Ok(size);
            }

            if let Some(failure) = &mut self.failure {
                return Err(mem::replace(failure, Damaged.into()));
            }

            self.unpacker.window.prepare_run();
            match self.stream.unpack_more(&mut self.unpacker) {
                Ok(had_more) => self.is_at_end = !had_more,
                Err(failure) => self.failure = Some(failure),
            }
        }
    }
}

/// Reads an array from `source`.
pub(crate) fn read_bytes<const COUNT: usize>(source: &mut impl Read) -> io::Result<[u8; COUNT]> {
    let mut bytes = [0; COUNT];
    source.read_exact(&mut bytes)?;

    Ok(bytes)
}
