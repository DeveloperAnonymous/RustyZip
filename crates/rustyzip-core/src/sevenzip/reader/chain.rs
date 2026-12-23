//! Connects the methods that a block went through, so that its data comes out at the end.

use std::io::{self, BufReader, Cursor, Read, Seek};
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread::Scope;

use deflate64::Deflate64Decoder;
use flate2::read::DeflateDecoder;
use lzma_rust2::filter::bcj2::Bcj2Reader;
use ppmd_rust::Ppmd7Decoder;
use rustyzip_lzma::{Lzma2Decoder, LzmaDecoder, dictionary_from_code};
use sevenz_rust2::{Block, Coder, EncoderMethod};

use super::decoding::{CHUNK_SIZE, STREAM_BUFFER, damaged, io_or_damage};
use super::decryption::PackedStream;
use super::filter::filter_of;
use super::plan::Contents;
use crate::error::{Error, Result};
use crate::filters::Restored;
use crate::streams::Bzip2Reader;

const CHUNKS_AHEAD: usize = (STREAM_BUFFER / CHUNK_SIZE) as usize;

type Data<'s> = Box<dyn Read + Send + 's>;

/// Opens the data of a block, whose packed data `source` reads. If it is large and comes together
/// from several streams, threads of `helpers` unpack those.
pub(super) fn open<'s, 'scope, S: Read + Seek + Send>(
    (contents, block): (&'s Contents<'s>, usize),
    source: &'scope mut S,
    helpers: &'scope Scope<'scope, '_>,
) -> Result<Data<'scope>>
where
    's: 'scope,
{
    let packed = contents.packed_streams(block).ok_or_else(damaged)?;
    let block = &contents.archive.blocks[block];
    let last = (0..block.coders.len())
        .find(|&index| block.bind_pairs().all(|(_, output)| output != index as u64))
        .ok_or_else(damaged)?;
    let waiting = block.coders.iter().map(Some).collect();

    Chain { contents, block, packed, waiting, source: Some(source), helpers }.output_of(last)
}

struct Chain<'scope, 'env, 's, S> {
    contents: &'s Contents<'s>,
    block: &'s Block,
    packed: Vec<PackedStream>,
    /// The methods that are not connected yet. Each can only be used once, whatever a damaged
    /// archive says.
    waiting: Vec<Option<&'s Coder>>,
    /// For the first stream. Its buffer may still hold what follows the block before.
    source: Option<&'scope mut S>,
    helpers: &'scope Scope<'scope, 'env>,
}

impl<'scope, 's: 'scope, S: Read + Seek + Send> Chain<'scope, '_, 's, S> {
    /// The data that comes out of the method at `index`.
    fn output_of(&mut self, index: usize) -> Result<Data<'scope>> {
        let coder = self.waiting.get_mut(index).and_then(Option::take).ok_or_else(damaged)?;
        let first_input = self.block.coders[..index].iter().map(Coder::num_in_streams).sum();
        let size = self.block.get_unpack_size_at_index(index);
        let output: Data = match coder.encoder_method_id() {
            EncoderMethod::ID_AES256_SHA256 => self.decrypted(coder, first_input)?,
            EncoderMethod::ID_BCJ2 => Box::new(Bcj2Reader::new(self.streams_of_programs(first_input, size)?, size)),
            _ => decoder(coder, self.input(first_input)?, size)?,
        };

        Ok(Box::new(output.take(size)))
    }

    /// What the method with the input `number` reads.
    fn input(&mut self, number: u64) -> Result<Data<'scope>> {
        if let Some(stream) = self.packed_stream(number).cloned() {
            return self.open(stream);
        }

        let (_, output) = self.block.bind_pairs().find(|(input, _)| *input == number).ok_or_else(damaged)?;

        self.output_of(output as usize)
    }

    fn packed_stream(&self, input: u64) -> Option<&PackedStream> {
        let stream = self.block.packed_streams().iter().position(|number| *number == input)?;

        self.packed.get(stream)
    }

    fn open(&mut self, stream: PackedStream) -> Result<Data<'scope>> {
        match self.source.take() {
            Some(source) => packed_data(stream, source),
            None => packed_data(stream, self.contents.source.clone()),
        }
    }

    fn decrypted(&mut self, coder: &Coder, input: u64) -> Result<Data<'scope>> {
        let stream = self.packed_stream(input).cloned().ok_or_else(damaged)?;
        let decryption = self.contents.keys.decryption(coder.properties()).ok_or_else(|| not_supported(coder))?;

        self.open(PackedStream { decryption: Some(decryption), ..stream })
    }

    /// The rest of the programs, the targets of calls and of jumps, and the decisions.
    fn streams_of_programs(&mut self, first_input: u64, size: u64) -> Result<Vec<Data<'scope>>> {
        const STREAMS: u64 = 4;

        (first_input..first_input + STREAMS)
            .map(|number| {
                let data = self.input(number)?;
                let is_small = size <= STREAM_BUFFER;

                Ok(if is_small { data } else { Box::new(ReadAhead::new(data, self.helpers)) })
            })
            .collect()
    }
}

