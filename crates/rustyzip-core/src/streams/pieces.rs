//! Packs and unpacks the independent pieces of a stream side by side.

use std::io::{self, Read};

use crate::error::{Error, Result};
use crate::progress::{PartProgress, Progress};

use super::DecoderSettings;
use super::loaded::Loaded;
use super::ordered_jobs::OrderedJobs;
use super::read_ahead::ChunkReader;

/// How to pack a stream as pieces that can be unpacked on their own.
#[derive(Debug, Clone, Copy)]
pub(super) struct PieceCodec<P> {
    pub level: u8,
    pub threads: usize,
    pub pack: fn(&[u8], u8) -> io::Result<P>,
}

/// Packs the data piece by piece. `cut` takes the pieces out of the data, and `write` gets what is
/// made of them. Data without any bytes makes one empty piece.
pub(super) fn pack_pieces<P: Send + 'static>(
    mut data: ChunkReader,
    codec: PieceCodec<P>,
    (mut cut, mut write): (impl FnMut(&mut ChunkReader) -> Result<Vec<u8>>, impl FnMut(P) -> io::Result<()>),
) -> Result<()> {
    let PieceCodec { level, threads, pack } = codec;
    let tally = data.tally;
    let mut jobs = OrderedJobs::new(threads, tally.progress)?;
    let mut next_piece = Some(cut(&mut data)?);

    loop {
        while !jobs.is_full()
            && let Some(piece) = next_piece.take()
        {
            let memory = 2 * piece.len() as u64;
            jobs.add(memory, move || (piece.len() as u64, pack(&piece, level)));
            next_piece = Some(cut(&mut data)?).filter(|piece| !piece.is_empty());
        }

        let Some((size, packed)) = jobs.next_result()? else {
            return Ok(());
        };
        write(packed?)?;
        tally.add_encoded(size);
        tally.add_packed(size);
    }
}

/// The data of a piece. It is unpacked before anyone reads it, unless the piece is damaged: then
/// reading gives what comes before the damage, and the error.
pub(super) type Unpacked = Box<dyn Read + Send>;

/// A packed file that may consist of pieces that can be unpacked on their own.
pub(super) trait Pieces {
    type Piece: Send + 'static;

    /// The next piece, or `None` where the file ends or cannot be cut any further.
    fn next_piece(&mut self) -> io::Result<Option<Self::Piece>>;

    /// How much memory `piece` takes, and what is made of it.
    fn memory(piece: &Self::Piece) -> u64;

    /// About how much data comes out of `piece`.
    fn data_size(piece: &Self::Piece) -> u64;

    fn unpack(piece: Self::Piece) -> Unpacked;

    /// Unpacks what did not come out as a piece, or gives `None` when nothing is left.
    fn unpack_rest<'r>(self) -> io::Result<Option<Box<dyn Read + 'r>>>
    where
        Self: 'r;
}

/// Unpacks the pieces of a file on all threads, and what cannot be cut into pieces on one.
pub(super) struct PieceReader<'p, P: Pieces> {
    /// What is not cut into pieces yet.
    packed: Option<P>,
    loaded: Loaded,
    jobs: OrderedJobs<'p, UnpackedPiece>,
    rest: Option<Box<dyn Read + 'p>>,
    /// `None` at the end, and after an error.
    current: Option<Box<dyn Read + 'p>>,
    progress: &'p Progress,
}

impl<'p, P: Pieces + 'p> PieceReader<'p, P> {
    /// The packed file counts what is read of it in `loaded`. What is read of pieces is taken out of
    /// that, because it is not done before their data is.
    pub fn new(packed: P, (settings, loaded): (DecoderSettings<'p>, Loaded)) -> Result<Self> {
        Ok(Self {
            packed: Some(packed),
            loaded,
            jobs: OrderedJobs::new(settings.threads, settings.progress)?,
            rest: None,
            current: Some(Box::new(io::empty())),
            progress: settings.progress,
        })
    }

    /// The data after the current piece.
    fn next_unpacked(&mut self) -> Result<Option<Box<dyn Read + 'p>>> {
        while !self.jobs.is_full() && self.start_job() {}

        match self.jobs.next_result()? {
            Some(piece) => Ok(Some(Box::new(piece.counted(self.progress)))),
            None => Ok(self.rest.take()),
        }
    }

    /// Returns whether there was a piece to start a job for.
    fn start_job(&mut self) -> bool {
        let Some(mut packed) = self.packed.take() else {
            return false;
        };

        let rest = match packed.next_piece() {
            Ok(Some(piece)) => {
                let memory = P::memory(&piece);
                let size = P::data_size(&piece);
                let packed_size = self.loaded.take();
                self.jobs.add(memory, move || UnpackedPiece { data: P::unpack(piece), size, packed_size });
                self.packed = Some(packed);

                return true;
            }
            Ok(None) => packed.unpack_rest(),
            Err(error) => Err(error),
        };
        self.rest = rest.unwrap_or_else(|error| Some(Box::new(Failure::new(error))));

        false
    }
}

struct UnpackedPiece {
    data: Unpacked,
    /// About how much data that is.
    size: u64,
    packed_size: u64,
}

impl UnpackedPiece {
    fn counted(self, progress: &Progress) -> CountedPiece<'_> {
        CountedPiece {
            data: self.data,
            position: 0,
            packed_share: self.packed_size as f64 / self.size as f64,
            progress: PartProgress::new(progress, self.packed_size),
        }
    }
}

/// The data of a piece. Its packed size is counted while the data is read.
struct CountedPiece<'p> {
    data: Unpacked,
    position: u64,
    /// The packed size of the piece against the size of its data.
    packed_share: f64,
    progress: PartProgress<'p>,
}

impl Read for CountedPiece<'_> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        let read = self.data.read(space)?;
        self.position += read as u64;

        match read {
            0 => self.progress.finish(),
            _ => self.progress.count_to((self.position as f64 * self.packed_share) as u64),
        }

        Ok(read)
    }
}

/// Stands where data ends because of an error, which only comes out once.
pub(super) struct Failure(Option<io::Error>);

impl Failure {
    pub fn new(error: io::Error) -> Self {
        Self(Some(error))
    }
}

impl Read for Failure {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        self.0.take().map_or(Ok(0), Err)
    }
}

impl<'p, P: Pieces + 'p> Read for PieceReader<'p, P> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        if space.is_empty() {
            return Ok(0);
        }

        while let Some(mut current) = self.current.take() {
            let read = current.read(space)?;
            if read > 0 {
                self.current = Some(current);

                return Ok(read);
            }

            self.current = self.next_unpacked().map_err(into_io_error)?;
        }

        Ok(0)
    }
}

fn into_io_error(error: Error) -> io::Error {
    match error {
        Error::Io(error) => error,
        other => io::Error::other(other),
    }
}
