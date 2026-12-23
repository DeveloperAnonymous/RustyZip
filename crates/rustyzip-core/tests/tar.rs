//! Tar files, plain and packed.

mod common;

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use rustyzip_core::{ArchiveFormat, CompressOptions, Error, ExtractOptions, OverwriteMode, Progress, Result};
use tar::{Builder, EntryType, Header};
use tempfile::TempDir;

use common::*;

const TAR_FORMATS: [ArchiveFormat; 5] =
    [ArchiveFormat::Tar, ArchiveFormat::TarGzip, ArchiveFormat::TarBzip2, ArchiveFormat::TarXz, ArchiveFormat::TarZstd];
const BLOCK_SIZE: usize = 512;

fn pack(input: &Path, archive: &Path, options: &CompressOptions) -> Progress {
    let progress = Progress::default();
    rustyzip_core::compress(&[input.to_path_buf()], archive, options, &progress).unwrap();

    progress
}

fn test(archive: &Path) -> Result<()> {
    rustyzip_core::test(archive, None, 4, &Progress::default())
}

fn extract(archive: &Path, output: &Path) -> Result<()> {
    rustyzip_core::extract(archive, &ExtractOptions::new(output), &Progress::default())
}

fn names(archive: &Path) -> Vec<String> {
    let entries = rustyzip_core::list(archive, None, &Progress::default()).unwrap();

    entries.into_iter().map(|entry| entry.path).collect()
}

fn file_header(size: u64) -> Header {
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Regular);
    header.set_mode(0o644);
    header.set_mtime(1_000_000_000);
    header.set_size(size);

    header
}

/// Writes a tar with a file `a.txt` and whatever `add_more` puts after it.
fn write_tar(folder: &Path, add_more: impl FnOnce(&mut Builder<Vec<u8>>)) -> PathBuf {
    let mut builder = Builder::new(Vec::new());
    builder.append_data(&mut file_header(5), "a.txt", &b"hello"[..]).unwrap();
    add_more(&mut builder);
    let archive = folder.join("made.tar");
    fs::write(&archive, builder.into_inner().unwrap()).unwrap();

    archive
}

/// Adds a member just as it is, while the builder would tidy up its name.
fn append_raw(builder: &mut Builder<Vec<u8>>, name: &[u8], kind: EntryType, data: &[u8]) {
    let mut header = file_header(data.len() as u64);
    header.set_entry_type(kind);
    header.set_mode(0o755);
    header.as_old_mut().name[..name.len()].copy_from_slice(name);
    header.set_cksum();
    builder.append(&header, data).unwrap();
}

#[test]
fn every_level_gives_the_files_back() {
    for format in TAR_FORMATS {
        for level in [0, 1, 7, 9] {
            let mut options = CompressOptions::new(format);
            options.level = level;
            round_trip(options);
        }
    }
}

#[test]
fn volumes_hold_every_format() {
    for format in TAR_FORMATS {
        let mut options = CompressOptions::new(format);
        options.volume_size = Some(100_000);
        round_trip(options);
    }
}

#[test]
fn files_keep_their_time() {
    let work = TempDir::new().unwrap();
    let input = work.path().join("old.txt");
    fs::write(&input, "old").unwrap();
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_234_567_890);
    fs::File::options().write(true).open(&input).unwrap().set_modified(modified).unwrap();
    let archive = work.path().join("old.tar");
    pack(&input, &archive, &CompressOptions::new(ArchiveFormat::Tar));

    let output = work.path().join("out");
    extract(&archive, &output).unwrap();
    let listing = rustyzip_core::list(&archive, None, &Progress::default()).unwrap();

    assert_eq!(fs::metadata(output.join("old.txt")).unwrap().modified().unwrap(), modified);
    assert_eq!(listing[0].modified, Some(modified));
}

#[test]
fn many_small_files_stay_in_order() {
    const COUNT: usize = 1100;

    let work = TempDir::new().unwrap();
    let tree = work.path().join("tree");
    fs::create_dir(&tree).unwrap();

    for number in 0..COUNT {
        fs::write(tree.join(format!("{number:05}.txt")), number.to_string().repeat(number % 500)).unwrap();
    }

    let archive = work.path().join("many.tar.gz");
    pack(&tree, &archive, &CompressOptions::new(ArchiveFormat::TarGzip));
    let output = work.path().join("out");
    extract(&archive, &output).unwrap();

    let expected: Vec<String> = (0..COUNT).map(|number| format!("tree/{number:05}.txt")).collect();
    assert_eq!(names(&archive)[1..], expected);
    assert_same_tree(&tree, &output.join("tree"));
}

