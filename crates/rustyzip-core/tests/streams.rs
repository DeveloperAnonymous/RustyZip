//! Files in a single compressed stream, and how jobs on streams are cancelled.

mod common;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use rustyzip_core::{ArchiveFormat, CompressOptions, Error, ExtractOptions, Progress, Result};
use tempfile::TempDir;

use common::*;

const STREAM_FORMATS: [ArchiveFormat; 4] =
    [ArchiveFormat::Gzip, ArchiveFormat::Bzip2, ArchiveFormat::Xz, ArchiveFormat::Zstd];
const MIB: usize = 1 << 20;

fn options(format: ArchiveFormat, level: u8) -> CompressOptions {
    let mut options = CompressOptions::new(format);
    options.level = level;

    options
}

/// Packs `data` with RustyZip.
fn pack(data: &[u8], options: &CompressOptions) -> Vec<u8> {
    let work = TempDir::new().unwrap();
    let input = work.path().join("data.bin");
    let archive = work.path().join("packed");
    fs::write(&input, data).unwrap();
    let progress = Progress::default();
    rustyzip_core::compress(&[input], &archive, options, &progress).unwrap();
    assert_eq!((progress.done(), progress.total()), (data.len() as u64, data.len() as u64), "{}", options.format);

    fs::read(&archive).unwrap()
}

/// Unpacks a file with RustyZip, which also has to find it intact.
fn unpack(packed: &[u8], format: ArchiveFormat) -> Result<Vec<u8>> {
    let work = TempDir::new().unwrap();
    let archive = work.path().join(format!("data.bin.{}", format.extension()));
    fs::write(&archive, packed).unwrap();
    rustyzip_core::test(&archive, None, 4, &Progress::default())?;

    let output = work.path().join("out");
    let progress = Progress::default();
    rustyzip_core::extract(&archive, &ExtractOptions::new(&output), &progress)?;
    assert_eq!(progress.done(), progress.total(), "{format}");

    Ok(fs::read(output.join("data.bin")).unwrap())
}

/// Unpacks a file the way other programs do.
fn unpack_elsewhere(packed: &[u8], format: ArchiveFormat) -> Vec<u8> {
    let mut data = Vec::new();
    let read = match format {
        ArchiveFormat::Gzip => flate2::read::MultiGzDecoder::new(packed).read_to_end(&mut data),
        ArchiveFormat::Bzip2 => bzip2::read::MultiBzDecoder::new(packed).read_to_end(&mut data),
        ArchiveFormat::Xz => liblzma::read::XzDecoder::new_multi_decoder(packed).read_to_end(&mut data),
        ArchiveFormat::Zstd => zstd::stream::read::Decoder::new(packed).unwrap().read_to_end(&mut data),
        other => panic!("{other} is not a stream"),
    };
    read.unwrap();

    data
}

/// Letters that pack to half their size, and at the end some noise.
fn mixed_data(size: usize) -> Vec<u8> {
    let mut data = pseudo_random_bytes(size);
    for byte in &mut data[..size * 3 / 4] {
        *byte = b'a' + (*byte & 15);
    }

    data
}

#[test]
fn data_of_every_size_comes_back() {
    for format in STREAM_FORMATS {
        for (level, size) in [(5, 0), (5, 1), (0, 300_000), (1, 9 * MIB), (5, 9 * MIB + 1), (9, MIB)] {
            let data = mixed_data(size);
            let packed = pack(&data, &options(format, level));

            assert!(unpack(&packed, format).unwrap() == data, "{format}: {size} bytes at level {level}");
            assert!(unpack_elsewhere(&packed, format) == data, "{format}: {size} bytes at level {level}, elsewhere");
        }
    }
}

/// Many programs stop after the first member of a gzip file without a word about the others.
#[test]
fn gzip_files_have_a_single_member() {
    for (level, size) in [(5, 0), (1, 9 * MIB), (9, 17 * MIB)] {
        let data = mixed_data(size);
        let mut unpacked = Vec::new();
        let packed = pack(&data, &options(ArchiveFormat::Gzip, level));
        flate2::read::GzDecoder::new(&packed[..]).read_to_end(&mut unpacked).unwrap();

        assert!(unpacked == data, "{size} bytes at level {level}");
    }
}

