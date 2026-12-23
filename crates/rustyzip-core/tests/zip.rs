//! Zip archives: every method, files of all sizes, damaged archives, and jobs that are cancelled.

mod common;

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use flate2::Compression;
use flate2::write::DeflateEncoder;
use lzma_rust2::{LzmaOptions, LzmaWriter};
use rustyzip_core::{
    ArchiveFormat, CompressOptions, EntryInfo, Error, ExtractOptions, LEVEL_FASTEST, LEVEL_NORMAL, LEVEL_STORE,
    LEVEL_ULTRA, Method, OverwriteMode, Progress, Result,
};
use tempfile::TempDir;
use zip::unstable::write::FileOptionsExt;
use zip::write::{FullFileOptions, SimpleFileOptions};
use zip::{AesMode, CompressionMethod, ZipArchive, ZipWriter};

use common::{PASSWORD, SAMPLE_TEXT, assert_same_tree, pseudo_random_bytes};

const MIB: usize = 1 << 20;
const THREADS: usize = 4;
/// Files above this size are packed as one stream by the methods that cannot join pieces.
const LARGEST_WHOLE_FILE: usize = 64 * MIB;
/// Generous, because a test may run in a slow build on a busy computer.
const A_MOMENT: Duration = Duration::from_secs(15);

fn zip_with(method: Method, level: u8) -> CompressOptions {
    CompressOptions { method: Some(method), level, ..CompressOptions::new(ArchiveFormat::Zip) }
}

/// Text, noise and numbers by turns.
fn mixed_data(size: usize) -> Vec<u8> {
    let noise = pseudo_random_bytes(150_000);
    let text = SAMPLE_TEXT.repeat(4_000);
    let mut data = Vec::with_capacity(size + noise.len() + text.len());
    let mut number = 0u32;

    while data.len() < size {
        data.extend_from_slice(&noise[number as usize..]);
        data.extend_from_slice(text.as_bytes());
        data.extend((0..60_000).flat_map(|step| (number + step * 3).to_le_bytes()));
        number += 1;
    }

    data.truncate(size);

    data
}

/// A folder with files, and the archive that a test makes from it.
struct Sample {
    work: TempDir,
}

impl Sample {
    fn new(files: &[(&str, &[u8])]) -> Self {
        let sample = Self { work: TempDir::new().unwrap() };
        fs::create_dir(sample.folder()).unwrap();

        for (name, data) in files {
            fs::write(sample.folder().join(name), data).unwrap();
        }

        sample
    }

    /// An archive by another program, with `packed` in an entry.
    fn with_entry(options: SimpleFileOptions, packed: &[u8]) -> Self {
        let sample = Self::new(&[]);
        let mut writer = ZipWriter::new(File::create(sample.archive()).unwrap());
        writer.start_file("file", options).unwrap();
        writer.write_all(packed).unwrap();
        writer.finish().unwrap();

        sample
    }

    /// Makes the directory say that the data of the only entry becomes `data` with this method.
    fn list_as(&self, method: u16, data: &[u8]) {
        const METHOD: usize = 10;
        const CHECKSUM: usize = 16;
        const SIZE: usize = 24;

        let archive = ZipArchive::new(File::open(self.archive()).unwrap()).unwrap();
        let header = archive.central_directory_start() as usize;
        self.damage(|archive| {
            archive[header + METHOD..][..2].copy_from_slice(&method.to_le_bytes());
            archive[header + CHECKSUM..][..4].copy_from_slice(&crc32fast::hash(data).to_le_bytes());
            archive[header + SIZE..][..4].copy_from_slice(&(data.len() as u32).to_le_bytes());
        });
    }

    /// Unpacks the entry of another program.
    fn unpacked(&self, password: Option<&str>) -> Vec<u8> {
        self.test(password).unwrap();
        self.extract(password).unwrap();

        fs::read(self.output().join("file")).unwrap()
    }

    fn folder(&self) -> PathBuf {
        self.work.path().join("files")
    }

