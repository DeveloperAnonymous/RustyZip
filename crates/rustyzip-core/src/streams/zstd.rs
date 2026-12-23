use std::io::{self, BufRead, Write};
use std::thread;

use zstd::stream::read::Decoder;
use zstd::zstd_safe::zstd_sys::ZSTD_EndDirective;
use zstd::zstd_safe::{CCtx, CParameter, InBuffer, OutBuffer, get_error_name};

use crate::error::Result;
use crate::levels::zstd_stream_level;
use crate::memory::physical_memory;
use crate::options::{LEVEL_FASTEST, LEVEL_MAXIMUM, LEVEL_ULTRA};

use super::StreamSettings;
use super::read_ahead::ChunkReader;
use super::tally::Tally;

const OUTPUT_SIZE: usize = 128 << 10;
/// Small, because zstd does not look up from the end of its work before it has filled this.
const LAST_OUTPUT_SIZE: usize = 16 << 10;

const JOB_SIZE: u32 = 8 << 20;
const LARGE_JOB_SIZE: u32 = 16 << 20;
/// Every job starts with a look at the data before it. This stands for half as much as it could.
const OVERLAP: u32 = 8;

const SMALLEST_JOB_SIZE: u32 = 128 << 20;
/// The tables of level 22 take 641 MiB, the rest is for the data of a job before and after it is
/// packed.
const SMALLEST_WORKER_MEMORY: u64 = 1 << 30;
const SHARE_OF_MEMORY: u64 = 2;

/// The largest window there is, as a power of two. Without being told, zstd refuses to unpack what
/// was packed with more than 128 MiB.
const LARGEST_WINDOW: u32 = 31;

pub(super) fn encode<W: Write>(data: ChunkReader, output: W, settings: StreamSettings) -> Result<()> {
    let mut context = CCtx::create();

    for parameter in parameters(data.expected_size, settings) {
        context.set_parameter(parameter).map_err(encoder_error)?;
    }

    let encoder = Encoder {
        context: &mut context,
        output,
        tally: data.tally,
        space: vec![0; OUTPUT_SIZE],
        taken: 0,
        encoded: 0,
        packed: 0,
    };

    let encoded = encoder.run(data);
    if encoded.is_err() {
        // This waits until the threads are done with their jobs, which can take long.
        thread::spawn(move || drop(context));
    }

    encoded
}

fn parameters(size: u64, settings: StreamSettings) -> Vec<CParameter> {
    let jobs = Jobs::new(size, settings);
    let count = size.div_ceil(u64::from(jobs.size)).max(1);
    let mut parameters = vec![
        CParameter::CompressionLevel(zstd_stream_level(settings.level) as i32),
        CParameter::ChecksumFlag(true),
        CParameter::NbWorkers(count.min(jobs.at_once) as u32),
        CParameter::JobSize(jobs.size),
    ];

    if size <= i32::MAX as u64 {
        // Zero stands for a size that is not known, which takes the largest tables.
        parameters.push(CParameter::SrcSizeHint(size.max(1) as u32));
    }

    let looks_far_back = settings.level > LEVEL_FASTEST;
    if looks_far_back {
        parameters.extend([CParameter::EnableLongDistanceMatching(true), CParameter::OverlapSizeLog(OVERLAP)]);
    }

    parameters
}

/// How the data is cut up for the threads.
struct Jobs {
    size: u32,
    at_once: u64,
}

impl Jobs {
    fn new(data_size: u64, settings: StreamSettings) -> Self {
        let threads = settings.threads as u64;

        match settings.level {
            LEVEL_ULTRA => Self::for_smallest_file(data_size, threads),
            LEVEL_MAXIMUM.. => Self { size: LARGE_JOB_SIZE, at_once: threads },
            _ => Self { size: JOB_SIZE, at_once: threads },
        }
    }

    fn for_smallest_file(data_size: u64, threads: u64) -> Self {
        let memory = physical_memory().unwrap_or(u64::MAX) / SHARE_OF_MEMORY;
        let at_once = (memory / SMALLEST_WORKER_MEMORY).clamp(1, threads);
        let keeps_all_busy = data_size >= at_once * u64::from(SMALLEST_JOB_SIZE);
        let size = if keeps_all_busy { SMALLEST_JOB_SIZE } else { SMALLEST_JOB_SIZE / 2 };

        Self { size, at_once }
    }
}

struct Encoder<'a, W> {
    context: &'a mut CCtx<'static>,
    output: W,
    tally: &'a Tally<'a>,
    space: Vec<u8>,
    taken: u64,
    encoded: u64,
    packed: u64,
}

impl<W: Write> Encoder<'_, W> {
    fn run(mut self, mut data: ChunkReader) -> Result<()> {
        while let Some(chunk) = data.next_chunk()? {
            let mut input = InBuffer::around(&chunk);
            while input.pos() < chunk.len() {
                self.step(&mut input, ZSTD_EndDirective::ZSTD_e_continue)?;
            }

            self.taken += chunk.len() as u64;
        }

        self.space.truncate(LAST_OUTPUT_SIZE);

        while self.step(&mut InBuffer::around(&[]), ZSTD_EndDirective::ZSTD_e_end)? > 0 {}

        self.report(self.taken, self.taken);

        Ok(())
    }

    /// Goes on with the work, and returns the least number of bytes that are still to come out.
    fn step(&mut self, input: &mut InBuffer, directive: ZSTD_EndDirective) -> Result<usize> {
        self.tally.progress.check_cancelled()?;
        let mut packed = OutBuffer::around(&mut self.space[..]);
        let remaining = self.context.compress_stream2(&mut packed, input, directive).map_err(encoder_error)?;
        self.output.write_all(packed.as_slice())?;

        let state = self.context.get_frame_progression();
        let written_share = state.flushed as f64 / state.produced.max(1) as f64;
        self.report(state.consumed, (state.consumed as f64 * written_share) as u64);

        Ok(remaining)
    }

    /// Notes how much of the data is encoded, and how much is in the archive.
    fn report(&mut self, encoded: u64, packed: u64) {
        self.tally.add_encoded(encoded.saturating_sub(self.encoded));
        self.tally.add_packed(packed.saturating_sub(self.packed));
        self.encoded = self.encoded.max(encoded);
        self.packed = self.packed.max(packed);
    }
}

fn encoder_error(code: usize) -> io::Error {
    io::Error::other(get_error_name(code))
}

pub(super) fn decoder<R: BufRead>(source: R) -> io::Result<Decoder<'static, R>> {
    let mut decoder = Decoder::with_buffer(source)?;
    decoder.window_log_max(LARGEST_WINDOW)?;

    Ok(decoder)
}
