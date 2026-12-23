//! What unpacking does with files, folders, damage, passwords and a job that is cancelled.

mod common;
mod container;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

use lzma_rust2::filter::delta::DeltaWriter;
use rustyzip_core::{
    ArchiveFormat, CompressOptions, Error, ExtractOptions, LEVEL_STORE, Method, OverwriteMode, Progress,
};
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod, NtTime};
use tempfile::TempDir;

use common::*;
use container::{Entry, File};

const MIB: usize = 1 << 20;
const DICTIONARY: u8 = 24;

/// An archive in a folder of its own, next to the folder it is unpacked into.
struct Archive {
    work: TempDir,
    options: ExtractOptions,
}

impl Archive {
    fn new(bytes: &[u8]) -> Self {
        let archive = Self::empty();
        fs::write(archive.path(), bytes).unwrap();

        archive
    }

    fn empty() -> Self {
        let work = TempDir::new().unwrap();
        let options = ExtractOptions::new(work.path().join("out"));

        Self { work, options }
    }

    /// An archive with the entries that `fill` puts into it, each file in a block of its own.
    fn written_by(fill: impl FnOnce(&mut ArchiveWriter<fs::File>)) -> Self {
        let archive = Self::empty();
        let mut writer = ArchiveWriter::create(archive.path()).unwrap();
        writer.set_content_methods(vec![EncoderMethod::COPY.into()]);
        fill(&mut writer);
        writer.finish().unwrap();

        archive
    }

    /// An archive of the sample tree.
    fn of_tree(options: &CompressOptions) -> Self {
        let archive = Self::empty();
        let tree = sample_tree(archive.work.path());
        rustyzip_core::compress(&[tree], &archive.path(), options, &Progress::default()).unwrap();

        archive
    }

    fn path(&self) -> PathBuf {
        self.work.path().join("archive.7z")
    }

    fn unpacked(&self, name: &str) -> PathBuf {
        self.options.output_dir.join(name)
    }

    fn extract(&self) -> (Result<(), Error>, Progress) {
        let progress = Progress::default();

        (rustyzip_core::extract(&self.path(), &self.options, &progress), progress)
    }

    fn extract_all(&self) {
        let (result, progress) = self.extract();
        assert!(result.is_ok(), "{result:?}: {:?}", progress.warnings());
        assert_eq!(progress.warnings(), Vec::<String>::new());
        assert_eq!(progress.done(), progress.total());
    }
}

fn push_file(writer: &mut ArchiveWriter<fs::File>, entry: ArchiveEntry, data: &[u8]) {
    writer.push_archive_entry(entry, Some(data)).unwrap();
}

fn push_folder(writer: &mut ArchiveWriter<fs::File>, entry: ArchiveEntry) {
    writer.push_archive_entry::<&[u8]>(entry, None).unwrap();
}

fn with_time(entry: ArchiveEntry, time: SystemTime) -> ArchiveEntry {
    let last_modified_date = NtTime::try_from(time).unwrap();

    ArchiveEntry { has_last_modified_date: true, last_modified_date, ..entry }
}

fn with_attributes(entry: ArchiveEntry, windows_attributes: u32) -> ArchiveEntry {
    ArchiveEntry { has_windows_attributes: true, windows_attributes, ..entry }
}

fn hours_after_epoch(hours: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(hours * 3600)
}

fn names_below(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();

    names
}

#[test]
fn files_and_folders_get_their_times_back() {
    let times = [400_000, 410_000, 420_000].map(hours_after_epoch);
    let archive = Archive::written_by(|writer| {
        push_folder(writer, with_time(ArchiveEntry::new_directory("outer"), times[0]));
        push_folder(writer, with_time(ArchiveEntry::new_directory("outer/inner"), times[1]));
        push_file(writer, with_time(ArchiveEntry::new_file("outer/inner/file"), times[2]), b"data");
        push_file(writer, ArchiveEntry::new_file("outer/other"), b"data");
    });
    archive.extract_all();

    for (name, time) in ["outer", "outer/inner", "outer/inner/file"].iter().zip(times) {
        assert_eq!(fs::metadata(archive.unpacked(name)).unwrap().modified().unwrap(), time, "{name}");
    }
}

