//! Puts files into an archive as they are.

use std::io::{Seek, Write};
use std::thread;

use rustyzip_lzma::{Piece, Supply};

use super::archive::Archive;
use super::job::Job;
use super::recipe::{Coder, PackedFile};
use crate::error::Result;
use crate::progress::Progress;

const CODER_ID: &[u8] = &[0x00];
const SMALLEST_BUFFER: u64 = 1 << 20;
const LARGEST_BUFFER: u64 = 64 << 20;

/// Stores the folders of `job`. Gives the files that turned out to have no data.
pub(crate) fn store<W: Write + Seek>(archive: &mut Archive<W>, job: Job) -> Result<Vec<usize>> {
    let size: u64 = job.folder_sizes().iter().sum();
    let mut buffer = vec![0; size.clamp(SMALLEST_BUFFER, LARGEST_BUFFER) as usize];
    let mut next_buffer = buffer.clone();
    let mut supply = job.supply();

    let mut pieces = supply.fill(&mut buffer)?;
    while !pieces.is_empty() {
        pieces = thread::scope(|scope| {
            let reader = scope.spawn(|| supply.fill(&mut next_buffer));
            write_pieces(archive, &buffer, (pieces, job.progress))?;

            reader.join().expect("reading does not panic")
        })?;
        std::mem::swap(&mut buffer, &mut next_buffer);
    }

    Ok(supply.into_empty_files())
}

fn write_pieces<W: Write + Seek>(
    archive: &mut Archive<W>,
    data: &[u8],
    (pieces, progress): (Vec<Piece<Vec<PackedFile>>>, &Progress),
) -> Result<()> {
    let mut rest = data;

    for Piece { length, ending } in pieces {
        let (piece, others) = rest.split_at(length);
        archive.write(piece)?;
        progress.advance(length as u64);
        progress.add_packed(length as u64);

        if let Some(files) = ending {
            archive.end_folder(vec![Coder::new(CODER_ID, Vec::new())], files)?;
        }

        rest = others;
    }

    Ok(())
}
