//! Tests with tighter limits than a computer has.

#[path = "../../../tests/container/mod.rs"]
mod container;

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc;

use lzma_rust2::filter::bcj::BcjWriter;
use lzma_rust2::filter::delta::DeltaWriter;
use tempfile::TempDir;

use super::block_data::BlockData;
use super::decoding::Decoders;
use super::job::UNITS_AHEAD_PER_THREAD;
use super::*;
use crate::options::ExtractOptions;
use crate::output::{EntryHandler, EntryMeta, OutputTree};
use crate::sevenzip::encryption::ArchiveKey;
use crate::thread_pool::build_pool;
use container::File;

const KIB: usize = 1 << 10;
/// A decoder hands over its data in pieces that do not end where this unit does.
const UNIT: usize = 300 * KIB;
/// More than what is unpacked without the help of other threads.
const MANY_UNITS: usize = 24;
const DICTIONARY: u8 = 24;
const LIMITS: Limits = Limits { threads: 4, memory: 1 << 30, smallest_unit: UNIT as u64 };

/// Random bytes, so that no part can stand in for another.
fn distinct_bytes(len: usize) -> Vec<u8> {
    let random = |number: u64| {
        let mixed = number.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mixed = (mixed ^ mixed >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);

        mixed ^ mixed >> 31
    };

    (1..).flat_map(|number| random(number).to_le_bytes()).take(len).collect()
}

fn lines(len: usize) -> Vec<u8> {
    (0..).flat_map(|number| format!("this is line {number}\n").into_bytes()).take(len).collect()
}

fn joined(files: &[File]) -> Vec<u8> {
    files.iter().flat_map(|file| file.data.clone()).collect()
}

/// An LZMA2 stream that starts over every [`UNIT`] bytes.
fn stored_units(data: &[u8]) -> Vec<u8> {
    container::stored_units(&data.chunks(UNIT).collect::<Vec<_>>())
}

fn stored_archive(files: &[File]) -> Vec<u8> {
    container::archive(&[&container::lzma2(DICTIONARY)], &stored_units(&joined(files)), files)
}

struct Extraction {
    work: TempDir,
    progress: Progress,
    result: Result<()>,
}

impl Extraction {
    fn run(archive: &[u8], limits: Limits, selection: &[&str]) -> Self {
        let selection = selection.iter().map(|path| path.to_string()).collect();

        Self::with_options(archive, limits, |options| options.selection = selection)
    }

    fn with_password(archive: &[u8], password: &str) -> Self {
        Self::with_options(archive, LIMITS, |options| options.password = Some(password.to_string()))
    }

    fn with_options(archive: &[u8], limits: Limits, set: impl FnOnce(&mut ExtractOptions)) -> Self {
        let work = TempDir::new().unwrap();
        let path = work.path().join("archive.7z");
        fs::write(&path, archive).unwrap();
        let mut options = ExtractOptions::new(work.path().join("out"));
        set(&mut options);
        let progress = Progress::default();
        let result = extract_within(&path, &options, limits, &progress);

        Self { work, progress, result }
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.work.path().join("out").join(name)).unwrap()
    }

    fn assert_unpacked(&self, files: &[File]) {
        for file in files {
            assert!(self.read(&file.name) == file.data, "{} is different", file.name);
        }
    }

    fn assert_all_right(&self) {
        assert!(self.result.is_ok(), "{:?}", self.result);
        assert_eq!(self.progress.warnings(), Vec::<String>::new());
        assert_eq!(self.progress.done(), self.progress.total());
    }
}

fn extract_within(path: &Path, options: &ExtractOptions, limits: Limits, progress: &Progress) -> Result<()> {
    let tree = OutputTree::new(options);
    let password = password_of(options.password.as_deref());
    let contents = Contents::read(ArchiveSource::open(path, progress)?, password, &tree)?;

    Job::new(&contents, &tree, limits).run()
}

/// Files of all kinds in `MANY_UNITS` units: some end within a unit, some on its last byte.
fn files_across_units() -> Vec<File> {
    split_into_files(&distinct_bytes(MANY_UNITS * UNIT))
}

fn split_into_files(data: &[u8]) -> Vec<File> {
    let borders = [0, 100, UNIT, UNIT, 4 * UNIT + 5, 4 * UNIT + 6, 9 * UNIT, 20 * UNIT - 1, MANY_UNITS * UNIT];

    borders
        .windows(2)
        .enumerate()
        .map(|(index, ends)| File::new(&format!("folder/{index}.bin"), &data[ends[0]..ends[1]]))
        .collect()
}

#[test]
fn files_may_span_units_and_end_with_them() {
    let files = files_across_units();
    let extraction = Extraction::run(&stored_archive(&files), LIMITS, &[]);

    extraction.assert_all_right();
    extraction.assert_unpacked(&files);
    assert_eq!(extraction.progress.total(), (MANY_UNITS * UNIT) as u64);
}