#[cfg(windows)]
mod attributes {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    use super::*;

    const READ_ONLY: u32 = 0x01;
    const HIDDEN: u32 = 0x02;
    const SYSTEM: u32 = 0x04;
    const FOLDER: u32 = 0x10;
    const ARCHIVE: u32 = 0x20;

    fn attributes_of(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().file_attributes()
    }

    #[test]
    fn files_and_folders_get_their_attributes_back() {
        let files =
            [("locked", READ_ONLY | ARCHIVE), ("hidden", HIDDEN | ARCHIVE), ("system", SYSTEM | HIDDEN | ARCHIVE)];
        let folder_attributes = READ_ONLY | HIDDEN;
        let archive = Archive::written_by(|writer| {
            push_folder(writer, with_attributes(ArchiveEntry::new_directory("folder"), folder_attributes | FOLDER));

            for (name, attributes) in files {
                let entry = ArchiveEntry::new_file(&format!("folder/{name}"));
                push_file(writer, with_attributes(entry, attributes), name.as_bytes());
            }
        });
        archive.extract_all();

        assert_eq!(attributes_of(&archive.unpacked("folder")), folder_attributes | FOLDER);

        for (name, attributes) in files {
            let path = archive.unpacked("folder").join(name);
            assert_eq!(attributes_of(&path), attributes, "{name}");
            assert_eq!(fs::read(&path).unwrap(), name.as_bytes());
        }
    }

    #[test]
    fn read_only_files_can_be_overwritten() {
        let mut archive = Archive::written_by(|writer| {
            push_file(
                writer,
                with_attributes(ArchiveEntry::new_file("locked"), READ_ONLY | HIDDEN),
                b"from the archive",
            );
        });
        archive.extract_all();
        archive.options.overwrite = OverwriteMode::Overwrite;
        archive.extract_all();

        assert_eq!(fs::read(archive.unpacked("locked")).unwrap(), b"from the archive");
    }

    #[test]
    fn a_file_in_use_does_not_stop_the_others() {
        let mut archive = Archive::written_by(|writer| {
            for name in ["first", "in use", "last"] {
                push_file(writer, ArchiveEntry::new_file(name), b"from the archive");
            }
        });
        archive.options.overwrite = OverwriteMode::Overwrite;
        fs::create_dir(&archive.options.output_dir).unwrap();
        let in_use = archive.unpacked("in use");
        let _in_use = fs::OpenOptions::new().write(true).create_new(true).share_mode(0).open(in_use).unwrap();
        let (result, progress) = archive.extract();

        assert!(matches!(result, Err(Error::Incomplete(1))), "{result:?}");
        assert!(progress.warnings()[0].starts_with("in use: "), "{:?}", progress.warnings());
        assert_eq!(fs::read(archive.unpacked("first")).unwrap(), b"from the archive");
        assert_eq!(fs::read(archive.unpacked("last")).unwrap(), b"from the archive");
    }
}

#[cfg(unix)]
#[test]
fn files_and_folders_get_their_permissions_back() {
    use std::os::unix::fs::PermissionsExt;

    const HOLDS_UNIX_MODE: u32 = 0x8000;
    let entries = [("folder", 0o040_750), ("folder/script", 0o100_755), ("folder/secret", 0o100_600)];
    let archive = Archive::written_by(|writer| {
        for (name, mode) in entries {
            let attributes = mode << 16 | HOLDS_UNIX_MODE;
            match name {
                "folder" => push_folder(writer, with_attributes(ArchiveEntry::new_directory(name), attributes)),
                _ => push_file(writer, with_attributes(ArchiveEntry::new_file(name), attributes), b"data"),
            }
        }
    });
    archive.extract_all();

    for (name, mode) in entries {
        let permissions = fs::metadata(archive.unpacked(name)).unwrap().permissions();
        assert_eq!(permissions.mode(), mode, "{name}");
    }
}

