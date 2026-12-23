//! The codecs of compressed streams, which hold a tar or a single file.

mod bzip2;
mod gzip;
mod loaded;
mod ordered_jobs;
mod pieces;
mod read_ahead;
mod tally;
mod xz;
mod zstd;

use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek, Write};
use std::thread;

use crate::error::Result;
use crate::format::StreamCodec;
use crate::progress::Progress;
use crate::thread_pool::build_pool;

pub(crate) use bzip2::Bzip2Reader;
pub(crate) use read_ahead::{Chunk, Loader, PIECE_SIZE, append_file};

use loaded::{CountedFile, Loaded};
use pieces::PieceReader;
use read_ahead::{ChunkReader, read_ahead};
use tally::Tally;

/// How much of an archive is read at once.
pub(crate) const READ_BUFFER_SIZE: usize = 1 << 20;

/// The settings every stream codec takes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StreamSettings<'p> {
    pub level: u8,
    pub threads: usize,
    pub dictionary_size: Option<u32>,
    pub progress: &'p Progress,
}

/// How to pack a stream, and how large it should be before that.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StreamJob<'p> {
    pub codec: Option<StreamCodec>,
    pub expected_size: u64,
    pub settings: StreamSettings<'p>,
}

/// Packs what `queue` asks the loader for. The files are read while the codec works.
pub(crate) fn pack<'a, W: Write + Seek>(
    job: StreamJob<'a>,
    output: W,
    queue: impl FnOnce(&mut Loader<'a>) -> Result<()> + Send,
) -> Result<()> {
    let settings = job.settings;
    let pool = build_pool(settings.threads)?;
    let tally = Tally::new(settings.progress);

    thread::scope(|scope| {
        let (loader, data) = read_ahead(pool, job.expected_size, &tally);
        scope.spawn(|| loader.run(queue));

        encode(job, data, output)
    })
}

fn encode<W: Write + Seek>(job: StreamJob, data: ChunkReader, output: W) -> Result<()> {
    let settings = job.settings;

    match job.codec {
        None => store(data, output),
        Some(StreamCodec::Gzip) => gzip::encode(data, output, settings),
        Some(StreamCodec::Bzip2) => bzip2::encode(data, output, settings),
        Some(StreamCodec::Xz) => xz::encode(data, output, settings),
        Some(StreamCodec::Zstd) => zstd::encode(data, output, settings),
    }
}

fn store<W: Write>(mut data: ChunkReader, mut output: W) -> Result<()> {
    while let Some(chunk) = data.next_chunk()? {
        output.write_all(&chunk)?;
        data.tally.add_encoded(chunk.len() as u64);
        data.tally.add_packed(chunk.len() as u64);
    }

    Ok(())
}

/// Unpacks `source`, and counts how much of it is done with. What is damaged is only noticed by
/// reading to the end.
pub(crate) fn decoder<'r, R: Read + 'r>(
    codec: StreamCodec,
    source: R,
    settings: DecoderSettings<'r>,
) -> Result<Box<dyn Read + 'r>> {
    let loaded = Loaded::default();
    let file = CountedFile::new(BufReader::with_capacity(READ_BUFFER_SIZE, source), loaded.clone());
    let cutting = (settings, loaded.clone());
    let data: Box<dyn Read + 'r> = match codec {
        StreamCodec::Gzip => Box::new(PieceReader::new(gzip::Members::new(file), cutting)?),
        StreamCodec::Bzip2 => Box::new(PieceReader::new(bzip2::Blocks::new(file), cutting)?),
        StreamCodec::Xz => {
            let file = xz::XzFile::new(file).map_err(in_plain_words)?;

            Box::new(PieceReader::new(file, cutting)?)
        }
        StreamCodec::Zstd => Box::new(zstd::decoder(file)?),
    };

    Ok(Box::new(UnpackedData { data, loaded, progress: settings.progress, failure: None }))
}

/// Unpacks an .xz file on the thread that reads it, which is all that a small one is worth.
pub(crate) fn small_xz_decoder<'r>(file: impl BufRead + 'r) -> io::Result<impl Read + 'r> {
    xz::XzFile::new(file)?.in_order()
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DecoderSettings<'p> {
    pub threads: usize,
    pub progress: &'p Progress,
}

/// Fails once the job is cancelled. The source does that too, but a little of it can be a lot
/// of data.
struct UnpackedData<'r> {
    data: Box<dyn Read + 'r>,
    /// What was read of the source to get at the data.
    loaded: Loaded,
    progress: &'r Progress,
    /// Why there is no more data. A tar tries to go on with its next file, and that fails for the
    /// same reason.
    failure: Option<(ErrorKind, String)>,
}

impl Read for UnpackedData<'_> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        self.progress.check_cancelled()?;

        if let Some((kind, message)) = &self.failure {
            return Err(io::Error::new(*kind, message.clone()));
        }

        let read = self
            .data
            .read(space)
            .map_err(in_plain_words)
            .inspect_err(|error| self.failure = Some((error.kind(), error.to_string())));
        self.progress.advance(self.loaded.take());

        read
    }
}

/// Every decoder has its own words for data that makes no sense.
fn in_plain_words(error: io::Error) -> io::Error {
    match error.kind() {
        ErrorKind::UnexpectedEof => ends_too_early(),
        ErrorKind::InvalidData | ErrorKind::InvalidInput => damaged(),
        _ => error,
    }
}

pub(crate) fn ends_too_early() -> io::Error {
    io::Error::new(ErrorKind::UnexpectedEof, "the archive ends too early")
}

fn damaged() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "the archive is damaged")
}