fn packed_data<'d>(stream: PackedStream, source: impl Read + Seek + Send + 'd) -> Result<Data<'d>> {
    let size = stream.place.end - stream.place.start;
    let mut packed = stream.open(source);
    packed.go_to(stream.place.start)?;

    Ok(Box::new(packed.take(size)))
}

/// Undoes a method that reads a single stream.
fn decoder<'d>(coder: &Coder, packed: Data<'d>, size: u64) -> Result<Data<'d>> {
    let properties = coder.properties();
    let data: Data = match coder.encoder_method_id() {
        EncoderMethod::ID_COPY => packed,
        EncoderMethod::ID_LZMA => {
            let header = *properties.first_chunk().ok_or_else(damaged)?;
            Box::new(LzmaDecoder::new(packed, header, size).map_err(io_or_damage)?)
        }
        EncoderMethod::ID_LZMA2 => {
            let dictionary =
                properties.first().and_then(|&property| dictionary_from_code(property)).ok_or_else(damaged)?;
            Box::new(Lzma2Decoder::new(packed, u64::from(dictionary).min(size) as usize)?)
        }
        EncoderMethod::ID_PPMD => {
            let [order, memory @ ..]: [u8; 5] = *properties.first_chunk().ok_or_else(damaged)?;
            Box::new(Ppmd7Decoder::new(BufReader::new(packed), u32::from(order), u32::from_le_bytes(memory))?)
        }
        EncoderMethod::ID_BZIP2 => Box::new(Bzip2Reader::new(packed)),
        EncoderMethod::ID_DEFLATE => Box::new(DeflateDecoder::new(packed)),
        EncoderMethod::ID_DEFLATE64 => Box::new(Deflate64Decoder::new(packed)),
        EncoderMethod::ID_ZSTD => Box::new(zstd::Decoder::new(packed)?),
        _ => {
            let filter = filter_of(coder).ok_or_else(|| not_supported(coder))?;
            Box::new(Restored::new(packed, Some(filter)))
        }
    };

    Ok(data)
}

fn not_supported(coder: &Coder) -> Error {
    let id = coder.encoder_method_id();
    let name = match EncoderMethod::by_id(id) {
        Some(method) => method.name().to_string(),
        None => id.iter().map(|byte| format!("{byte:02X}")).collect(),
    };
    let text = format!("the way it is packed is not supported: {name}");

    Error::Io(io::Error::new(io::ErrorKind::Unsupported, text))
}

/// Data that another thread unpacks.
struct ReadAhead {
    chunks: Receiver<io::Result<Vec<u8>>>,
    chunk: Cursor<Vec<u8>>,
}

impl ReadAhead {
    fn new<'scope>(mut data: Data<'scope>, helpers: &'scope Scope<'scope, '_>) -> Self {
        let (sender, chunks) = sync_channel(CHUNKS_AHEAD);
        helpers.spawn(move || {
            loop {
                let mut chunk = Vec::with_capacity(CHUNK_SIZE as usize);
                let read = data.by_ref().take(CHUNK_SIZE).read_to_end(&mut chunk);
                let is_last = chunk.is_empty() || read.is_err();
                let is_taken = sender.send(Ok(chunk)).is_ok();

                if let Err(error) = read {
                    let _ = sender.send(Err(error));
                }

                if is_last || !is_taken {
                    return;
                }
            }
        });

        Self { chunks, chunk: Cursor::default() }
    }
}

impl Read for ReadAhead {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        let is_used_up = self.chunk.position() == self.chunk.get_ref().len() as u64;
        if is_used_up && let Ok(chunk) = self.chunks.recv() {
            self.chunk = Cursor::new(chunk?);
        }

        self.chunk.read(space)
    }
}