#[test]
fn existing_files_are_replaced_kept_or_joined() {
    let mut archive = Archive::written_by(|writer| push_file(writer, ArchiveEntry::new_file("a.txt"), b"new"));
    let existing = archive.unpacked("a.txt");
    fs::create_dir(&archive.options.output_dir).unwrap();
    fs::write(&existing, "a longer text than the new one").unwrap();

    archive.options.overwrite = OverwriteMode::Skip;
    archive.extract_all();
    assert_eq!(fs::read(&existing).unwrap(), b"a longer text than the new one");

    archive.options.overwrite = OverwriteMode::RenameNew;
    archive.extract_all();
    archive.extract_all();
    assert_eq!(fs::read(&existing).unwrap(), b"a longer text than the new one");
    assert_eq!(names_below(&archive.options.output_dir), ["a (1).txt", "a (2).txt", "a.txt"]);

    archive.options.overwrite = OverwriteMode::Overwrite;
    archive.extract_all();
    assert_eq!(fs::read(&existing).unwrap(), b"new");
}

#[test]
fn a_blocked_file_does_not_stop_the_others() {
    let mut archive = Archive::of_tree(&CompressOptions::new(ArchiveFormat::SevenZip));
    archive.options.overwrite = OverwriteMode::Overwrite;
    fs::create_dir_all(archive.unpacked("tree/docs/text.txt/a folder in the way")).unwrap();
    let (result, progress) = archive.extract();

    assert!(matches!(result, Err(Error::Incomplete(1))), "{result:?}");
    assert_eq!(progress.warnings().len(), 1);
    assert!(progress.warnings()[0].starts_with("tree/docs/text.txt: "), "{:?}", progress.warnings());
    assert_eq!(progress.done(), progress.total());
    assert_eq!(fs::read(archive.unpacked("tree/docs/deep/random.bin")).unwrap(), pseudo_random_bytes(RANDOM_LEN));
    assert!(archive.unpacked("tree/empty.txt").exists() && archive.unpacked("tree/empty_folder").exists());
}

#[test]
fn symbolic_links_are_left_out_with_a_warning() {
    const UNIX_LINK: u32 = 0o120_777 << 16 | 0x8000;

    let archive = Archive::written_by(|writer| {
        push_file(writer, with_attributes(ArchiveEntry::new_file("link"), UNIX_LINK), b"good.txt");
        push_file(writer, ArchiveEntry::new_file("good.txt"), b"data");
    });
    let (result, progress) = archive.extract();

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(progress.warnings(), ["skipped link: it is a symbolic link"]);
    assert_eq!(names_below(&archive.unpacked("")), ["good.txt"]);
    assert_eq!(progress.done(), progress.total());
}

#[test]
fn nothing_is_written_outside_of_the_output_folder() {
    let files =
        ["../out.txt", "..\\out.txt", "a/../../out.txt", "a/.. /.. /out.txt", "/root.txt", "C:/drive.txt", ".. "];
    let folders = ["../folder", "..", ".. ", "..."];
    let archive = Archive::written_by(|writer| {
        for name in files {
            push_file(writer, ArchiveEntry::new_file(name), b"data");
        }

        for name in folders {
            push_folder(writer, with_time(ArchiveEntry::new_directory(name), hours_after_epoch(1)));
        }

        push_file(writer, ArchiveEntry::new_file("good.txt"), b"data");
    });
    let (result, _) = archive.extract();

    assert!(matches!(result, Err(Error::Incomplete(_))), "{result:?}");
    assert_eq!(names_below(archive.work.path()), ["archive.7z", "out"]);
    assert_ne!(fs::metadata(archive.work.path()).unwrap().modified().unwrap(), hours_after_epoch(1));
    assert_eq!(fs::read(archive.unpacked("good.txt")).unwrap(), b"data");
    assert_eq!(fs::read(archive.unpacked("root.txt")).unwrap(), b"data");
}

fn stored_archive(files: &[File]) -> Archive {
    let packed: Vec<u8> = files.iter().flat_map(|file| file.data.clone()).collect();

    Archive::new(&container::archive(&[container::STORED], &packed, files))
}

fn assert_unpacked(archive: &Archive, files: &[File]) {
    for file in files {
        assert!(fs::read(archive.unpacked(&file.name)).unwrap() == file.data, "{} is different", file.name);
    }
}