    fn archive(&self) -> PathBuf {
        self.work.path().join("files.zip")
    }

    fn output(&self) -> PathBuf {
        self.work.path().join("output")
    }

    fn compress(&self, options: &CompressOptions) {
        rustyzip_core::compress(&[self.folder()], &self.archive(), options, &Progress::default()).unwrap();
    }

    fn list(&self) -> Vec<EntryInfo> {
        rustyzip_core::list(&self.archive(), None, &Progress::default()).unwrap()
    }

    fn test(&self, password: Option<&str>) -> Result<()> {
        rustyzip_core::test(&self.archive(), password, THREADS, &Progress::default())
    }

    fn extract(&self, password: Option<&str>) -> Result<()> {
        let options = ExtractOptions { password: password.map(str::to_string), ..ExtractOptions::new(self.output()) };

        rustyzip_core::extract(&self.archive(), &options, &Progress::default())
    }

    fn assert_survives(&self, options: &CompressOptions) {
        self.compress(options);
        self.test(options.password.as_deref()).unwrap();
        self.extract(options.password.as_deref()).unwrap();
        assert_same_tree(&self.folder(), &self.output().join("files"));

        fs::remove_dir_all(self.output()).unwrap();
        fs::remove_file(self.archive()).unwrap();
    }

    /// Changes the bytes of the finished archive.
    fn damage(&self, change: impl FnOnce(&mut Vec<u8>)) {
        let mut archive = fs::read(self.archive()).unwrap();
        change(&mut archive);
        fs::write(self.archive(), archive).unwrap();
    }

    /// Where the packed data of an entry starts.
    fn data_start(&self, name: &str) -> usize {
        let mut archive = ZipArchive::new(File::open(self.archive()).unwrap()).unwrap();
        let index = archive.index_for_name(&format!("files/{name}")).unwrap();

        archive.by_index_raw(index).unwrap().data_start().unwrap() as usize
    }

    fn entry(&self, name: &str) -> EntryInfo {
        let path = format!("files/{name}");

        self.list().into_iter().find(|entry| entry.path == path).unwrap()
    }

    fn method_of(&self, name: &str) -> String {
        self.entry(name).method.unwrap()
    }
}

#[test]
fn files_around_the_size_of_a_piece_survive() {
    let data = mixed_data(17 * MIB + 3);
    let sizes = [0, 1, 4 * MIB - 1, 4 * MIB, 4 * MIB + 1, 8 * MIB, 8 * MIB + 1, data.len()];
    let names = sizes.map(|size| format!("{size}.bin"));
    let files: Vec<(&str, &[u8])> = names.iter().zip(sizes).map(|(name, size)| (&name[..], &data[..size])).collect();
    let sample = Sample::new(&files);

    for level in [LEVEL_STORE, LEVEL_FASTEST, LEVEL_NORMAL, LEVEL_ULTRA] {
        sample.assert_survives(&zip_with(Method::Deflate, level));
    }
}

#[test]
fn large_files_survive_every_method() {
    // Mostly zeros, which every method packs fast.
    let mut data = vec![0; LARGEST_WHOLE_FILE + 3 * MIB + 7];
    let mixed = mixed_data(MIB);
    data.chunks_mut(20 * MIB).for_each(|part| part[..mixed.len()].copy_from_slice(&mixed));
    let sample = Sample::new(&[("large.bin", &data), ("small.txt", SAMPLE_TEXT.as_bytes())]);

    for method in ArchiveFormat::Zip.methods() {
        sample.assert_survives(&zip_with(*method, LEVEL_FASTEST));
    }
}

#[test]
fn encrypted_files_of_all_sizes_survive() {
    let data = mixed_data(9 * MIB + 5);
    let sample = Sample::new(&[("empty", b""), ("small", &data[..77]), ("middle", &data[..MIB]), ("large", &data)]);

    for method in [Method::Copy, Method::Deflate, Method::Zstd] {
        let options = CompressOptions { password: Some(PASSWORD.to_string()), ..zip_with(method, LEVEL_NORMAL) };

        sample.assert_survives(&options);
    }
}

