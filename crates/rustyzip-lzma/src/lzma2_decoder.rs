use std::io::{self, Read};

use crate::chunks::{NEW_DICTIONARY_TOO, NEW_STATE_AND_PROPERTIES, PACKED, RAW, RAW_WITH_NEW_DICTIONARY, RESET_BITS};
use crate::decoder::{Decoder, PackedStream, read_bytes};
use crate::model::Model;
use crate::range_decoder::RangeDecoder;
use crate::unpacker::{Limits, Unpacker};
use crate::{Damaged, END_OF_STREAM, Properties};

const MOST_LITERAL_BITS: u32 = 4;

pub type Lzma2Decoder<R> = Decoder<Lzma2Stream<R>>;

impl<R: Read> Lzma2Decoder<R> {
    pub fn new(source: R, dictionary_size: usize) -> io::Result<Self> {
        let stream = Lzma2Stream { source, packed: Vec::new(), properties: None };

        Ok(Self::unpacking(stream, Unpacker::new(dictionary_size, Properties::default())?))
    }
}

/// Chunks that are either packed or not.
pub struct Lzma2Stream<R> {
    source: R,
    packed: Vec<u8>,
    /// `None` until the stream tells them, which it has to do after every new dictionary.
    properties: Option<Properties>,
}

impl<R: Read> PackedStream for Lzma2Stream<R> {
    fn unpack_more(&mut self, unpacker: &mut Unpacker) -> io::Result<bool> {
        let [control] = read_bytes(&mut self.source)?;
        match control {
            END_OF_STREAM => return Ok(false),
            RAW_WITH_NEW_DICTIONARY => {
                self.start_new_dictionary(unpacker);
                self.add_raw_chunk(unpacker)?;
            }
            RAW => self.add_raw_chunk(unpacker)?,
            PACKED.. => self.unpack_chunk(control, unpacker)?,
            _ => return Err(Damaged.into()),
        }

        Ok(true)
    }
}

impl<R: Read> Lzma2Stream<R> {
    fn start_new_dictionary(&mut self, unpacker: &mut Unpacker) {
        unpacker.window.clear();
        self.properties = None;
    }

    fn add_raw_chunk(&mut self, unpacker: &mut Unpacker) -> io::Result<()> {
        let size = usize::from(u16::from_be_bytes(read_bytes(&mut self.source)?)) + 1;

        unpacker.window.add_from(&mut self.source, size)
    }

    fn unpack_chunk(&mut self, control: u8, unpacker: &mut Unpacker) -> io::Result<()> {
        let [size_middle, size_low, packed_high, packed_low] = read_bytes(&mut self.source)?;
        let size_high = control & !(PACKED | RESET_BITS);
        let size = u32::from_be_bytes([0, size_high, size_middle, size_low]) as usize + 1;
        let packed_size = usize::from(u16::from_be_bytes([packed_high, packed_low])) + 1;
        self.reset(control & RESET_BITS, unpacker)?;
        self.packed.resize(packed_size, 0);
        self.source.read_exact(&mut self.packed)?;

        let mut coder = RangeDecoder::new(&self.packed)?;
        unpacker.run(&mut coder, Limits { unpacked: size, packed: packed_size })?;

        let is_whole = coder.is_finished() && !unpacker.window.has_unfinished_copy();
        if !is_whole {
            return Err(Damaged.into());
        }

        Ok(())
    }

    /// Forgets what a packed chunk says at its start.
    fn reset(&mut self, kind: u8, unpacker: &mut Unpacker) -> io::Result<()> {
        if kind == NEW_DICTIONARY_TOO {
            self.start_new_dictionary(unpacker);
        }

        if kind >= NEW_STATE_AND_PROPERTIES {
            let [byte] = read_bytes(&mut self.source)?;
            self.properties = Properties::from_byte(byte).filter(is_allowed);
        }

        let properties = self.properties.ok_or(Damaged)?;

        if kind > 0 {
            unpacker.model = Model::new(properties);
        }

        Ok(())
    }
}

fn is_allowed(properties: &Properties) -> bool {
    properties.literal_context_bits + properties.literal_position_bits <= MOST_LITERAL_BITS
}