#[test]
fn an_empty_file_between_others_is_unpacked_once() {
    let files = [File::new("d/a.txt", "first"), File::new("d/b.txt", ""), File::new("d/c.txt", "third")];
    let mut archive = stored_archive(&files);
    archive.options.overwrite = OverwriteMode::RenameNew;
    archive.extract_all();

    assert_unpacked(&archive, &files);
    assert_eq!(names_below(&archive.unpacked("d")), ["a.txt", "b.txt", "c.txt"]);
}

#[test]
fn an_empty_file_with_a_place_in_a_block_can_be_unpacked_alone() {
    let files = [File::new("large", pseudo_random_bytes(9 * MIB)), File::new("empty", ""), File::new("last", "data")];
    let entries: Vec<Entry> = files.iter().map(|file| Entry { has_stream: true, ..Entry::from(file) }).collect();
    let packed = container::stored_units(&[&files[0].data, &files[2].data]);
    let mut archive = Archive::new(&container::archive_listing(&[&container::lzma2(DICTIONARY)], &packed, &entries));
    archive.extract_all();
    assert_unpacked(&archive, &files);

    archive.options.output_dir = archive.work.path().join("alone");
    archive.options.selection = vec!["empty".to_string()];
    archive.extract_all();
    assert_eq!(names_below(&archive.options.output_dir), ["empty"]);
}

/// Large files in parts that start over often enough for several threads.
fn archive_of_large_files() -> (Archive, [File; 4]) {
    let data = pseudo_random_bytes(40 * MIB);
    let files = [
        File::new("small.bin", &data[..100]),
        File::new("large.bin", &data[100..20 * MIB]),
        File::new("exact.bin", &data[20 * MIB..30 * MIB]),
        File::new("last.bin", &data[30 * MIB..]),
    ];
    let units: Vec<&[u8]> = data.chunks(10 * MIB).collect();
    let bytes = container::archive(&[&container::lzma2(DICTIONARY)], &container::stored_units(&units), &files);

    (Archive::new(&bytes), files)
}

#[test]
fn large_files_are_put_together_from_many_parts() {
    let (archive, files) = archive_of_large_files();
    archive.extract_all();

    assert_unpacked(&archive, &files);
}

#[test]
fn a_selected_file_only_takes_what_comes_before_it() {
    let (mut archive, files) = archive_of_large_files();
    archive.options.selection = vec!["exact.bin".to_string()];
    let (result, progress) = archive.extract();

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(names_below(&archive.options.output_dir), ["exact.bin"]);
    assert_unpacked(&archive, &files[2..3]);
    assert_eq!([progress.done(), progress.total()], [30 * MIB as u64; 2]);
}

#[test]
fn nothing_is_unpacked_after_the_last_selected_file() {
    const INVALID_HEADER: u8 = 0x03;
    let files = [File::new("wanted", vec![b'a'; MIB]), File::new("damaged", vec![b'b'; MIB])];
    let mut packed = container::stored_units(&[&files[0].data, &files[1].data]);
    let second_unit = container::stored_units(&[&files[0].data]).len() - 1;
    packed[second_unit] = INVALID_HEADER;
    let mut archive = Archive::new(&container::archive(&[&container::lzma2(DICTIONARY)], &packed, &files));

    let (result, progress) = archive.extract();
    assert!(matches!(result, Err(Error::Incomplete(1))), "{result:?}");
    assert_eq!(progress.warnings(), ["damaged: its data in the archive is damaged"]);
    assert_eq!(progress.done(), progress.total());

    archive.options.overwrite = OverwriteMode::Overwrite;
    archive.options.selection = vec!["wanted".to_string()];
    archive.extract_all();
    assert_unpacked(&archive, &files[..1]);
}

/// Large files and a small one under a filter, so that each can only be unpacked after the ones
/// before it.
fn archive_of_sounds() -> (Archive, [File; 3]) {
    const SAMPLE_SIZE: usize = 4;
    let sounds = pseudo_random_bytes(20 * MIB);
    let files = [
        File::new("first.wav", &sounds[..9 * MIB]),
        File::new("second.wav", &sounds[9 * MIB..19 * MIB]),
        File::new("third.wav", &sounds[19 * MIB..]),
    ];
    let mut filter = DeltaWriter::new(Vec::new(), SAMPLE_SIZE);
    filter.write_all(&sounds).unwrap();
    let methods = [&container::lzma2(DICTIONARY), container::DELTA_FILTER];
    let packed = container::stored_units(&[&filter.into_inner()]);

    (Archive::new(&container::archive(&methods, &packed, &files)), files)
}