#[test]
fn any_number_of_threads_works() {
    let data = mixed_data(6 * MIB);
    let sample = Sample::new(&[("large", &data), ("small", &data[..1000])]);

    for threads in [1, 2, 40] {
        sample.assert_survives(&CompressOptions { threads, ..zip_with(Method::Deflate, LEVEL_FASTEST) });
    }
}

#[test]
fn the_same_files_make_the_same_archive() {
    let data = mixed_data(9 * MIB);
    let sample = Sample::new(&[("large", &data), ("middle", &data[..MIB]), ("small", &data[..1000])]);
    let options = zip_with(Method::Deflate, LEVEL_NORMAL);
    sample.compress(&options);
    let first = fs::read(sample.archive()).unwrap();
    fs::remove_file(sample.archive()).unwrap();
    sample.compress(&options);

    assert!(first == fs::read(sample.archive()).unwrap());
}

#[test]
fn headers_may_cross_volumes() {
    let text = SAMPLE_TEXT.repeat(5 * MIB / SAMPLE_TEXT.len());
    let sample = Sample::new(&[("large.txt", text.as_bytes()), ("small.txt", SAMPLE_TEXT.as_bytes())]);

    for volume_size in 1000..1040 {
        let work = TempDir::new().unwrap();
        let archive = work.path().join("split.zip");
        let options = CompressOptions { volume_size: Some(volume_size), ..zip_with(Method::Deflate, LEVEL_FASTEST) };
        rustyzip_core::compress(&[sample.folder()], &archive, &options, &Progress::default()).unwrap();

        let first_volume = work.path().join("split.zip.001");
        rustyzip_core::test(&first_volume, None, THREADS, &Progress::default()).unwrap();
    }
}

#[test]
fn what_does_not_shrink_is_stored() {
    let noise = pseudo_random_bytes(2 * MIB);
    let sample = Sample::new(&[("large", &noise), ("small", &noise[..100]), ("text", &[b'a'; 100])]);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));

    assert_eq!(sample.method_of("large"), "Stored");
    assert_eq!(sample.method_of("small"), "Stored");
    assert_eq!(sample.method_of("text"), "Deflated");
}

#[test]
fn the_parts_of_a_file_that_shrink_are_packed() {
    let noise = pseudo_random_bytes(8 * MIB);
    let text = SAMPLE_TEXT.repeat(4 * MIB / SAMPLE_TEXT.len());
    let sample = Sample::new(&[("mostly noise", &[&noise, text.as_bytes()].concat())]);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));

    let packed_size = sample.entry("mostly noise").packed_size.unwrap() as usize;
    assert!(packed_size < noise.len() + noise.len() / 100, "{packed_size}");
}

#[test]
fn names_of_other_languages_survive() {
    let sample = Sample::new(&[("Übergröße 漢字 🙂.txt", b"text")]);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));

    assert!(sample.list().iter().any(|entry| entry.path == "files/Übergröße 漢字 🙂.txt"));
    sample.extract(None).unwrap();
    assert_same_tree(&sample.folder(), &sample.output().join("files"));
}

#[test]
fn two_files_with_the_same_name_are_refused() {
    let one = Sample::new(&[("notes.txt", b"one")]);
    let other = Sample::new(&[("notes.txt", b"other")]);
    let inputs = [one.folder().join("notes.txt"), other.folder().join("notes.txt")];
    let options = zip_with(Method::Deflate, LEVEL_NORMAL);
    let result = rustyzip_core::compress(&inputs, &one.archive(), &options, &Progress::default());

    assert!(matches!(&result, Err(Error::InvalidOption(text)) if text.contains("notes.txt")), "{result:?}");
    assert!(!one.archive().exists());
}