#[test]
fn little_memory_is_enough() {
    let files = files_across_units();
    let extraction = Extraction::run(&stored_archive(&files), Limits { memory: 1, ..LIMITS }, &[]);

    extraction.assert_all_right();
    extraction.assert_unpacked(&files);
}

#[test]
fn one_thread_is_enough() {
    let files = files_across_units();
    let extraction = Extraction::run(&stored_archive(&files), Limits { threads: 1, ..LIMITS }, &[]);

    extraction.assert_all_right();
    extraction.assert_unpacked(&files);
}

#[test]
fn selected_files_come_out_of_the_middle() {
    let files = files_across_units();
    let selected = [files[3].clone(), files[6].clone()];
    let names = [selected[0].name.as_str(), selected[1].name.as_str()];
    let extraction = Extraction::run(&stored_archive(&files), LIMITS, &names);

    extraction.assert_all_right();
    extraction.assert_unpacked(&selected);
    assert!(!extraction.work.path().join("out").join(&files[4].name).exists());
    assert_eq!(extraction.progress.total(), (20 * UNIT - 1) as u64);
}

/// Three packed units with files in each of them, and one that begins in the first unit and ends
/// in the second.
fn packed_units() -> (Vec<File>, Vec<Vec<u8>>) {
    let data = lines(3 * UNIT);
    let part = |from: usize, to: usize| data[from * KIB..to * KIB].to_vec();
    let files = vec![
        File::new("first", part(0, 200)),
        File::new("across", part(200, 400)),
        File::new("second", part(400, 600)),
        File::new("third", part(600, 900)),
    ];

    (files, data.chunks(UNIT).map(container::packed_unit).collect())
}

fn archive_of_units(units: &[Vec<u8>], files: &[File]) -> Vec<u8> {
    let stream = [units.concat(), vec![container::END]].concat();

    container::archive(&[&container::lzma2(DICTIONARY)], &stream, files)
}

#[test]
fn a_damaged_unit_only_costs_its_own_files() {
    let (files, mut units) = packed_units();

    for byte in &mut units[1][20..40] {
        *byte ^= 0xFF;
    }

    let extraction = Extraction::run(&archive_of_units(&units, &files), LIMITS, &[]);
    let warnings = extraction.progress.warnings();

    assert!(extraction.result.is_ok(), "{:?}", extraction.result);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].starts_with("across: ") && warnings[1].starts_with("second: "), "{warnings:?}");
    assert_eq!(extraction.progress.failed(), 2);
    assert_eq!(extraction.progress.done(), extraction.progress.total());
    extraction.assert_unpacked(&[files[0].clone(), files[3].clone()]);
}

#[test]
fn everything_after_a_damaged_header_is_lost() {
    const INVALID_HEADER: u8 = 0x03;
    let (files, mut units) = packed_units();
    units[1][0] = INVALID_HEADER;
    let extraction = Extraction::run(&archive_of_units(&units, &files), LIMITS, &[]);

    assert!(extraction.result.is_ok(), "{:?}", extraction.result);
    assert_eq!(
        extraction.progress.warnings(),
        [
            "across: its data in the archive is damaged",
            "second: something before it in the archive could not be unpacked",
            "third: something before it in the archive could not be unpacked",
        ]
    );
    extraction.assert_unpacked(&files[..1]);
}

#[test]
fn units_can_be_found_late() {
    let files = files_across_units();
    let work = TempDir::new().unwrap();
    let path = work.path().join("archive.7z");
    fs::write(&path, stored_archive(&files)).unwrap();
    let progress = Progress::default();
    let options = ExtractOptions::new(work.path());
    let tree = OutputTree::new(&options);
    let contents = Contents::read(ArchiveSource::open(&path, &progress).unwrap(), Password::empty(), &tree).unwrap();
    let job = Job::new(&contents, &tree, LIMITS);
    let plan = &contents.plan_blocks(&LIMITS)[0];

    let mut data = Vec::new();
    build_pool(LIMITS.threads).unwrap().in_place_scope(|pool| {
        let (sender, found) = mpsc::channel();
        let mut decoders = Decoders { job: &job, pool, source: contents.source.clone() };
        let mut block = BlockData::new(plan, &mut decoders, found);
        (&mut block).take(5 * UNIT as u64 + 1).read_to_end(&mut data).unwrap();
        assert_eq!(units_ahead(&job), 0);

        for unit in plan.wanted_units(contents.source.clone(), LIMITS.smallest_unit).unwrap() {
            sender.send(unit).unwrap();
        }

        (&mut block).take(UNIT as u64).read_to_end(&mut data).unwrap();
        assert!(units_ahead(&job) > 0);

        let all_but_the_last_byte = plan.size - 1 - data.len() as u64;
        (&mut block).take(all_but_the_last_byte).read_to_end(&mut data).unwrap();
        assert_eq!(units_ahead(&job), 1);

        block.take(1).read_to_end(&mut data).unwrap();
    });

    assert!(data == joined(&files));
}

