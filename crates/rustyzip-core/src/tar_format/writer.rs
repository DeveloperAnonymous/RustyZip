use std::fs::{self, Metadata};
use std::io::{self, Seek, Write};
use std::mem;
use std::time::SystemTime;

use tar::{Header, HeaderMode};

use crate::error::{Error, Result};
use crate::format::StreamCodec;
use crate::progress::Progress;
use crate::source::{SourceEntry, warn_left_out};
use crate::streams::{Chunk, Loader, PIECE_SIZE, StreamJob, StreamSettings, append_file, pack};

const BLOCK_SIZE: u64 = 512;
const END_SIZE: u64 = 2 * BLOCK_SIZE;
const LONGEST_SHORT_NAME: u64 = 100;

pub(crate) fn compress<W: Write + Seek>(
    sources: &[SourceEntry],
    output: W,
    codec: Option<StreamCodec>,
    settings: StreamSettings,
    progress: &Progress,
) -> Result<()> {
    let job = StreamJob { codec, expected_size: tar_size(sources), settings };

    pack(job, output, |loader| {
        for source in sources {
            queue_member(source, loader, progress)?;
        }

        queue_zeros(END_SIZE, loader)
    })
}

/// The size of the tar, if the files are still as the walk found them.
fn tar_size(sources: &[SourceEntry]) -> u64 {
    let members = sources.iter().map(|source| header_size(source) + source.size.next_multiple_of(BLOCK_SIZE));

    members.sum::<u64>() + END_SIZE
}

/// A long name takes an entry of its own.
fn header_size(source: &SourceEntry) -> u64 {
    let name_size = source.archive_path.len() as u64;
    if name_size <= LONGEST_SHORT_NAME {
        return BLOCK_SIZE;
    }

    2 * BLOCK_SIZE + (name_size + 1).next_multiple_of(BLOCK_SIZE)
}

fn queue_member<'a>(source: &'a SourceEntry, loader: &mut Loader<'a>, progress: &'a Progress) -> Result<()> {
    if source.is_dir {
        return loader.add(0, || folder_member(source, progress));
    }

    if source.size <= PIECE_SIZE {
        return loader.add(source.size, || small_member(source, progress));
    }

    queue_large_member(source, loader, progress)
}

/// A folder that cannot be looked at is left out like a file that cannot be opened.
fn folder_member(source: &SourceEntry, progress: &Progress) -> Result<Chunk> {
    let bytes = match fs::metadata(&source.disk_path) {
        Ok(metadata) => member_header(&source.archive_path, &metadata, 0)?,
        Err(error) => {
            warn_left_out(progress, &source.disk_path, error);

            Vec::new()
        }
    };

    Ok(Chunk { bytes, file_bytes: 0 })
}

fn small_member(source: &SourceEntry, progress: &Progress) -> Result<Chunk> {
    let Some(open) = source.open(progress) else {
        return Ok(Chunk::default());
    };

    let mut bytes = member_header(&source.archive_path, &open.file.metadata()?, open.size)?;
    append_file(&mut bytes, &open.file, 0..open.size).map_err(Error::at(&source.disk_path))?;
    bytes.resize(bytes.len().next_multiple_of(BLOCK_SIZE as usize), 0);

    Ok(Chunk { bytes, file_bytes: open.size })
}

fn queue_large_member<'a>(source: &'a SourceEntry, loader: &mut Loader<'a>, progress: &Progress) -> Result<()> {
    let Some(open) = source.open(progress) else {
        loader.correct_total(source.size, 0);

        return Ok(());
    };

    let size = open.size;
    let header = member_header(&source.archive_path, &open.file.metadata()?, size)?;
    loader.correct_total(source.size, size);
    loader.add(0, || Ok(Chunk { bytes: header, file_bytes: 0 }))?;
    loader.add_pieces(open, &source.disk_path)?;

    queue_zeros(size.next_multiple_of(BLOCK_SIZE) - size, loader)
}

fn queue_zeros(count: u64, loader: &mut Loader) -> Result<()> {
    loader.add(0, move || Ok(Chunk { bytes: vec![0; count as usize], file_bytes: 0 }))
}

/// What a tar has before the data of a member. A long name takes an extra entry.
fn member_header(path: &str, metadata: &Metadata, size: u64) -> io::Result<Vec<u8>> {
    let mut header = Header::new_gnu();
    header.set_metadata_in_mode(metadata, HeaderMode::Complete);
    set_modified(&mut header, metadata.modified()?);
    header.set_size(size);
    let mut builder = tar::Builder::new(Vec::new());
    builder.append_data(&mut header, path, io::empty())?;

    Ok(mem::take(builder.get_mut()))
}