#[cfg(windows)]
#[test]
fn a_locked_file_is_left_out() {
    use std::os::windows::fs::OpenOptionsExt;

    let data = mixed_data(5 * MIB);
    let sample = Sample::new(&[("locked small", b"text"), ("locked large", &data), ("open", b"text")]);
    let lock = |name: &str| File::options().read(true).share_mode(0).open(sample.folder().join(name)).unwrap();
    let _locks = [lock("locked small"), lock("locked large")];
    let progress = Progress::default();
    let options = zip_with(Method::Deflate, LEVEL_NORMAL);
    rustyzip_core::compress(&[sample.folder()], &sample.archive(), &options, &progress).unwrap();

    let names: Vec<String> = sample.list().into_iter().map(|entry| entry.path).collect();
    assert_eq!(names.iter().filter(|name| name.contains("locked")).count(), 0, "{names:?}");
    assert!(names.iter().any(|name| name == "files/open"));
    assert_eq!(progress.warnings().iter().filter(|warning| warning.contains("locked")).count(), 2);
    assert_eq!(progress.done(), progress.total());
}

#[cfg(windows)]
#[test]
fn windows_attributes_are_kept() {
    use std::path::Path;
    use std::process::Command;

    const READ_ONLY: u32 = 1;
    const HIDDEN: u32 = 2;
    const FOLDER: u32 = 16;

    let sample = Sample::new(&[("secret", b"text")]);
    let hidden_folder = sample.folder().join("hidden folder");
    fs::create_dir(&hidden_folder).unwrap();
    let set_attributes = |path: &Path| {
        let status = Command::new("attrib").args(["-a", "+h", "+r"]).arg(path).status().unwrap();
        assert!(status.success());
    };
    set_attributes(&sample.folder().join("secret"));
    set_attributes(&hidden_folder);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));

    let archive = ZipArchive::new(File::open(sample.archive()).unwrap()).unwrap();
    let attributes =
        |name: &str| archive.by_index_data(archive.index_for_name(name).unwrap()).unwrap().external_attributes();
    assert_eq!(attributes("files/secret"), READ_ONLY | HIDDEN);
    assert_eq!(attributes("files/hidden folder/"), READ_ONLY | HIDDEN | FOLDER);

    Command::new("attrib").args(["-h", "-r"]).arg(sample.folder().join("secret")).status().unwrap();
}

#[test]
fn listing_does_not_need_the_entries() {
    let sample = Sample::new(&[("one", &[b'a'; 1000]), ("two", b"b")]);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));
    let directory = ZipArchive::new(File::open(sample.archive()).unwrap()).unwrap().central_directory_start();
    sample.damage(|archive| archive[..directory as usize].fill(0));
    // Without this mark the file would not be known as a zip archive.
    sample.damage(|archive| archive[..4].copy_from_slice(b"PK\x03\x04"));

    let entries = sample.list();
    let one = entries.iter().find(|entry| entry.path == "files/one").unwrap();
    assert_eq!((entries.len(), one.size), (3, Some(1000)));
}

#[test]
fn a_damaged_entry_does_not_cost_the_others() {
    let data = mixed_data(MIB);
    let sample = Sample::new(&[("one", &data), ("two", &data), ("three", SAMPLE_TEXT.as_bytes())]);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));
    let start = sample.data_start("two");
    sample.damage(|archive| archive[start + 1000] ^= 0x55);

    assert!(matches!(sample.test(None), Err(Error::Incomplete(1))));
    assert!(matches!(sample.extract(None), Err(Error::Incomplete(1))));

    for name in ["one", "three"] {
        let unpacked = fs::read(sample.output().join("files").join(name)).unwrap();
        assert!(unpacked == fs::read(sample.folder().join(name)).unwrap(), "{name}");
    }
}