#[test]
fn files_of_other_programs_are_read() {
    use flate2::GzBuilder;
    use liblzma::write::XzEncoder;

    let data = mixed_data(2 * MIB);
    let gzip = |data: &[u8]| {
        let mut encoder =
            GzBuilder::new().filename("a name").comment("a text").write(Vec::new(), flate2::Compression::fast());
        encoder.write_all(data).unwrap();

        encoder.finish().unwrap()
    };
    let bzip2 = |data: &[u8]| {
        let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::new(1));
        encoder.write_all(data).unwrap();

        encoder.finish().unwrap()
    };
    let xz = |data: &[u8]| {
        let mut encoder = XzEncoder::new(Vec::new(), 1);
        encoder.write_all(data).unwrap();

        encoder.finish().unwrap()
    };
    let zstd = |data: &[u8]| zstd::encode_all(data, 1).unwrap();

    let (first, second) = data.split_at(300_000);

    let packed = [
        (ArchiveFormat::Gzip, [gzip(first), gzip(second)]),
        (ArchiveFormat::Bzip2, [bzip2(first), bzip2(second)]),
        (ArchiveFormat::Xz, [xz(first), xz(second)]),
        (ArchiveFormat::Zstd, [zstd(first), zstd(second)]),
    ];
    for (format, parts) in packed {
        assert!(unpack(&parts[0], format).unwrap() == first, "{format}: one stream");
        assert!(unpack(&parts.concat(), format).unwrap() == data, "{format}: two streams");

        let ours = pack(first, &options(format, 5));
        assert!(unpack(&[&ours, &parts[1][..]].concat(), format).unwrap() == data, "{format}: ours, then another");
        let ours = pack(second, &options(format, 5));
        assert!(unpack(&[&parts[0][..], &ours].concat(), format).unwrap() == data, "{format}: another, then ours");
    }
}

#[test]
fn xz_streams_may_have_zeros_between_them() {
    let first = pack(b"first ", &options(ArchiveFormat::Xz, 5));
    let second = pack(b"second", &options(ArchiveFormat::Xz, 5));
    let with_zeros = |count: usize| [&first[..], &vec![0; count], &second, &[0; 4]].concat();

    assert_eq!(unpack(&with_zeros(8), ArchiveFormat::Xz).unwrap(), b"first second");
    assert_eq!(unpack(&with_zeros(2 * MIB), ArchiveFormat::Xz).unwrap(), b"first second");
    assert!(unpack(&with_zeros(7), ArchiveFormat::Xz).is_err());
}

/// The program zstd only makes such files when it is told to look far back.
#[test]
fn zstd_files_may_have_a_large_window() {
    let mut packer = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
    packer.window_log(28).unwrap();
    packer.write_all(SAMPLE_TEXT.as_bytes()).unwrap();

    let packed = packer.finish().unwrap();

    assert_eq!(unpack(&packed, ArchiveFormat::Zstd).unwrap(), SAMPLE_TEXT.as_bytes());
}

#[test]
fn damage_is_noticed_wherever_it_is() {
    let data = mixed_data(200_000);

    for format in STREAM_FORMATS {
        let packed = pack(&data, &options(format, 5));
        for place in (0..packed.len()).step_by(packed.len() / 40) {
            let mut damaged = packed.clone();
            damaged[place] ^= 0x10;
            let unpacked = unpack(&damaged, format);

            let is_noticed = unpacked.is_err();
            let is_harmless = unpacked.is_ok_and(|unpacked| unpacked == data);
            assert!(is_noticed || is_harmless, "{format}: byte {place} of {}", packed.len());
        }

        assert!(unpack(&packed[..packed.len() - 1], format).is_err(), "{format}: the last byte is gone");
    }
}