/// Looks how much of the job counts as done when a file is about to be written.
struct Witness<'p>(&'p Progress);

impl EntryHandler for Witness<'_> {
    fn wants(&self, _: &str) -> bool {
        true
    }

    fn writes_files(&self) -> bool {
        true
    }

    fn file(&self, _: &EntryMeta, _: &mut dyn Read) -> Result<()> {
        Ok(())
    }

    fn small_file(&self, entry: &EntryMeta, data: &[u8]) -> Result<()> {
        let left = self.0.total() - self.0.done();
        assert!(left >= data.len() as u64, "{} counts before it is written", entry.path);

        Ok(())
    }

    fn directory(&self, _: &EntryMeta) -> Result<()> {
        Ok(())
    }

    fn hard_link(&self, _: &EntryMeta, _: &str) -> Result<()> {
        Ok(())
    }
}

#[test]
fn a_small_file_counts_once_it_is_written() {
    let work = TempDir::new().unwrap();
    let path = work.path().join("archive.7z");
    fs::write(&path, stored_archive(&files_across_units())).unwrap();
    let progress = Progress::default();
    let handler = Witness(&progress);
    let source = ArchiveSource::open(&path, &progress).unwrap();
    let contents = Contents::read(source, Password::empty(), &handler).unwrap();

    Job::new(&contents, &handler, LIMITS).run().unwrap();

    assert_eq!(progress.done(), progress.total());
}

/// How many units were started before their turn and are not used up yet.
fn units_ahead(job: &Job) -> u64 {
    let limit = UNITS_AHEAD_PER_THREAD * LIMITS.threads as u64;
    let free = (1..=limit).rev().find(|&turns| job.units_ahead.try_reserve(turns).is_some());

    limit - free.unwrap_or(0)
}

/// Calls with targets before and after them, and gaps between them that are always different.
fn x86_calls(len: usize) -> Vec<u8> {
    const CALL: u8 = 0xE8;
    let call = |number: u32| {
        let target = number.wrapping_mul(0x9E37_79B1).cast_signed() >> 7;
        let gap = number as usize % 7;

        [&[CALL], &target.to_le_bytes()[..], &vec![0x90; gap]].concat()
    };

    (0..).flat_map(call).take(len).collect()
}

fn arm64_calls(len: usize) -> Vec<u8> {
    const CALL: u32 = 0x9400_0000;

    (0..).flat_map(|number: u32| (CALL | number.wrapping_mul(0x9E37_79B1) >> 6).to_le_bytes()).take(len).collect()
}

/// Files under each kind of filter, with the archive that holds them.
fn filtered_archives() -> [(Vec<File>, Vec<u8>); 3] {
    let len = MANY_UNITS * UNIT;
    let archive = |filter: &[u8], data: &[u8], filtered: &[u8]| {
        let files = split_into_files(data);
        let methods = [&container::lzma2(DICTIONARY), filter];
        let archive = container::archive(&methods, &stored_units(filtered), &files);

        (files, archive)
    };

    let x86 = x86_calls(len);
    let mut x86_filter = BcjWriter::new_x86(Vec::new(), 0);
    x86_filter.write_all(&x86).unwrap();
    let arm64 = arm64_calls(len);
    let mut arm64_filter = BcjWriter::new_arm64(Vec::new(), 0);
    arm64_filter.write_all(&arm64).unwrap();
    let sound = distinct_bytes(len);
    let mut delta_filter = DeltaWriter::new(Vec::new(), 4);
    delta_filter.write_all(&sound).unwrap();

    [
        archive(container::X86_FILTER, &x86, &x86_filter.finish().unwrap()),
        archive(container::ARM64_FILTER, &arm64, &arm64_filter.finish().unwrap()),
        archive(container::DELTA_FILTER, &sound, &delta_filter.into_inner()),
    ]
}

#[test]
fn filters_are_undone_across_units() {
    for (files, archive) in filtered_archives() {
        let extraction = Extraction::run(&archive, LIMITS, &[]);

        extraction.assert_all_right();
        extraction.assert_unpacked(&files);
    }
}

#[test]
fn a_filter_does_not_keep_single_files_from_being_unpacked() {
    for (files, archive) in filtered_archives() {
        let extraction = Extraction::run(&archive, LIMITS, &[&files[4].name]);

        extraction.assert_all_right();
        extraction.assert_unpacked(&files[4..5]);
    }
}