#[test]
fn damage_is_told_in_plain_words() {
    let text = SAMPLE_TEXT.repeat(100);
    let sample = Sample::new(&[("one", text.as_bytes())]);

    for method in ArchiveFormat::Zip.methods() {
        for password in [None, Some(PASSWORD.to_string())] {
            sample.compress(&CompressOptions { password: password.clone(), ..zip_with(*method, LEVEL_NORMAL) });
            let start = sample.data_start("one");
            let middle_of_data = start + sample.entry("one").packed_size.unwrap() as usize / 2;
            let local_header = start - 40;

            for place in [middle_of_data, local_header] {
                sample.damage(|archive| archive[place..][..8].copy_from_slice(b"\xFF\0damage"));
                let progress = Progress::default();
                rustyzip_core::test(&sample.archive(), password.as_deref(), THREADS, &progress).unwrap_err();

                assert_eq!(progress.warnings(), ["files/one: its data in the archive is damaged"], "{method}");
            }

            fs::remove_file(sample.archive()).unwrap();
        }
    }
}

#[test]
fn a_cut_archive_says_that_its_end_is_missing() {
    let sample = Sample::new(&[("one", &mixed_data(MIB))]);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));
    sample.damage(|archive| archive.truncate(archive.len() / 2));

    let error = sample.test(None).unwrap_err();
    assert_eq!(error.to_string(), "the end of the archive is missing or damaged");
}

#[test]
fn an_unknown_method_does_not_cost_the_other_entries() {
    let sample = Sample::new(&[("one", &[b'a'; 1000]), ("two", &[b'b'; 1000])]);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));
    let archive = ZipArchive::new(File::open(sample.archive()).unwrap()).unwrap();
    let entry = archive.by_index_data(archive.index_for_name("files/two").unwrap()).unwrap();
    let method_in_directory = entry.central_header_start() as usize + 10;
    let unused_method = 200;
    sample.damage(|archive| archive[method_in_directory] = unused_method);

    let progress = Progress::default();
    let result = rustyzip_core::test(&sample.archive(), None, THREADS, &progress);
    assert!(matches!(result, Err(Error::Incomplete(1))), "{result:?}");
    assert_eq!(progress.warnings(), ["files/two: the way it is packed is not supported: method 200"]);
}

#[test]
fn a_password_that_is_wrong_or_missing_ends_the_job() {
    let sample = Sample::new(&[("one", &[b'a'; 1000]), ("two", &[b'b'; 1000]), ("three", &[b'c'; 1000])]);
    sample
        .compress(&CompressOptions { password: Some(PASSWORD.to_string()), ..zip_with(Method::Deflate, LEVEL_NORMAL) });

    assert!(matches!(sample.test(None), Err(Error::PasswordRequired)));
    assert!(matches!(sample.extract(None), Err(Error::PasswordRequired)));
    assert!(matches!(sample.test(Some("wrong")), Err(Error::WrongPassword)));
    assert!(matches!(sample.extract(Some("wrong")), Err(Error::WrongPassword)));
}

fn stored() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
}

#[test]
fn every_method_of_other_programs_unpacks() {
    use CompressionMethod::*;

    let data = mixed_data(MIB);

    for method in [Stored, Deflated, Bzip2, Zstd, Xz, Ppmd] {
        let sample = Sample::with_entry(SimpleFileOptions::default().compression_method(method), &data);

        assert!(sample.unpacked(None) == data, "{method}");
    }
}

#[test]
fn lzma_unpacks_with_and_without_an_end_marker() {
    const LZMA: u16 = 14;
    const VERSION_AND_HEADER_SIZE: [u8; 4] = [24, 9, 5, 0];

    let data = mixed_data(MIB);
    let options = LzmaOptions::with_preset(1);

    for has_end_marker in [false, true] {
        let mut writer = LzmaWriter::new_no_header(Vec::new(), &options, has_end_marker).unwrap();
        writer.write_all(&data).unwrap();
        let header = [&VERSION_AND_HEADER_SIZE[..], &[options.get_props()], &options.dict_size.to_le_bytes()].concat();
        let sample = Sample::with_entry(stored(), &[header, writer.finish().unwrap()].concat());
        sample.list_as(LZMA, &data);

        assert!(sample.unpacked(None) == data, "end marker: {has_end_marker}");
    }
}