#[test]
fn files_after_one_that_is_left_alone_are_unpacked_right() {
    let (mut archive, files) = archive_of_sounds();
    archive.options.overwrite = OverwriteMode::Skip;
    fs::create_dir(&archive.options.output_dir).unwrap();
    fs::write(archive.unpacked("first.wav"), "was here before").unwrap();
    archive.extract_all();

    assert_eq!(fs::read(archive.unpacked("first.wav")).unwrap(), b"was here before");
    assert_unpacked(&archive, &files[1..]);
}

#[test]
fn files_after_one_that_cannot_be_written_are_unpacked_right() {
    let (mut archive, files) = archive_of_sounds();
    archive.options.overwrite = OverwriteMode::Overwrite;
    fs::create_dir_all(archive.unpacked("first.wav/a folder in the way")).unwrap();
    let (result, progress) = archive.extract();

    assert!(matches!(result, Err(Error::Incomplete(1))), "{result:?}: {:?}", progress.warnings());
    assert!(progress.warnings()[0].starts_with("first.wav: "), "{:?}", progress.warnings());
    assert_unpacked(&archive, &files[1..]);
}

#[test]
fn a_damaged_file_is_named_and_the_others_are_unpacked() {
    let files: Vec<File> =
        (0..50).map(|index| File::new(&format!("{index}"), pseudo_random_bytes(3000 + index))).collect();
    let archive = stored_archive(&files);
    let mut bytes = fs::read(archive.path()).unwrap();
    let in_first_file = 1000;
    bytes[in_first_file] ^= 1;
    fs::write(archive.path(), bytes).unwrap();

    let (result, progress) = archive.extract();
    assert!(matches!(result, Err(Error::Incomplete(1))), "{result:?}");
    assert_eq!(progress.warnings(), ["0: its data in the archive is damaged"]);
    assert_unpacked(&archive, &files[1..]);

    let progress = Progress::default();
    let tested = rustyzip_core::test(&archive.path(), None, 4, &progress);
    assert!(matches!(tested, Err(Error::Incomplete(1))), "{tested:?}");
    assert_eq!(progress.warnings(), ["0: its data in the archive is damaged"]);
}

#[test]
fn a_file_with_a_wrong_checksum_is_damaged_even_in_a_block_of_its_own() {
    let mut archive = Archive::written_by(|writer| {
        for name in ["first", "second"] {
            push_file(writer, ArchiveEntry::new_file(name), &pseudo_random_bytes(5000));
        }
    });
    let mut bytes = fs::read(archive.path()).unwrap();
    bytes[1000] ^= 1;
    fs::write(archive.path(), bytes).unwrap();
    archive.options.threads = 1;

    let (result, progress) = archive.extract();
    assert!(matches!(result, Err(Error::Incomplete(1))), "{result:?}");
    assert_eq!(progress.warnings(), ["first: its data in the archive is damaged"]);
}

#[test]
fn files_packed_in_an_unknown_way_are_named_with_the_reason() {
    const UNKNOWN: &[u8] = &[0x04, 0x7F, 0x7F, 0x7F, 0x7F];
    let files = [File::new("a", "first"), File::new("b", "second")];
    let archive = Archive::new(&container::archive(&[UNKNOWN], b"firstsecond", &files));
    let (result, progress) = archive.extract();
    let warnings = progress.warnings();

    assert!(matches!(result, Err(Error::Incomplete(2))), "{result:?}");
    assert_eq!(warnings.len(), files.len());

    for (warning, file) in warnings.iter().zip(&files) {
        let reason = format!("{}: the way it is packed is not supported: ", file.name);
        assert!(warning.starts_with(&reason), "{warning}");
    }
}