/// How far before the end of the file a bit is flipped. All of it comes after the end of the tar.
const DAMAGES: [(ArchiveFormat, &[usize]); 4] = [
    (ArchiveFormat::TarGzip, &[1, 5, 8]),
    (ArchiveFormat::TarBzip2, &[3, 4]),
    (ArchiveFormat::TarXz, &[1, 5, 8, 12, 16, 28]),
    (ArchiveFormat::TarZstd, &[1, 4]),
];

#[test]
fn damage_after_the_last_file_is_noticed() {
    for (format, places) in DAMAGES {
        let work = TempDir::new().unwrap();
        let tree = sample_tree(work.path());
        let archive = work.path().join(format!("damaged.{}", format.extension()));
        pack(&tree, &archive, &CompressOptions::new(format));
        test(&archive).unwrap();
        let intact = fs::read(&archive).unwrap();

        for place in places {
            let mut damaged = intact.clone();
            damaged[intact.len() - place] ^= 0x10;
            fs::write(&archive, damaged).unwrap();

            assert!(test(&archive).is_err(), "{format}: test, {place} bytes before the end");
            let output = work.path().join(format!("out_{place}"));
            assert!(extract(&archive, &output).is_err(), "{format}: extract, {place} bytes before the end");
            assert_same_tree(&tree, &output.join("tree"));
        }
    }
}

#[test]
fn an_archive_that_was_cut_off_is_noticed() {
    for format in TAR_FORMATS {
        let work = TempDir::new().unwrap();
        let tree = sample_tree(work.path());
        let archive = work.path().join(format!("cut.{}", format.extension()));
        pack(&tree, &archive, &CompressOptions::new(format));

        let whole = fs::read(&archive).unwrap();
        for size in [whole.len() / 2, whole.len() * 9 / 10] {
            fs::write(&archive, &whole[..size]).unwrap();

            let output = work.path().join(format!("out_{size}"));
            for failed in [test(&archive), extract(&archive, &output)] {
                let message = failed.unwrap_err().to_string();
                assert_eq!(message, "the archive ends too early", "{format}: {size} of {} bytes", whole.len());
            }
        }
    }
}

/// Without looking for the end of the tar, nobody would miss the files that are gone.
#[test]
fn a_tar_that_was_cut_off_between_two_files_is_noticed() {
    let work = TempDir::new().unwrap();
    let whole = fs::read(write_tar(work.path(), |_| ())).unwrap();
    let first_member = 2 * BLOCK_SIZE;
    let mut packer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    packer.write_all(&whole[..first_member]).unwrap();

    for (name, content) in [
        ("cut.tar", whole[..first_member].to_vec()),
        ("packed.tar.gz", packer.finish().unwrap()),
        ("nothing.tar", Vec::new()),
    ] {
        let archive = work.path().join(name);
        fs::write(&archive, content).unwrap();
        let output = work.path().join(format!("out of {name}"));

        assert_eq!(test(&archive).unwrap_err().to_string(), "the archive ends too early", "{name}");
        assert_eq!(extract(&archive, &output).unwrap_err().to_string(), "the archive ends too early", "{name}");
        assert_eq!(output.join("a.txt").exists(), name != "nothing.tar");
    }
}

#[test]
fn a_damaged_header_is_not_part_of_the_message() {
    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| append_raw(builder, b"b.txt", EntryType::Regular, b"end"));
    let mut damaged = fs::read(&archive).unwrap();
    damaged[2 * BLOCK_SIZE..3 * BLOCK_SIZE].fill(0x9B);
    fs::write(&archive, damaged).unwrap();

    let message = test(&archive).unwrap_err().to_string();

    assert!(message.starts_with("the archive is damaged"), "{message}");
}

