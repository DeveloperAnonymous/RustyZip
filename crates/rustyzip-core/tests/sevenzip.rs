mod common;

use std::f64::consts::TAU;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, SystemTime};

use rustyzip_core::{
    ArchiveFormat, CompressOptions, Error, LEVEL_FASTEST, LEVEL_NORMAL, LEVEL_STORE, LEVEL_ULTRA, Method, Progress,
};
use tempfile::TempDir;

use common::*;

const LEVELS: [u8; 4] = [LEVEL_STORE, LEVEL_FASTEST, LEVEL_NORMAL, LEVEL_ULTRA];

fn seven_zip(method: Method, level: u8) -> CompressOptions {
    let mut options = CompressOptions::new(ArchiveFormat::SevenZip);
    options.method = Some(method);
    options.level = level;

    options
}

/// Text and noise by turns, with parts that come back from far away.
fn mixed_data(size: usize) -> Vec<u8> {
    let noise = pseudo_random_bytes(200_000);
    let text = SAMPLE_TEXT.repeat(3_000);
    let mut data = Vec::with_capacity(size);
    let mut number = 0u32;

    while data.len() < size {
        data.extend_from_slice(&noise);
        data.extend_from_slice(text.as_bytes());
        data.extend((0..20_000).flat_map(|step| (number + step * step).to_le_bytes()));
        number += 1;
    }

    data.truncate(size);

    data
}

#[test]
fn one_thread_packs_more_than_its_dictionary() {
    let work = TempDir::new().unwrap();
    fs::write(work.path().join("mixed.bin"), mixed_data(3 << 20)).unwrap();

    for method in [Method::Lzma2, Method::Lzma] {
        for level in LEVELS {
            let mut options = seven_zip(method, level);
            options.threads = 1;
            options.dictionary_size = (level > LEVEL_STORE).then_some(64 << 10);

            assert_survives(work.path(), &options);
        }
    }
}

#[test]
fn files_of_all_sizes_survive() {
    let work = TempDir::new().unwrap();
    let data = mixed_data(9 << 20);

    for number in 0..300 {
        fs::write(work.path().join(format!("small {number}.txt")), &data[..number * 7]).unwrap();
    }

    for size in [(4 << 20) - 1, 4 << 20, (4 << 20) + 1, data.len()] {
        fs::write(work.path().join(format!("large {size}.bin")), &data[..size]).unwrap();
    }

    for method in [Method::Copy, Method::Lzma2, Method::Zstd] {
        for solid in [true, false] {
            let options = CompressOptions { solid, ..seven_zip(method, LEVEL_FASTEST) };

            assert_survives(work.path(), &options);
        }
    }
}

#[test]
fn every_method_works() {
    let work = TempDir::new().unwrap();
    sample_tree(work.path());

    for method in ArchiveFormat::SevenZip.methods() {
        for level in LEVELS {
            assert_survives(work.path(), &seven_zip(*method, level));
        }
    }
}

#[test]
fn every_level_works() {
    let work = TempDir::new().unwrap();
    sample_tree(work.path());

    for level in LEVEL_STORE..=LEVEL_ULTRA {
        assert_survives(work.path(), &seven_zip(Method::Lzma2, level));
    }
}

/// This test is itself a program of the kind that the filters are for.
fn write_program(folder: &Path) {
    let program = fs::File::open(std::env::current_exe().unwrap()).unwrap();
    let mut start = Vec::new();
    program.take(2 << 20).read_to_end(&mut start).unwrap();
    fs::write(folder.join("program.exe"), &start).unwrap();
    fs::write(folder.join("a part of it.dll"), &start[..start.len() / 2]).unwrap();
}

/// Two channels of 16 bits.
fn write_sound(path: &Path) {
    const HEADER: [u8; 44] =
        *b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xAC\0\0\x10\xB1\x02\0\x04\0\x10\0data\0\0\0\0";

    let sample = |moment: u32, tone: f64| ((f64::from(moment) * tone / 44_100.0 * TAU).sin() * 12_000.0) as i16;
    let moments = (0..200_000).flat_map(|moment| [sample(moment, 441.7), sample(moment, 653.3)]);
    let sound: Vec<u8> = HEADER.into_iter().chain(moments.flat_map(i16::to_le_bytes)).collect();
    fs::write(path, sound).unwrap();
}