#[test]
fn deflate64_unpacks() {
    const DEFLATE64: u16 = 9;
    const LAST_BLOCK_STORED: u8 = 1;

    let data = SAMPLE_TEXT.as_bytes();
    let size = data.len() as u16;
    let packed = [&[LAST_BLOCK_STORED][..], &size.to_le_bytes(), &(!size).to_le_bytes(), data].concat();
    let sample = Sample::with_entry(stored(), &packed);
    sample.list_as(DEFLATE64, data);

    assert_eq!(sample.unpacked(None), data);
}

#[test]
fn every_encryption_of_other_programs_unpacks() {
    let data = mixed_data(300_000);

    for method in [CompressionMethod::Stored, CompressionMethod::Deflated] {
        let options = SimpleFileOptions::default().compression_method(method);
        let old = options.with_deprecated_encryption(PASSWORD.as_bytes()).unwrap();

        let aes = [AesMode::Aes128, AesMode::Aes192, AesMode::Aes256];
        for locked in aes.map(|mode| options.with_aes_encryption(mode, PASSWORD)).into_iter().chain([old]) {
            let sample = Sample::with_entry(locked, &data);

            assert!(sample.unpacked(Some(PASSWORD)) == data, "{locked:?}");
            assert!(matches!(sample.test(None), Err(Error::PasswordRequired)), "{locked:?}");
            assert!(matches!(sample.test(Some("wrong")), Err(Error::WrongPassword)), "{locked:?}");
        }
    }
}

/// The number of the extra field about the encryption, and its size.
const AES_FIELD: [u8; 4] = [0x01, 0x99, 7, 0];
const METHOD_IN_AES_FIELD: usize = 9;
const STORED: u8 = 0;
const DEFLATE: u8 = 8;

/// Whoever changes encrypted data could else make its first part unpack to something new.
#[test]
fn encrypted_data_is_checked_behind_the_end_of_what_is_packed() {
    const AES: u16 = 99;

    let data = SAMPLE_TEXT.repeat(10);
    let mut packer = DeflateEncoder::new(Vec::new(), Compression::default());
    packer.write_all(data.as_bytes()).unwrap();
    let packed = [packer.finish().unwrap(), pseudo_random_bytes(100_000)].concat();
    let sample = Sample::with_entry(stored().with_aes_encryption(AesMode::Aes256, PASSWORD), &packed);
    sample.list_as(AES, data.as_bytes());
    sample.damage(|archive| {
        let field = archive.windows(AES_FIELD.len()).rposition(|bytes| bytes == AES_FIELD).unwrap();
        archive[field + METHOD_IN_AES_FIELD] = DEFLATE;
    });
    assert_eq!(sample.unpacked(Some(PASSWORD)), data.as_bytes());

    sample.damage(|archive| archive[90_000] ^= 1);
    assert!(matches!(sample.test(Some(PASSWORD)), Err(Error::Incomplete(1))));
}

/// There is no checksum of encrypted data, and the directory is not encrypted.
#[test]
fn a_wrong_size_or_method_of_encrypted_data_is_noticed() {
    const AES: u16 = 99;

    let data = mixed_data(100_000);

    for method in [CompressionMethod::Stored, CompressionMethod::Deflated, CompressionMethod::Ppmd] {
        let options = SimpleFileOptions::default().compression_method(method);
        let sample = Sample::with_entry(options.with_aes_encryption(AesMode::Aes256, PASSWORD), &data);
        sample.test(Some(PASSWORD)).unwrap();

        for size in [data.len() - 1, data.len() + 1] {
            sample.list_as(AES, &vec![0; size]);
            assert!(matches!(sample.test(Some(PASSWORD)), Err(Error::Incomplete(1))), "{method} of {size} bytes");
        }

        sample.list_as(AES, &data);
        sample.damage(|archive| {
            let field = archive.windows(AES_FIELD.len()).rposition(|bytes| bytes == AES_FIELD).unwrap();
            archive[field + METHOD_IN_AES_FIELD] = if method == CompressionMethod::Stored { DEFLATE } else { STORED };
        });
        assert!(matches!(sample.test(Some(PASSWORD)), Err(Error::Incomplete(1))), "not {method}");
    }
}