#[test]
fn listing_a_plain_tar_that_was_cut_off_fails() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let archive = work.path().join("cut.tar");
    pack(&tree, &archive, &CompressOptions::new(ArchiveFormat::Tar));
    let size = fs::metadata(&archive).unwrap().len();
    OpenOptions::new().write(true).open(&archive).unwrap().set_len(size / 2).unwrap();

    assert!(rustyzip_core::list(&archive, None, &Progress::default()).is_err());
}

#[test]
fn a_selection_comes_out_of_every_format() {
    for format in TAR_FORMATS {
        let work = TempDir::new().unwrap();
        let tree = sample_tree(work.path());
        let archive = work.path().join(format!("a.{}", format.extension()));
        pack(&tree, &archive, &CompressOptions::new(format));
        let output = work.path().join("out");
        let mut options = ExtractOptions::new(&output);
        options.selection = vec!["tree/docs/text.txt".to_string()];
        let progress = Progress::default();
        rustyzip_core::extract(&archive, &options, &progress).unwrap();

        let text = fs::read(output.join("tree/docs/text.txt")).unwrap();
        assert!(text == fs::read(tree.join("docs/text.txt")).unwrap(), "{format}");
        assert!(!output.join("tree/docs/deep").exists(), "{format}");
        assert_eq!(progress.done(), progress.total(), "{format}");
    }
}

#[test]
fn hard_links_become_second_names() {
    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| {
        let mut link = file_header(0);
        link.set_entry_type(EntryType::Link);
        builder.append_link(&mut link, "links/b.txt", "./a.txt").unwrap();
    });
    let output = work.path().join("out");
    test(&archive).unwrap();
    extract(&archive, &output).unwrap();

    let link = output.join("links/b.txt");
    assert_eq!(fs::read(&link).unwrap(), b"hello");
    OpenOptions::new().append(true).open(output.join("a.txt")).unwrap().write_all(b" again").unwrap();
    assert_eq!(fs::read(&link).unwrap(), b"hello again");
}

#[test]
fn hard_links_cannot_leave_the_output_folder() {
    let work = TempDir::new().unwrap();
    fs::write(work.path().join("secret.txt"), "secret").unwrap();
    let archive = write_tar(work.path(), |builder| {
        let mut link = file_header(0);
        link.set_entry_type(EntryType::Link);
        builder.append_link(&mut link, "b.txt", "../secret.txt").unwrap();
    });
    let output = work.path().join("out");

    let result = extract(&archive, &output);

    assert!(matches!(result, Err(Error::Incomplete(1))), "{result:?}");
    assert!(!output.join("b.txt").exists());
    assert!(output.join("a.txt").exists());
}

#[test]
fn links_devices_and_pipes_are_skipped_with_a_warning() {
    const NO_FILE: &str = "skipped b.txt: it is neither a file nor a folder";

    for (kind, warning) in [
        (EntryType::Symlink, "skipped b.txt: it is a symbolic link"),
        (EntryType::Char, NO_FILE),
        (EntryType::Block, NO_FILE),
        (EntryType::Fifo, NO_FILE),
    ] {
        let work = TempDir::new().unwrap();
        let archive = write_tar(work.path(), |builder| {
            append_raw(builder, b"b.txt", kind, b"");
            append_raw(builder, b"c.txt", EntryType::Regular, b"end");
        });
        let output = work.path().join("out");
        let progress = Progress::default();
        rustyzip_core::extract(&archive, &ExtractOptions::new(&output), &progress).unwrap();

        assert_eq!(progress.warnings(), [warning], "{kind:?}");
        assert!(!output.join("b.txt").exists(), "{kind:?}");
        assert_eq!(fs::read(output.join("c.txt")).unwrap(), b"end", "{kind:?}");
    }
}

#[test]
fn a_sparse_file_is_not_unpacked_without_its_zeros() {
    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| {
        let records = [("GNU.sparse.major", &b"1"[..]), ("GNU.sparse.name", b"b.bin")];
        builder.append_pax_extensions(records).unwrap();
        append_raw(builder, b"GNUSparseFile.0/b.bin", EntryType::Regular, b"1\n5000\n3\n");
    });
    let output = work.path().join("out");
    let progress = Progress::default();

    let result = rustyzip_core::extract(&archive, &ExtractOptions::new(&output), &progress);

    assert!(matches!(result, Err(Error::Incomplete(1))), "{result:?}");
    assert!(progress.warnings()[0].contains("b.bin"), "{:?}", progress.warnings());
    assert_eq!(fs::read_dir(&output).unwrap().count(), 1);
}