#[test]
fn programs_and_sounds_survive_their_filters() {
    let work = TempDir::new().unwrap();
    write_program(work.path());
    write_sound(&work.path().join("sound.wav"));
    fs::write(work.path().join("text.txt"), SAMPLE_TEXT).unwrap();

    for level in LEVELS {
        for password in [None, Some(PASSWORD.to_string())] {
            assert_survives(work.path(), &CompressOptions { password, ..seven_zip(Method::Lzma2, level) });
        }
    }
}

#[test]
fn sounds_are_recognized() {
    let work = TempDir::new().unwrap();
    let packed_size = |name: &str| {
        let sound = work.path().join(name);
        write_sound(&sound);
        let archive = work.path().join(format!("{name}.7z"));
        rustyzip_core::compress(&[sound], &archive, &seven_zip(Method::Lzma2, LEVEL_NORMAL), &Progress::default())
            .unwrap();

        fs::metadata(archive).unwrap().len()
    };

    assert!(packed_size("sound.wav") < packed_size("sound.dat") * 9 / 10);
}

#[test]
fn nothing_but_empty_files_and_folders_survives() {
    let work = TempDir::new().unwrap();
    fs::create_dir_all(work.path().join("folder/in a folder")).unwrap();
    fs::write(work.path().join("folder/empty.txt"), "").unwrap();
    fs::write(work.path().join("also empty.exe"), "").unwrap();

    for method in ArchiveFormat::SevenZip.methods() {
        assert_survives(work.path(), &seven_zip(*method, LEVEL_NORMAL));
    }
}

#[test]
fn names_and_times_are_kept() {
    let work = TempDir::new().unwrap();
    let file = work.path().join("Déjà vu – 日本語 🎉.txt");
    let modified = SystemTime::UNIX_EPOCH + Duration::new(1_234_567_890, 123_456_700);
    fs::write(&file, SAMPLE_TEXT).unwrap();
    fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
    let archive = work.path().join("out.7z");
    rustyzip_core::compress(&[file], &archive, &seven_zip(Method::Lzma2, LEVEL_NORMAL), &Progress::default()).unwrap();

    let listing = rustyzip_core::list(&archive, None, &Progress::default()).unwrap();
    assert_eq!(listing.len(), 1);
    assert_eq!(listing[0].path, "Déjà vu – 日本語 🎉.txt");
    assert_eq!(listing[0].modified, Some(modified));
}

#[cfg(windows)]
#[test]
fn locked_files_are_left_out_with_a_warning() {
    use std::os::windows::fs::OpenOptionsExt;

    const NOBODY_ELSE: u32 = 0;

    let work = TempDir::new().unwrap();
    let locked = work.path().join("locked.exe");
    write_program(work.path());
    fs::write(&locked, pseudo_random_bytes(RANDOM_LEN)).unwrap();
    let _lock = fs::File::options().read(true).share_mode(NOBODY_ELSE).open(&locked).unwrap();

    for method in ArchiveFormat::SevenZip.methods() {
        for inputs in [vec![locked.clone(), work.path().join("program.exe")], vec![locked.clone()]] {
            let archive = work.path().join("out.7z");
            let progress = Progress::default();
            rustyzip_core::compress(&inputs, &archive, &seven_zip(*method, LEVEL_NORMAL), &progress).unwrap();

            assert!(progress.warnings()[0].contains("locked.exe"), "{:?}", progress.warnings());
            let listing = rustyzip_core::list(&archive, None, &Progress::default()).unwrap();
            assert_eq!(listing.len(), inputs.len() - 1);
            rustyzip_core::test(&archive, None, 4, &Progress::default()).unwrap();
        }
    }
}

#[test]
fn cancelled_jobs_leave_nothing_behind() {
    let work = TempDir::new().unwrap();
    let input = work.path().join("mixed.bin");
    fs::write(&input, mixed_data(20 << 20)).unwrap();

    for method in [Method::Lzma2, Method::Lzma] {
        let progress = Progress::default();
        let archive = work.path().join("out.7z");
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                while progress.done() == 0 {
                    std::thread::yield_now();
                }

                progress.cancel();
            });

            rustyzip_core::compress(std::slice::from_ref(&input), &archive, &seven_zip(method, LEVEL_ULTRA), &progress)
        });

        assert!(matches!(result, Err(Error::Cancelled)), "{method}: {result:?}");
        assert_eq!(fs::read_dir(work.path()).unwrap().count(), 1, "{method}");
    }
}