#[test]
fn a_missing_password_shows_before_anything_is_written() {
    let sample = Sample::with_entry(stored(), b"open to all");
    let archive = File::options().read(true).write(true).open(sample.archive()).unwrap();
    let mut writer = ZipWriter::new_append(archive).unwrap();
    writer.start_file("secret", stored().with_aes_encryption(AesMode::Aes256, PASSWORD)).unwrap();
    writer.write_all(b"not for all").unwrap();
    writer.finish().unwrap();

    assert!(matches!(sample.extract(None), Err(Error::PasswordRequired)));
    assert!(!sample.output().exists());

    let options = ExtractOptions { selection: vec!["file".to_string()], ..ExtractOptions::new(sample.output()) };
    rustyzip_core::extract(&sample.archive(), &options, &Progress::default()).unwrap();
    assert!(sample.output().join("file").exists());
}

#[test]
fn a_password_does_not_harm_entries_without_one() {
    let sample = Sample::new(&[("one", &[b'a'; 1000])]);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));

    sample.test(Some(PASSWORD)).unwrap();
}

#[test]
fn symbolic_links_are_left_out_with_a_warning() {
    let sample = Sample::new(&[]);
    let mut writer = ZipWriter::new(File::create(sample.archive()).unwrap());
    writer.start_file("target", SimpleFileOptions::default()).unwrap();
    writer.add_symlink("link", "target", SimpleFileOptions::default()).unwrap();
    writer.finish().unwrap();

    let progress = Progress::default();
    rustyzip_core::extract(&sample.archive(), &ExtractOptions::new(sample.output()), &progress).unwrap();
    assert!(sample.output().join("target").exists());
    assert!(!sample.output().join("link").exists());
    assert_eq!(progress.warnings(), ["skipped link: it is a symbolic link"]);
}

#[test]
fn files_and_folders_get_their_exact_times() {
    const SECONDS: u32 = 1_689_338_097;
    const WINDOWS_TIME: u64 = (SECONDS as u64 + 11_644_473_600) * 10_000_000 + 1_234_567;
    let to_the_second = SystemTime::UNIX_EPOCH + Duration::from_secs(SECONDS.into());
    let to_the_tick = to_the_second + Duration::from_nanos(123_456_700);

    let sample = Sample::new(&[]);
    let mut writer = ZipWriter::new(File::create(sample.archive()).unwrap());
    let by_windows = FullFileOptions::default().with_ntfs_times(WINDOWS_TIME, 0, 0).unwrap();
    let by_unix = FullFileOptions::default().with_extended_timestamp(Some(SECONDS), None, None).unwrap();
    writer.add_directory("windows", by_windows.clone()).unwrap();
    writer.start_file("windows/file", by_windows).unwrap();
    writer.add_directory("unix", by_unix.clone()).unwrap();
    writer.start_file("unix/file", by_unix).unwrap();
    writer.finish().unwrap();
    sample.extract(None).unwrap();

    let expected = [("windows/", to_the_tick), ("windows/file", to_the_tick), ("unix/", to_the_second)];
    for (path, time) in expected.into_iter().chain([("unix/file", to_the_second)]) {
        let listed = sample.list().into_iter().find(|entry| entry.path == path).unwrap();
        assert_eq!(listed.modified, Some(time), "{path} in the list");
        assert_eq!(fs::metadata(sample.output().join(path)).unwrap().modified().unwrap(), time, "{path} on the disk");
    }
}

#[test]
fn progress_counts_the_unpacked_bytes_of_the_wanted_files() {
    let sample = Sample::new(&[("text", &[b'a'; 3 * MIB]), ("other", &[b'b'; MIB])]);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));

    let testing = Progress::default();
    rustyzip_core::test(&sample.archive(), None, THREADS, &testing).unwrap();
    assert_eq!((testing.done(), testing.total()), (4 << 20, 4 << 20));

    let extracting = Progress::default();
    let selection = vec!["files/other".to_string()];
    let options = ExtractOptions { selection, ..ExtractOptions::new(sample.output()) };
    rustyzip_core::extract(&sample.archive(), &options, &extracting).unwrap();
    assert_eq!((extracting.done(), extracting.total()), (1 << 20, 1 << 20));
}

