use std::io::{self, Read};

use crate::decoder::{Decoder, PackedStream, read_bytes};
use crate::range_decoder::RangeDecoder;
use crate::unpacker::{Limits, Unpacker};
use crate::window::LARGEST_RUN;
use crate::{Damaged, Properties};

const BUFFER_SIZE: usize = 1 << 16;
/// No step takes more packed bytes than this.
const LONGEST_STEP: usize = 20;
/// Headers may name less, but always mean at least this much.
const SMALLEST_DICTIONARY: u32 = 1 << 12;

pub type LzmaDecoder<R> = Decoder<LzmaStream<R>>;

/// What goes before LZMA data: the properties and the size of the dictionary.
pub type LzmaHeader = [u8; 5];

impl<R: Read> LzmaDecoder<R> {
    /// For data that unpacks to `size` bytes.
    pub fn new(mut source: R, header: LzmaHeader, size: u64) -> io::Result<Self> {
        let [properties, dictionary_size @ ..] = header;
        let properties = Properties::from_byte(properties).ok_or(Damaged)?;
        let dictionary_size = u64::from(u32::from_le_bytes(dictionary_size).max(SMALLEST_DICTIONARY));
        let start: [u8; RangeDecoder::START_SIZE] = read_bytes(&mut source)?;
        let coder = RangeDecoder::new(&start)?.continue_in(&[]);
        let stream = LzmaStream { source, packed: Vec::new(), has_more_packed: true, coder, left: size };

        Ok(Self::unpacking(stream, Unpacker::new(dictionary_size.min(size) as usize, properties)?))
    }
}

/// Packed data without any marks in it.
pub struct LzmaStream<R> {
    source: R,
    /// What was read of the packed data, but not used yet.
    packed: Vec<u8>,
    has_more_packed: bool,
    coder: RangeDecoder<'static>,
    /// How much is still to be unpacked.
    left: u64,
}

impl<R: Read> LzmaStream<R> {
    fn fill_buffer(&mut self) -> io::Result<()> {
        let room = BUFFER_SIZE - self.packed.len();
        let read = self.source.by_ref().take(room as u64).read_to_end(&mut self.packed)?;
        self.has_more_packed = read == room;

        Ok(())
    }

    /// Whether the packed data ends with the data, or with the mark that some encoders put there.
    fn is_finished(&mut self, unpacker: &mut Unpacker) -> io::Result<bool> {
        self.fill_buffer()?;
        let mut coder = self.coder.continue_in(&self.packed);

        Ok(coder.is_finished() || unpacker.skip_end_mark(&mut coder) && coder.is_finished())
    }
}

impl<R: Read> PackedStream for LzmaStream<R> {
    fn unpack_more(&mut self, unpacker: &mut Unpacker) -> io::Result<bool> {
        if self.left == 0 {
            return if self.is_finished(unpacker)? { Ok(false) } else { Err(Damaged.into()) };
        }

        self.fill_buffer()?;
        let kept_back = if self.has_more_packed { LONGEST_STEP } else { 0 };
        let limits =
            Limits { unpacked: self.left.min(LARGEST_RUN as u64) as usize, packed: self.packed.len() - kept_back };
        let mut coder = self.coder.continue_in(&self.packed);
        let unpacked = unpacker.run(&mut coder, limits)?;

        let used = coder.position();
        if used > self.packed.len() {
            return Err(Damaged.into());
        }

        self.coder = coder.continue_in(&[]);
        self.packed.drain(..used);
        self.left -= unpacked as u64;

        Ok(true)
    }
}