#[test]
fn nothing_can_be_made_of_what_follows_damage_under_a_filter() {
    const INVALID_HEADER: u8 = 0x03;
    let (files, mut units) = packed_units();
    units[1][0] = INVALID_HEADER;
    let stream = [units.concat(), vec![container::END]].concat();
    let archive = container::archive(&[&container::lzma2(DICTIONARY), container::X86_FILTER], &stream, &files);
    let extraction = Extraction::run(&archive, LIMITS, &[]);

    assert!(extraction.result.is_ok(), "{:?}", extraction.result);
    assert_eq!(extraction.progress.failed(), 3);
    assert_eq!(extraction.progress.done(), extraction.progress.total());
    extraction.assert_unpacked(&files[..1]);
}

#[test]
fn large_blocks_are_divided_with_and_without_a_filter() {
    let archives = filtered_archives().map(|(_, archive)| archive);

    let plain = stored_archive(&files_across_units());
    for archive in archives.iter().chain([&plain]) {
        let work = TempDir::new().unwrap();
        let path = work.path().join("archive.7z");
        fs::write(&path, archive).unwrap();
        let progress = Progress::default();
        let options = ExtractOptions::new(work.path());
        let source = ArchiveSource::open(&path, &progress).unwrap();
        let contents = Contents::read(source, Password::empty(), &OutputTree::new(&options)).unwrap();

        assert!(contents.plan_blocks(&LIMITS)[0].is_divided);
        assert!(!contents.plan_blocks(&Limits { threads: 1, ..LIMITS })[0].is_divided);
    }
}

#[test]
fn every_filter_for_programs_is_undone() {
    type NewWriter = fn(Vec<u8>, usize) -> BcjWriter<Vec<u8>>;
    let data = distinct_bytes(UNIT);
    let filters: [(&[u8], NewWriter); 8] = [
        (container::X86_FILTER, BcjWriter::new_x86),
        (container::ARM_FILTER, BcjWriter::new_arm),
        (container::ARM_THUMB_FILTER, BcjWriter::new_arm_thumb),
        (container::ARM64_FILTER, BcjWriter::new_arm64),
        (container::IA64_FILTER, BcjWriter::new_ia64),
        (container::POWER_PC_FILTER, BcjWriter::new_ppc),
        (container::RISC_V_FILTER, BcjWriter::new_riscv),
        (container::SPARC_FILTER, BcjWriter::new_sparc),
    ];

    for (filter, writer) in filters {
        let mut writer = writer(Vec::new(), 0);
        writer.write_all(&data).unwrap();
        let filtered = writer.finish().unwrap();
        assert!(filtered != data, "{filter:?} changes nothing");

        let files = [File::new("program", data.clone())];
        let archive = container::archive(&[&container::lzma2(DICTIONARY), filter], &stored_units(&filtered), &files);
        let extraction = Extraction::run(&archive, LIMITS, &[]);
        extraction.assert_all_right();
        extraction.assert_unpacked(&files);
    }
}

const PASSWORD: &str = "correct horse";

/// Files in many units, all of them encrypted as a single stream.
fn encrypted_archive(files: &[File]) -> Vec<u8> {
    let mut encryptor = ArchiveKey::new(PASSWORD).unwrap().encryptor().unwrap();
    let packed = encryptor.encrypt(&stored_units(&joined(files)));
    let (end, coder) = encryptor.finish();
    let methods = [&container::encryption(&coder.properties)[..], &container::lzma2(DICTIONARY)];

    container::archive(&methods, &[packed, end].concat(), files)
}

#[test]
fn encrypted_units_are_unpacked_side_by_side() {
    let files = files_across_units();
    let archive = encrypted_archive(&files);
    let work = TempDir::new().unwrap();
    let path = work.path().join("archive.7z");
    fs::write(&path, &archive).unwrap();
    let progress = Progress::default();
    let source = ArchiveSource::open(&path, &progress).unwrap();
    let options = ExtractOptions::new(work.path());
    let contents = Contents::read(source, Password::from(PASSWORD), &OutputTree::new(&options)).unwrap();
    let plan = &contents.plan_blocks(&LIMITS)[0];

    assert_eq!(plan.wanted_units(contents.source.clone(), LIMITS.smallest_unit).unwrap().count(), MANY_UNITS);

    let extraction = Extraction::with_password(&archive, PASSWORD);
    extraction.assert_all_right();
    extraction.assert_unpacked(&files);
}

#[test]
fn the_wrong_password_is_blamed() {
    let archive = encrypted_archive(&files_across_units());

    assert!(matches!(Extraction::with_password(&archive, "battery staple").result, Err(Error::WrongPassword)));
    assert!(matches!(Extraction::run(&archive, LIMITS, &[]).result, Err(Error::PasswordRequired)));
}