#[test]
fn every_way_to_mark_a_folder_is_understood() {
    for kind in [EntryType::Directory, EntryType::Regular, EntryType::new(b'D')] {
        let work = TempDir::new().unwrap();
        let archive = write_tar(work.path(), |builder| {
            append_raw(builder, b"folder/", kind, b"");
            append_raw(builder, b"folder/b.txt", EntryType::Regular, b"end");
        });
        let output = work.path().join("out");
        let progress = Progress::default();
        rustyzip_core::extract(&archive, &ExtractOptions::new(&output), &progress).unwrap();

        let listing = rustyzip_core::list(&archive, None, &progress).unwrap();
        assert!(listing[1].is_dir, "{kind:?}");
        assert_eq!(fs::read(output.join("folder/b.txt")).unwrap(), b"end", "{kind:?}");
        assert!(progress.warnings().is_empty(), "{:?}", progress.warnings());
    }
}

/// Many tars are made with `.` for the folder, and then all their names start with it.
#[test]
fn the_folder_a_tar_was_made_in_is_not_unpacked() {
    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| {
        append_raw(builder, b"./", EntryType::Directory, b"");
        append_raw(builder, b"./folder/b.txt", EntryType::Regular, b"end");
    });
    let output = work.path().join("out");
    let progress = Progress::default();
    rustyzip_core::extract(&archive, &ExtractOptions::new(&output), &progress).unwrap();

    assert_eq!(names(&archive), ["a.txt", "folder/b.txt"]);
    assert_eq!(fs::read(output.join("folder/b.txt")).unwrap(), b"end");
    assert!(progress.warnings().is_empty(), "{:?}", progress.warnings());
}

/// This is how tar updates a file.
#[test]
fn the_last_version_of_a_file_counts() {
    const SIZES: [usize; 6] = [5_000_000, 4_000_000, 3_000_000, 2_000_000, 1_000_000, 10];

    let names = if cfg!(windows) { ["b.txt", "B.TXT"] } else { ["b.txt"; 2] };
    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| {
        for (version, size) in SIZES.into_iter().enumerate() {
            let name = names[version % names.len()];
            append_raw(builder, name.as_bytes(), EntryType::Regular, &vec![version as u8; size]);
        }
    });
    let output = work.path().join("out");
    let mut options = ExtractOptions::new(&output);
    options.overwrite = OverwriteMode::Overwrite;
    rustyzip_core::extract(&archive, &options, &Progress::default()).unwrap();

    assert!(fs::read(output.join("b.txt")).unwrap() == [5; 10]);
}

#[test]
fn a_second_version_of_a_file_is_asked_about_like_any_other_file() {
    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| {
        append_raw(builder, b"a.txt", EntryType::Regular, b"second");
        append_raw(builder, b"a.txt", EntryType::Regular, b"third");
    });
    let output = work.path().join("out");
    let first = output.join("a.txt");
    let existing = first.clone();
    let question = Arc::new(move |asked: &Path| (asked == existing).then_some(OverwriteMode::RenameNew));
    let options = ExtractOptions { question: Some(question), ..ExtractOptions::new(&output) };
    rustyzip_core::extract(&archive, &options, &Progress::default()).unwrap();

    assert_eq!(fs::read(first).unwrap(), b"hello");
    assert_eq!(fs::read(output.join("a (1).txt")).unwrap(), b"second");
    assert_eq!(fs::read(output.join("a (2).txt")).unwrap(), b"third");
}