#[test]
fn selected_paths_that_the_archive_does_not_have_are_named() {
    let work = TempDir::new().unwrap();
    let inputs = [sample_tree(work.path())];

    for format in [ArchiveFormat::SevenZip, ArchiveFormat::Zip, ArchiveFormat::TarZstd] {
        let archive = work.path().join(format!("archive.{}", format.extension()));
        rustyzip_core::compress(&inputs, &archive, &CompressOptions::new(format), &Progress::default()).unwrap();
        let selection = ["tree/docs/", "nothere", "tree/doc"].map(String::from).to_vec();
        let options = ExtractOptions { selection, ..ExtractOptions::new(work.path().join(format.extension())) };
        let progress = Progress::default();
        rustyzip_core::extract(&archive, &options, &progress).unwrap();
        let expected = ["nothere: not found in the archive", "tree/doc: not found in the archive"];

        assert_eq!(names_below(&options.output_dir.join("tree")), ["docs"], "{format:?}");
        assert_eq!(progress.warnings(), expected, "{format:?}");
    }
}

#[test]
fn an_archive_without_its_end_is_incomplete() {
    let whole = Archive::of_tree(&CompressOptions::new(ArchiveFormat::SevenZip));
    let bytes = fs::read(whole.path()).unwrap();

    for len in [0, 1, 31, 32, 33, bytes.len() / 2, bytes.len() - 1] {
        let (result, progress) = Archive::new(&bytes[..len]).extract();

        assert_eq!(result.unwrap_err().to_string(), "the archive is incomplete, its end is missing", "{len} bytes");
        assert_eq!(progress.warnings(), Vec::<String>::new());
    }
}

#[test]
fn an_archive_without_its_last_volume_is_incomplete() {
    let archive = Archive::empty();
    let input = archive.work.path().join("file");
    fs::write(&input, pseudo_random_bytes(5000)).unwrap();
    let options = CompressOptions { volume_size: Some(1500), ..CompressOptions::new(ArchiveFormat::SevenZip) };
    rustyzip_core::compress(&[input], &archive.path(), &options, &Progress::default()).unwrap();
    let volumes = rustyzip_core::volume_paths(&archive.work.path().join("archive.7z.001"));
    fs::remove_file(volumes.last().unwrap()).unwrap();
    let result = rustyzip_core::extract(&volumes[0], &archive.options, &Progress::default());

    assert_eq!(result.unwrap_err().to_string(), "the archive is incomplete, its end is missing");
}

#[test]
fn an_archive_with_a_damaged_start_is_not_called_incomplete() {
    let whole = Archive::of_tree(&CompressOptions::new(ArchiveFormat::SevenZip));
    let mut bytes = fs::read(whole.path()).unwrap();
    let position_of_header = 19;
    bytes[position_of_header] ^= 1;
    let (result, _) = Archive::new(&bytes).extract();

    assert_eq!(result.unwrap_err().to_string(), "the archive is damaged, or a kind of 7z that is not supported");
}

fn locked(method: Option<Method>, level: u8) -> CompressOptions {
    let mut options = CompressOptions::new(ArchiveFormat::SevenZip);
    options.password = Some(PASSWORD.to_string());
    options.method = method;
    options.level = level;

    options
}

#[test]
fn a_wrong_password_ends_the_job_without_a_trace() {
    let methods = ArchiveFormat::SevenZip.methods().iter().map(|&method| locked(Some(method), 1));
    for options in methods.chain([locked(None, LEVEL_STORE)]) {
        let mut archive = Archive::of_tree(&options);
        archive.options.password = Some("wrong".to_string());
        let (result, progress) = archive.extract();

        assert!(matches!(result, Err(Error::WrongPassword)), "{:?}: {result:?}", options.method);
        assert_eq!(progress.warnings(), Vec::<String>::new(), "{:?}", options.method);
        let files = ["tree/docs/text.txt", "tree/empty.txt"].map(|name| archive.unpacked(name));
        assert!(!files.iter().any(|file| file.exists()), "{:?}", options.method);
    }
}

#[test]
fn a_wrong_password_leaves_no_large_file_behind() {
    let mut archive = Archive::empty();
    let input = archive.work.path().join("large.bin");
    fs::write(&input, vec![0; 9 * MIB]).unwrap();
    rustyzip_core::compress(&[input], &archive.path(), &locked(None, LEVEL_STORE), &Progress::default()).unwrap();
    archive.options.password = Some("wrong".to_string());
    let (result, _) = archive.extract();

    assert!(matches!(result, Err(Error::WrongPassword)), "{result:?}");
    assert_eq!(names_below(&archive.options.output_dir), Vec::<String>::new());
}