#[test]
fn damaged_archives_are_noticed() -> io::Result<()> {
    let work = TempDir::new()?;
    let input = work.path().join("mixed.bin");
    fs::write(&input, mixed_data(1 << 20))?;

    for method in ArchiveFormat::SevenZip.methods() {
        let archive = work.path().join("out.7z");
        rustyzip_core::compress(
            std::slice::from_ref(&input),
            &archive,
            &seven_zip(*method, LEVEL_NORMAL),
            &Progress::default(),
        )
        .unwrap();
        let mut bytes = fs::read(&archive)?;
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xFF;
        fs::write(&archive, bytes)?;

        assert!(rustyzip_core::test(&archive, None, 4, &Progress::default()).is_err(), "{method}");
    }

    Ok(())
}

/// Sentences that hardly repeat, though words do.
fn prose(size: usize, seed: u64) -> String {
    const MULTIPLIER: u64 = 6_364_136_223_846_793_005;
    const WORDS: [&str; 16] = [
        "archive", "of", "the", "window", "smaller", "and", "every", "folder", "with", "a", "letter", "that", "comes",
        "back", "from", "nowhere",
    ];

    let mut state = (seed + 1).wrapping_mul(MULTIPLIER);

    let mut text = String::new();
    while text.len() < size {
        state = state.wrapping_mul(MULTIPLIER).wrapping_add(1);
        text.push_str(WORDS[(state >> 60) as usize]);
        text.push(if state >> 40 & 15 == 0 { '\n' } else { ' ' });
    }

    text.truncate(size);

    text
}

/// Writes `count` files with the same extension, and gives the size of their archive with PPMd at
/// hand and without it.
fn sizes_with_and_without_ppmd(folder: &Path, texts: impl Iterator<Item = String>) -> (u64, u64) {
    for (number, text) in texts.enumerate() {
        fs::write(folder.join(format!("{number}.txt")), text).unwrap();
    }

    let options = seven_zip(Method::Lzma2, LEVEL_ULTRA);
    let without_ppmd = CompressOptions { dictionary_size: Some(64 << 20), ..options.clone() };

    (packed_size(folder, &options), packed_size(folder, &without_ppmd))
}

#[test]
fn text_is_packed_with_ppmd_where_that_is_smaller() {
    let (prose_folder, copies_folder) = (TempDir::new().unwrap(), TempDir::new().unwrap());

    let (size, size_without) = sizes_with_and_without_ppmd(prose_folder.path(), (0..4).map(|seed| prose(70_000, seed)));
    assert!(size * 100 < size_without * 95, "{size} is not much smaller than {size_without}");

    let (size, size_without) = sizes_with_and_without_ppmd(copies_folder.path(), (0..20).map(|_| prose(20_000, 0)));
    assert!(size <= size_without, "{size} is larger than {size_without}");
}

#[test]
fn texts_and_other_files_survive_together() {
    let work = TempDir::new().unwrap();
    let data = mixed_data(300_000);

    for (number, seed) in (0..5).enumerate() {
        fs::write(work.path().join(format!("{number}.prose")), prose(60_000 + number, seed)).unwrap();
        fs::write(work.path().join(format!("{number}.copy")), prose(60_000, 9)).unwrap();
        fs::write(work.path().join(format!("{number}.bin")), &data[number..]).unwrap();
    }

    fs::write(work.path().join("empty.prose"), "").unwrap();
    fs::write(work.path().join("small.note"), "a few words").unwrap();

    for password in [None, Some(PASSWORD.to_string())] {
        for threads in [1, 16] {
            let options =
                CompressOptions { threads, password: password.clone(), ..seven_zip(Method::Lzma2, LEVEL_ULTRA) };

            assert_survives(work.path(), &options);
        }
    }
}

#[test]
fn texts_count_once_however_often_they_are_packed() {
    let (work, output) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let options = seven_zip(Method::Lzma2, LEVEL_ULTRA);

    for (name, data) in
        [("text.txt", prose(70_000, 1).into_bytes()), ("empty.txt", Vec::new()), ("other.bin", mixed_data(100_000))]
    {
        fs::write(work.path().join(name), data).unwrap();
        let progress = Progress::default();
        let archive = output.path().join("out.7z");
        rustyzip_core::compress(&[work.path().to_path_buf()], &archive, &options, &progress).unwrap();

        assert_eq!(progress.done(), progress.total(), "with {name}");
    }
}

fn packed_size(folder: &Path, options: &CompressOptions) -> u64 {
    let work = TempDir::new().unwrap();
    let archive = work.path().join("out.7z");
    rustyzip_core::compress(&[folder.to_path_buf()], &archive, options, &Progress::default()).unwrap();

    fs::metadata(archive).unwrap().len()
}