/// The source of Linux has a few names that only differ in upper and lower case.
#[test]
fn files_of_the_same_name_do_not_end_the_job() {
    let same_name = if cfg!(windows) { "A.TXT" } else { "a.txt" };
    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| {
        append_raw(builder, same_name.as_bytes(), EntryType::Regular, b"second");
        append_raw(builder, b"b.txt", EntryType::Regular, b"end");
        let mut link = file_header(0);
        link.set_entry_type(EntryType::Link);
        builder.append_link(&mut link, same_name, "b.txt").unwrap();
    });
    let output = work.path().join("out");
    let progress = Progress::default();

    let result = rustyzip_core::extract(&archive, &ExtractOptions::new(&output), &progress);

    assert!(matches!(result, Err(Error::Incomplete(2))), "{result:?}");
    let warnings = progress.warnings();
    assert!(warnings.iter().all(|warning| warning.starts_with(same_name)), "{warnings:?}");
    assert_eq!(fs::read(output.join("a.txt")).unwrap(), b"hello");
    assert_eq!(fs::read(output.join("b.txt")).unwrap(), b"end");
}

/// Git starts every tar with the name of the commit.
#[test]
fn a_remark_about_the_archive_is_not_a_file() {
    const REMARK: &[u8] = b"16 comment=main\n";

    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| {
        let mut remark = Header::new_ustar();
        remark.set_entry_type(EntryType::XGlobalHeader);
        remark.set_size(REMARK.len() as u64);
        builder.append_data(&mut remark, "pax_global_header", REMARK).unwrap();
        builder.append_data(&mut file_header(3), "b.txt", &b"end"[..]).unwrap();
    });
    let progress = Progress::default();
    rustyzip_core::extract(&archive, &ExtractOptions::new(work.path().join("out")), &progress).unwrap();

    assert_eq!(names(&archive), ["a.txt", "b.txt"]);
    assert!(progress.warnings().is_empty(), "{:?}", progress.warnings());
}

#[test]
fn a_name_in_an_old_encoding_only_gives_a_warning() {
    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| {
        append_raw(builder, b"caf\xE9.txt", EntryType::Regular, b"end");
    });
    let output = work.path().join("out");
    let progress = Progress::default();
    rustyzip_core::extract(&archive, &ExtractOptions::new(&output), &progress).unwrap();

    assert_eq!(names(&archive), ["a.txt", "caf\u{FFFD}.txt"]);
    assert_eq!(fs::read(output.join("caf\u{FFFD}.txt")).unwrap(), b"end");
    let warnings = progress.warnings();
    assert!(matches!(&warnings[..], [warning] if warning.starts_with("caf\u{FFFD}.txt")), "{warnings:?}");
}

/// Files of 8 GiB and more have their size in such a record.
#[test]
fn the_size_may_be_in_a_record_of_its_own() {
    let data = pseudo_random_bytes(BLOCK_SIZE * 3 + 10);
    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| {
        let size = data.len().to_string();
        builder.append_pax_extensions([("size", size.as_bytes())]).unwrap();
        let mut header = file_header(0);
        header.set_path("b.bin").unwrap();
        header.set_cksum();
        let output = builder.get_mut();
        output.extend_from_slice(header.as_bytes());
        output.extend_from_slice(&data);
        output.resize(output.len().next_multiple_of(BLOCK_SIZE), 0);
        builder.append_data(&mut file_header(3), "c.txt", &b"end"[..]).unwrap();
    });
    let output = work.path().join("out");
    let listing = rustyzip_core::list(&archive, None, &Progress::default()).unwrap();
    extract(&archive, &output).unwrap();

    assert_eq!(listing[1].size, Some(data.len() as u64));
    assert!(fs::read(output.join("b.bin")).unwrap() == data);
    assert_eq!(fs::read(output.join("c.txt")).unwrap(), b"end");
}

#[test]
fn a_growing_file_does_not_break_the_archive() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let log = tree.join("docs/growing.log");
    fs::write(&log, SAMPLE_TEXT).unwrap();
    let is_done = AtomicBool::new(false);

    thread::scope(|scope| {
        scope.spawn(|| {
            let mut file = OpenOptions::new().append(true).open(&log).unwrap();

            while !is_done.load(Ordering::Relaxed) {
                file.write_all(SAMPLE_TEXT.as_bytes()).unwrap();
                thread::sleep(Duration::from_micros(100));
            }
        });

        for round in 0..20 {
            let archive = work.path().join(format!("{round}.tar"));
            pack(&tree, &archive, &CompressOptions::new(ArchiveFormat::Tar));
            let output = work.path().join(format!("out_{round}"));
            extract(&archive, &output).unwrap();
            let packed = fs::read(output.join("tree/docs/growing.log")).unwrap();
            assert!(fs::read(&log).unwrap().starts_with(&packed));
            assert!(output.join("tree/docs/text.txt").exists());
        }

        is_done.store(true, Ordering::Relaxed);
    });
}