/// The tar crate cannot write a time before 1970. This is how GNU tar does it.
fn set_modified(header: &mut Header, modified: SystemTime) {
    let before_1970 = match modified.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after_1970) => return header.set_mtime(after_1970.as_secs()),
        Err(error) => error.duration(),
    };

    let seconds = -(before_1970.as_secs_f64().ceil() as i64);
    let field = &mut header.as_old_mut().mtime;
    let start = field.len() - size_of_val(&seconds);
    field.fill(0xFF);
    field[start..].copy_from_slice(&seconds.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};
    use std::path::Path;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;
    use crate::source::{collect_sources, total_size};
    use crate::streams::{DecoderSettings, decoder};
    use crate::tar_format::member::modified_time;

    const LARGE: usize = PIECE_SIZE as usize + 1000;

    fn walk(folder: &Path, progress: &Progress) -> Vec<SourceEntry> {
        let sources = collect_sources(&[folder.to_path_buf()], &[], progress).unwrap();
        progress.set_total(total_size(&sources));

        sources
    }

    /// Packs the sources, and returns the unpacked tar.
    fn make_tar(sources: &[SourceEntry], codec: Option<StreamCodec>, progress: &Progress) -> Vec<u8> {
        let settings = StreamSettings { level: 5, threads: 4, dictionary_size: None, progress };
        let mut output = Cursor::new(Vec::new());
        compress(sources, &mut output, codec, settings, progress).unwrap();
        let Some(codec) = codec else {
            return output.into_inner();
        };

        let mut tar = Vec::new();
        let packed = Cursor::new(output.into_inner());
        let settings = DecoderSettings { threads: 4, progress: &progress.unseen() };
        decoder(codec, packed, settings).unwrap().read_to_end(&mut tar).unwrap();

        tar
    }

    /// The names of the members, without the folder they are all in, and their data.
    fn members(tar: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut archive = tar::Archive::new(tar);
        let read = |entry: io::Result<tar::Entry<&[u8]>>| {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().file_name().unwrap().to_string_lossy().to_string();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();

            (name, data)
        };

        archive.entries().unwrap().map(read).skip(1).collect()
    }

    #[test]
    fn files_go_in_as_they_are_when_they_are_opened() {
        let codecs = [StreamCodec::Gzip, StreamCodec::Bzip2, StreamCodec::Xz, StreamCodec::Zstd];

        for (listed, found) in [(10, 700), (700, 10), (LARGE, 10), (LARGE, LARGE + 9), (10, LARGE)] {
            for codec in codecs.map(Some).into_iter().chain([None]) {
                let work = TempDir::new().unwrap();
                fs::write(work.path().join("a"), vec![1; listed]).unwrap();
                fs::write(work.path().join("b"), "after it").unwrap();
                let progress = Progress::default();
                let sources = walk(work.path(), &progress);
                fs::write(work.path().join("a"), vec![2; found]).unwrap();

                let members = members(&make_tar(&sources, codec, &progress));

                let expected = [("a".to_string(), vec![2; found]), ("b".to_string(), b"after it".to_vec())];
                assert!(members == expected, "{codec:?}: {listed} bytes that became {found}");
                assert_eq!(progress.total(), found as u64 + 8, "{codec:?}");
                assert_eq!(progress.done(), progress.total(), "{codec:?}");
            }
        }
    }

    #[test]
    fn what_is_gone_is_left_out_with_a_warning() {
        let work = TempDir::new().unwrap();
        fs::create_dir(work.path().join("folder")).unwrap();
        fs::write(work.path().join("kept"), "kept").unwrap();
        fs::write(work.path().join("large"), vec![1; LARGE]).unwrap();
        fs::write(work.path().join("small"), "small").unwrap();
        let progress = Progress::default();
        let sources = walk(work.path(), &progress);
        fs::remove_dir(work.path().join("folder")).unwrap();
        fs::remove_file(work.path().join("large")).unwrap();
        fs::remove_file(work.path().join("small")).unwrap();

        let members = members(&make_tar(&sources, None, &progress));

        assert_eq!(members, [("kept".to_string(), b"kept".to_vec())]);
        assert_eq!(progress.warnings().len(), 3, "{:?}", progress.warnings());
        assert_eq!((progress.done(), progress.total()), (4, 4));
    }

    #[test]
    fn the_size_of_a_tar_is_known_before() {
        let work = TempDir::new().unwrap();

        let lengths_around_the_limit = 80..=100;
        for length in lengths_around_the_limit {
            fs::write(work.path().join("n".repeat(length)), vec![1; 7 * length]).unwrap();
        }

        let progress = Progress::default();
        let sources = walk(work.path(), &progress);

        assert_eq!(make_tar(&sources, None, &progress).len() as u64, tar_size(&sources));
    }

    #[test]
    fn headers_hold_times_before_1970() {
        for seconds in [0, 1, 11_644_473_600] {
            let modified = SystemTime::UNIX_EPOCH - Duration::from_secs(seconds);
            let mut header = Header::new_gnu();
            set_modified(&mut header, modified);

            assert_eq!(modified_time(&header), Some(modified));
        }
    }

    #[test]
    fn headers_hold_sizes_above_8_gib_and_long_names() {
        const SIZE: u64 = 9 << 30;

        let name = "folder/".repeat(40) + "file";
        let metadata = fs::metadata(".").unwrap();
        let header = member_header(&name, &metadata, SIZE).unwrap();

        let mut archive = tar::Archive::new(&header[..]);
        let entry = archive.entries().unwrap().next().unwrap().unwrap();
        assert_eq!(entry.size(), SIZE);
        assert_eq!(entry.path().unwrap().to_string_lossy(), name);
        assert!(header.len().is_multiple_of(BLOCK_SIZE as usize));
    }
}