#[test]
fn a_missing_password_is_asked_for_before_anything_is_written() {
    let archive = Archive::of_tree(&locked(None, 1));
    let (result, progress) = archive.extract();

    assert!(matches!(result, Err(Error::PasswordRequired)), "{result:?}");
    assert_eq!(progress.warnings(), Vec::<String>::new());
    assert!(!archive.options.output_dir.exists());
}

#[test]
fn damage_is_told_from_a_wrong_password_once_a_file_was_right() {
    let mut archive = Archive::of_tree(&CompressOptions { solid: false, ..locked(None, LEVEL_STORE) });
    archive.options.password = Some(PASSWORD.to_string());
    archive.options.threads = 1;
    let mut bytes = fs::read(archive.path()).unwrap();
    let near_the_end_of_the_data = bytes.len() - 5000;
    bytes[near_the_end_of_the_data] ^= 1;
    fs::write(archive.path(), bytes).unwrap();

    let (result, progress) = archive.extract();
    assert!(matches!(result, Err(Error::Incomplete(1))), "{result:?}");
    assert_eq!(progress.warnings().len(), 1);
}

/// Cancels a job as soon as it has unpacked something, and returns what it says then.
fn cancel_early(archive: &Archive) -> (Result<(), Error>, Progress) {
    let progress = Progress::default();
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            while progress.done() == 0 {
                thread::yield_now();
            }

            progress.cancel();
        });

        rustyzip_core::extract(&archive.path(), &archive.options, &progress)
    });

    (result, progress)
}

/// A small archive with a single file of zeros that is much larger.
fn huge_file() -> Archive {
    const UNITS: usize = 1000;
    let unit = container::packed_unit(&vec![0; 2 * MIB]);
    let packed = [unit.repeat(UNITS), vec![container::END]].concat();
    let entry = Entry { name: "huge.bin".to_string(), size: UNITS * 2 * MIB, checksum: 0, has_stream: true };

    Archive::new(&container::archive_listing(&[&container::lzma2(DICTIONARY)], &packed, &[entry]))
}

#[test]
fn a_job_can_be_cancelled_in_the_middle_of_a_file() {
    let archive = huge_file();
    let (result, progress) = cancel_early(&archive);

    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(progress.warnings(), Vec::<String>::new());
    assert!(progress.done() < progress.total(), "{} of {}", progress.done(), progress.total());
    assert_eq!(names_below(&archive.options.output_dir), Vec::<String>::new());
}

#[test]
fn a_job_with_a_password_can_be_cancelled_too() {
    let mut archive = Archive::empty();
    let input = archive.work.path().join("large.bin");
    fs::write(&input, vec![0; 32 * MIB]).unwrap();
    rustyzip_core::compress(&[input], &archive.path(), &locked(None, LEVEL_STORE), &Progress::default()).unwrap();
    archive.options.password = Some(PASSWORD.to_string());
    let (result, progress) = cancel_early(&archive);

    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(progress.warnings(), Vec::<String>::new());
    assert!(progress.done() < progress.total(), "{} of {}", progress.done(), progress.total());
}

#[test]
fn a_job_needs_a_thread() {
    let mut archive = Archive::of_tree(&CompressOptions::new(ArchiveFormat::SevenZip));
    archive.options.threads = 0;
    let (result, _) = archive.extract();

    assert!(matches!(result, Err(Error::InvalidOption(_))), "{result:?}");
}

#[test]
fn an_archive_with_many_blocks_is_unpacked_by_any_number_of_threads() {
    let files: Vec<File> = (0..200)
        .map(|index| File::new(&format!("folder {}/{index}", index % 7), pseudo_random_bytes(index * 37)))
        .collect();
    let mut archive = Archive::written_by(|writer| {
        for file in &files {
            push_file(writer, ArchiveEntry::new_file(&file.name), &file.data);
        }
    });

    for threads in [1, 3, 64] {
        archive.options.threads = threads;
        archive.options.output_dir = archive.work.path().join(format!("with {threads}"));
        archive.extract_all();
        assert_unpacked(&archive, &files);
    }
}