#[test]
fn what_is_wrong_is_said_in_plain_words() {
    const HEADER_OF_XZ: usize = 12;

    let message = |packed: &[u8], format| unpack(packed, format).unwrap_err().to_string();

    for format in STREAM_FORMATS {
        let packed = pack(&mixed_data(200_000), &options(format, 5));
        for size in [0, 1, HEADER_OF_XZ - 1, HEADER_OF_XZ, packed.len() / 2, packed.len() - 1] {
            assert_eq!(message(&packed[..size], format), "the archive ends too early", "{format}: {size} bytes");
        }
    }

    for (format, distance_from_end) in [(ArchiveFormat::Gzip, 5), (ArchiveFormat::Bzip2, 3), (ArchiveFormat::Xz, 1)] {
        let mut packed = pack(SAMPLE_TEXT.as_bytes(), &options(format, 5));
        let place = packed.len() - distance_from_end;
        packed[place] ^= 0x10;

        assert_eq!(message(&packed, format), "the archive is damaged", "{format}");
    }
}

#[test]
fn gzip_does_not_blow_up_noise() {
    let data = pseudo_random_bytes(5 * MIB);

    for level in [0, 1, 5, 9] {
        let packed = pack(&data, &options(ArchiveFormat::Gzip, level));

        assert!(packed.len() < data.len() + data.len() / 1000, "level {level}: {} bytes", packed.len());
    }
}

#[cfg(windows)]
#[test]
fn a_locked_file_is_an_error() {
    use std::os::windows::fs::OpenOptionsExt;

    for format in STREAM_FORMATS {
        let work = TempDir::new().unwrap();
        let input = work.path().join("locked.bin");
        fs::write(&input, SAMPLE_TEXT).unwrap();
        let _lock = File::options().read(true).share_mode(0).open(&input).unwrap();
        let archive = work.path().join("packed");

        let result = rustyzip_core::compress(&[input], &archive, &options(format, 5), &Progress::default());

        assert!(matches!(&result, Err(Error::File { path, .. }) if path.ends_with("locked.bin")), "{result:?}");
        assert!(!archive.exists());
    }
}

/// Long enough for a busy computer, and less than the jobs take.
const MOMENT: Duration = Duration::from_secs(5);

/// Runs `job`, and cancels it as soon as it gets anywhere.
fn assert_cancels<T: std::fmt::Debug>(label: &str, job: impl FnOnce(&Progress) -> Result<T>) {
    const LONGEST_START: Duration = Duration::from_secs(60);

    let progress = Progress::default();
    let (result, delay) = thread::scope(|scope| {
        let canceller = scope.spawn(|| {
            let started = Instant::now();
            while progress.done() == 0 && started.elapsed() < LONGEST_START {
                thread::yield_now();
            }

            progress.cancel();

            Instant::now()
        });
        let result = job(&progress);
        let ended = Instant::now();

        (result, ended.duration_since(canceller.join().unwrap()))
    });

    assert!(matches!(result, Err(Error::Cancelled)), "{label}: {result:?}");
    assert!(delay < MOMENT, "{label} went on for {delay:?}");
}

const PACKED_TAR_FORMATS: [(ArchiveFormat, ArchiveFormat); 4] = [
    (ArchiveFormat::TarGzip, ArchiveFormat::Gzip),
    (ArchiveFormat::TarBzip2, ArchiveFormat::Bzip2),
    (ArchiveFormat::TarXz, ArchiveFormat::Xz),
    (ArchiveFormat::TarZstd, ArchiveFormat::Zstd),
];

#[test]
fn packing_can_be_cancelled() {
    let work = TempDir::new().unwrap();
    let input = work.path().join("data.bin");
    fs::write(&input, mixed_data(48 * MIB)).unwrap();
    let archive = work.path().join("packed");

    for format in PACKED_TAR_FORMATS.into_iter().flat_map(|(tar, stream)| [tar, stream]) {
        let mut options = options(format, 7);
        options.threads = 2;
        assert_cancels(&format!("packing {format}"), |progress| {
            rustyzip_core::compress(std::slice::from_ref(&input), &archive, &options, progress)
        });

        assert_eq!(fs::read_dir(work.path()).unwrap().count(), 1, "{format} left something behind");
    }
}