/// Another program can keep a file for itself, or only its data.
#[cfg(windows)]
const LOCKS: [fn(&Path) -> fs::File; 2] = [
    |path| {
        use std::os::windows::fs::OpenOptionsExt;

        OpenOptions::new().read(true).share_mode(0).open(path).unwrap()
    },
    |path| {
        let file = fs::File::open(path).unwrap();
        file.lock().unwrap();

        file
    },
];

#[cfg(windows)]
#[test]
fn a_locked_file_is_left_out_with_a_warning() {
    for (size, lock) in [100, 5 << 20].into_iter().flat_map(|size| LOCKS.map(|lock| (size, lock))) {
        let work = TempDir::new().unwrap();
        let tree = sample_tree(work.path());
        let locked = tree.join("docs/locked.bin");
        fs::write(&locked, vec![1; size]).unwrap();
        let _lock = lock(&locked);
        let archive = work.path().join("a.tar");
        let progress = pack(&tree, &archive, &CompressOptions::new(ArchiveFormat::Tar));

        let names = names(&archive);
        assert!(!names.iter().any(|name| name.ends_with("locked.bin")), "{names:?}");
        assert!(names.iter().any(|name| name.ends_with("text.txt")), "{names:?}");
        let warnings = progress.warnings();
        assert!(matches!(&warnings[..], [warning] if warning.contains("locked.bin")), "{warnings:?}");
        assert_eq!(progress.done(), progress.total());
    }
}

/// Many programs lock an empty file to show that a folder is theirs.
#[test]
fn an_empty_file_is_packed_although_it_is_locked() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let lock = fs::File::create(tree.join("LOCK")).unwrap();
    lock.lock().unwrap();
    let archive = work.path().join("a.tar");

    let progress = pack(&tree, &archive, &CompressOptions::new(ArchiveFormat::Tar));

    assert_eq!(progress.warnings(), [""; 0]);
    assert!(names(&archive).contains(&"tree/LOCK".to_string()));
}

#[test]
fn progress_ends_at_the_end() {
    for format in TAR_FORMATS {
        let work = TempDir::new().unwrap();
        let tree = sample_tree(work.path());
        fs::write(tree.join("large.bin"), pseudo_random_bytes(5 << 20)).unwrap();
        let archive = work.path().join(format!("a.{}", format.extension()));

        let packing = pack(&tree, &archive, &CompressOptions::new(format));
        assert_eq!(packing.done(), packing.total(), "{format}: compress");

        let testing = Progress::default();
        rustyzip_core::test(&archive, None, 4, &testing).unwrap();
        assert_eq!(testing.done(), testing.total(), "{format}: test");

        let extracting = Progress::default();
        let options = ExtractOptions::new(work.path().join("out"));
        rustyzip_core::extract(&archive, &options, &extracting).unwrap();
        assert_eq!(extracting.done(), extracting.total(), "{format}: extract");
    }
}

#[test]
fn an_archive_without_files_is_fine() {
    for format in TAR_FORMATS {
        let work = TempDir::new().unwrap();
        let folder = work.path().join("empty");
        fs::create_dir(&folder).unwrap();
        let archive = work.path().join(format!("a.{}", format.extension()));
        pack(&folder, &archive, &CompressOptions::new(format));

        test(&archive).unwrap();
        assert_eq!(names(&archive).len(), 1, "{format}");
    }
}

/// The files before the damage are worth having.
#[test]
fn files_before_the_damage_are_unpacked() {
    let work = TempDir::new().unwrap();
    let archive = write_tar(work.path(), |builder| {
        builder.append_data(&mut file_header(1 << 20), "b.bin", io::repeat(7).take(1 << 20)).unwrap();
    });
    OpenOptions::new().write(true).open(&archive).unwrap().set_len(100_000).unwrap();
    let output = work.path().join("out");

    assert!(extract(&archive, &output).is_err());
    assert_eq!(fs::read(output.join("a.txt")).unwrap(), b"hello");
}