#[test]
fn files_that_are_left_alone_or_fail_count_as_well() {
    let data = mixed_data(MIB);
    let sample = Sample::new(&[("damaged", &data), ("there", &data), ("in the way", &data), ("new", &data)]);
    sample.compress(&zip_with(Method::Deflate, LEVEL_NORMAL));
    let start = sample.data_start("damaged");
    sample.damage(|archive| archive[start + 1000] ^= 0x55);

    for overwrite in [OverwriteMode::Skip, OverwriteMode::Overwrite] {
        let output = sample.output().join("files");
        fs::create_dir_all(output.join("in the way")).unwrap();
        fs::write(output.join("there"), b"").unwrap();
        let progress = Progress::default();
        let options = ExtractOptions { overwrite, ..ExtractOptions::new(sample.output()) };
        let result = rustyzip_core::extract(&sample.archive(), &options, &progress);

        assert!(matches!(result, Err(Error::Incomplete(2))), "{overwrite:?}: {result:?}");
        assert_eq!((progress.done(), progress.total()), (4 << 20, 4 << 20), "{overwrite:?}");
        fs::remove_dir_all(sample.output()).unwrap();
    }
}

/// Cancels a job once it is under way, and checks that it ends soon.
fn assert_cancels(label: &str, job: impl FnOnce(&Progress) -> Result<()> + Send) {
    let progress = Progress::default();
    thread::scope(|scope| {
        let running = scope.spawn(|| job(&progress));
        while progress.done() == 0 && !running.is_finished() {
            thread::sleep(Duration::from_millis(1));
        }

        progress.cancel();
        let cancelled = Instant::now();
        let result = running.join().unwrap();

        assert!(matches!(result, Err(Error::Cancelled)), "{label}: {result:?}");
        assert!(cancelled.elapsed() < A_MOMENT, "{label} took {:?}", cancelled.elapsed());
    });
}

/// Many small files, or one large file.
fn samples_to_cancel() -> [(&'static str, Sample); 2] {
    let data = mixed_data(LARGEST_WHOLE_FILE + MIB);
    let names: Vec<String> = (0..2000).map(|number| format!("{number}.bin")).collect();
    let small_files: Vec<(&str, &[u8])> =
        names.iter().enumerate().map(|(number, name)| (&name[..], &data[number * 1000..][..30_000])).collect();

    [("small files", Sample::new(&small_files)), ("large file", Sample::new(&[("large", &data)]))]
}

#[test]
fn compressing_can_be_cancelled() {
    for (size, sample) in samples_to_cancel() {
        for method in [Method::Deflate, Method::Bzip2, Method::Zstd, Method::Xz] {
            // With more threads the last pieces of the large file would end with the first.
            let options = CompressOptions { threads: 2, ..zip_with(method, LEVEL_ULTRA) };
            assert_cancels(&format!("{method} of {size}"), |progress| {
                rustyzip_core::compress(&[sample.folder()], &sample.archive(), &options, progress)
            });
            assert_eq!(fs::read_dir(sample.work.path()).unwrap().count(), 1, "nothing is left of the archive");
        }
    }
}

#[test]
fn testing_and_extracting_can_be_cancelled() {
    for (size, sample) in samples_to_cancel() {
        sample.compress(&zip_with(Method::Deflate, LEVEL_FASTEST));
        assert_cancels(&format!("test of {size}"), |progress| {
            rustyzip_core::test(&sample.archive(), None, THREADS, progress)
        });
        assert_cancels(&format!("extraction of {size}"), |progress| {
            rustyzip_core::extract(&sample.archive(), &ExtractOptions::new(sample.output()), progress)
        });
    }
}