/// Keeps a job on a plain tar busy until it is cancelled.
const PLAIN_SIZE: u64 = 4 << 30;

#[test]
fn packing_a_plain_tar_can_be_cancelled() {
    let work = TempDir::new().unwrap();
    let input = work.path().join("data.bin");
    File::create(&input).unwrap().set_len(PLAIN_SIZE).unwrap();

    assert_cancels("packing tar", |progress| {
        rustyzip_core::compress(&[input], &work.path().join("a.tar"), &options(ArchiveFormat::Tar, 5), progress)
    });
}

const ZEROS_PER_STREAM: usize = 64 * MIB;
const STREAMS: usize = 200;

fn header_of_zeros(size: u64) -> Vec<u8> {
    let mut header = tar::Header::new_gnu();
    header.set_path("zeros.bin").unwrap();
    header.set_size(size);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();

    header.as_bytes().to_vec()
}

/// A small file that takes long to unpack.
fn write_endless(folder: &Path, format: ArchiveFormat, start: &[u8]) -> PathBuf {
    let stream_format = PACKED_TAR_FORMATS.iter().find(|(tar, _)| *tar == format).map_or(format, |(_, stream)| *stream);
    let zeros = pack(&vec![0; ZEROS_PER_STREAM], &options(stream_format, 1));
    let archive = folder.join(format!("zeros.bin.{}", format.extension()));
    let mut file = File::create(&archive).unwrap();
    file.write_all(start).unwrap();

    for _ in 0..STREAMS {
        file.write_all(&zeros).unwrap();
    }

    archive
}

fn assert_unpacking_cancels(archive: &Path) {
    let name = archive.file_name().unwrap().to_string_lossy();
    assert_cancels(&format!("testing {name}"), |progress| rustyzip_core::test(archive, None, 4, progress));

    let output = archive.with_extension("out");
    assert_cancels(&format!("extracting {name}"), |progress| {
        rustyzip_core::extract(archive, &ExtractOptions::new(&output), progress)
    });
}

#[test]
fn unpacking_a_stream_can_be_cancelled() {
    for format in STREAM_FORMATS {
        let work = TempDir::new().unwrap();

        assert_unpacking_cancels(&write_endless(work.path(), format, &[]));
    }
}

#[test]
fn unpacking_a_packed_tar_can_be_cancelled() {
    for (format, stream_format) in PACKED_TAR_FORMATS {
        let work = TempDir::new().unwrap();
        let size = ZEROS_PER_STREAM * STREAMS;
        let header = pack(&header_of_zeros(size as u64), &options(stream_format, 1));
        let archive = write_endless(work.path(), format, &header);

        assert_unpacking_cancels(&archive);
        assert_cancels(&format!("listing {format}"), |progress| rustyzip_core::list(&archive, None, progress));
    }
}

#[test]
fn unpacking_a_plain_tar_can_be_cancelled() {
    let work = TempDir::new().unwrap();
    let archive = work.path().join("zeros.tar");
    let mut file = File::create(&archive).unwrap();
    file.write_all(&header_of_zeros(PLAIN_SIZE)).unwrap();
    file.set_len(PLAIN_SIZE).unwrap();

    assert_unpacking_cancels(&archive);

    let progress = Progress::default();
    progress.cancel();
    assert!(matches!(rustyzip_core::list(&archive, None, &progress), Err(Error::Cancelled)));
}

#[test]
fn a_file_that_cannot_be_written_is_named() {
    let work = TempDir::new().unwrap();
    let archive = work.path().join("notes.txt.gz");
    fs::write(&archive, pack(b"some notes", &options(ArchiveFormat::Gzip, 5))).unwrap();
    let output = work.path().join("output");
    fs::write(&output, "a file where the folder should be").unwrap();
    let failure = rustyzip_core::extract(&archive, &ExtractOptions::new(&output), &Progress::default()).unwrap_err();

    assert!(failure.to_string().starts_with("notes.txt: "), "{failure}");
}
