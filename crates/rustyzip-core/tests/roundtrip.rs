mod common;

use std::fs;

use rustyzip_core::{ArchiveFormat, CompressOptions, Error, ExtractOptions, Method, OverwriteMode, Progress};
use tempfile::TempDir;

use common::*;

#[test]
fn seven_zip_solid() {
    round_trip(CompressOptions::new(ArchiveFormat::SevenZip));
}

#[test]
fn seven_zip_non_solid_encrypted_names() {
    let mut options = CompressOptions::new(ArchiveFormat::SevenZip);
    options.solid = false;
    options.password = Some(PASSWORD.to_string());
    options.encrypt_names = true;
    round_trip(options);
}

#[test]
fn seven_zip_every_method() {
    for method in ArchiveFormat::SevenZip.methods() {
        let mut options = CompressOptions::new(ArchiveFormat::SevenZip);
        options.method = Some(*method);
        round_trip(options);
    }
}

#[test]
fn zip_every_method() {
    for method in ArchiveFormat::Zip.methods() {
        let mut options = CompressOptions::new(ArchiveFormat::Zip);
        options.method = Some(*method);
        round_trip(options);
    }
}

#[test]
fn zip_encrypted() {
    let mut options = CompressOptions::new(ArchiveFormat::Zip);
    options.password = Some(PASSWORD.to_string());
    round_trip(options);
}

#[test]
fn zip_split_into_volumes() {
    let mut options = CompressOptions::new(ArchiveFormat::Zip);
    options.level = 0;
    options.volume_size = Some(100_000);
    round_trip(options);
}

#[test]
fn seven_zip_split_into_volumes() {
    let mut options = CompressOptions::new(ArchiveFormat::SevenZip);
    options.volume_size = Some(50_000);
    round_trip(options);
}

#[test]
fn an_archive_that_cannot_be_created_is_named() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let archive = work.path().join("no such folder").join("out.7z");
    let options = CompressOptions::new(ArchiveFormat::SevenZip);

    let error = rustyzip_core::compress(&[tree], &archive, &options, &Progress::default()).unwrap_err();
    assert!(error.to_string().starts_with(&format!("{}: ", archive.display())), "{error}");
}

#[test]
fn a_volume_that_cannot_be_created_is_named() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let in_the_way = format!("out.{}.part.002", std::process::id());
    fs::create_dir(work.path().join(in_the_way)).unwrap();
    let archive = work.path().join("out");

    for format in [ArchiveFormat::SevenZip, ArchiveFormat::Zip, ArchiveFormat::TarXz] {
        let options = CompressOptions { volume_size: Some(100_000), ..CompressOptions::new(format) };

        let result = rustyzip_core::compress(std::slice::from_ref(&tree), &archive, &options, &Progress::default());
        let message = result.unwrap_err().to_string();
        assert!(message.starts_with(&format!("{}.002: ", archive.display())), "{message}");
        assert!(!work.path().join("out.001").exists());
    }
}

#[test]
fn tar_formats() {
    let formats = [
        ArchiveFormat::Tar,
        ArchiveFormat::TarGzip,
        ArchiveFormat::TarBzip2,
        ArchiveFormat::TarXz,
        ArchiveFormat::TarZstd,
    ];
    for format in formats {
        round_trip(CompressOptions::new(format));
    }
}

#[test]
fn single_file_formats() {
    let formats = [ArchiveFormat::Gzip, ArchiveFormat::Bzip2, ArchiveFormat::Xz, ArchiveFormat::Zstd];
    for format in formats {
        let work = TempDir::new().unwrap();
        let tree = sample_tree(work.path());
        let input = tree.join("docs/text.txt");
        let archive = work.path().join(format!("text.txt.{}", format.extension()));
        rustyzip_core::compress(
            std::slice::from_ref(&input),
            &archive,
            &CompressOptions::new(format),
            &Progress::default(),
        )
        .unwrap();

        let output = work.path().join("out");
        rustyzip_core::extract(&archive, &ExtractOptions::new(&output), &Progress::default()).unwrap();
        assert_eq!(fs::read(&input).unwrap(), fs::read(output.join("text.txt")).unwrap(), "{format}");
    }
}

#[test]
fn wrong_password_is_reported() {
    for format in [ArchiveFormat::SevenZip, ArchiveFormat::Zip] {
        let work = TempDir::new().unwrap();
        let tree = sample_tree(work.path());
        let archive = work.path().join(format!("locked.{}", format.extension()));
        let mut options = CompressOptions::new(format);
        options.password = Some(PASSWORD.to_string());
        rustyzip_core::compress(&[tree], &archive, &options, &Progress::default()).unwrap();

        let result = rustyzip_core::test(&archive, Some("wrong"), 2, &Progress::default());
        assert!(matches!(result, Err(Error::WrongPassword)), "{format}: {result:?}");
    }
}

#[test]
fn existing_files_follow_overwrite_mode() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let archive = work.path().join("a.zip");
    rustyzip_core::compress(&[tree], &archive, &CompressOptions::new(ArchiveFormat::Zip), &Progress::default())
        .unwrap();
    let output = work.path().join("out");
    let mut options = ExtractOptions::new(&output);
    rustyzip_core::extract(&archive, &options, &Progress::default()).unwrap();

    let again = rustyzip_core::extract(&archive, &options, &Progress::default());
    assert!(matches!(again, Err(Error::AlreadyExists(_))));

    options.overwrite = OverwriteMode::RenameNew;
    rustyzip_core::extract(&archive, &options, &Progress::default()).unwrap();
    assert!(output.join("tree/docs/text (1).txt").exists());
}

#[test]
fn selection_extracts_only_chosen_paths() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let archive = work.path().join("a.7z");
    rustyzip_core::compress(&[tree], &archive, &CompressOptions::new(ArchiveFormat::SevenZip), &Progress::default())
        .unwrap();
    let output = work.path().join("out");
    let mut options = ExtractOptions::new(&output);
    options.selection = vec!["tree/docs/deep".to_string()];
    rustyzip_core::extract(&archive, &options, &Progress::default()).unwrap();

    assert!(output.join("tree/docs/deep/random.bin").exists());
    assert!(!output.join("tree/docs/text.txt").exists());
}

#[test]
fn invalid_method_is_rejected() {
    let mut options = CompressOptions::new(ArchiveFormat::Zip);
    options.method = Some(Method::Ppmd);
    let work = TempDir::new().unwrap();
    let result = rustyzip_core::compress(
        &[work.path().to_path_buf()],
        &work.path().join("x.zip"),
        &options,
        &Progress::default(),
    );
    assert!(matches!(result, Err(Error::InvalidOption(_))));
}

#[test]
fn encrypted_names_need_the_password_to_list() {
    let work = TempDir::new().unwrap();
    let tree = sample_tree(work.path());
    let archive = work.path().join("hidden.7z");
    let mut options = CompressOptions::new(ArchiveFormat::SevenZip);
    options.password = Some(PASSWORD.to_string());
    options.encrypt_names = true;
    rustyzip_core::compress(&[tree], &archive, &options, &Progress::default()).unwrap();

    let listing = rustyzip_core::list(&archive, None, &Progress::default());
    assert!(matches!(listing, Err(Error::PasswordRequired)), "{listing:?}");
}

#[test]
fn archive_cannot_overwrite_its_own_input() {
    let work = TempDir::new().unwrap();
    let input = work.path().join("data.7z");
    fs::write(&input, SAMPLE_TEXT).unwrap();
    let options = CompressOptions::new(ArchiveFormat::SevenZip);

    let result = rustyzip_core::compress(std::slice::from_ref(&input), &input, &options, &Progress::default());
    assert!(matches!(result, Err(Error::InvalidOption(_))), "{result:?}");
    assert_eq!(fs::read_to_string(&input).unwrap(), SAMPLE_TEXT);
}

#[test]
fn codec_reports_what_really_runs() {
    let mut zstd_tar = CompressOptions::new(ArchiveFormat::TarZstd);
    zstd_tar.level = 0;
    assert_eq!(zstd_tar.codec(), Some(Method::Zstd));
    assert_eq!(zstd_tar.codec_level(), Some(1));
    zstd_tar.level = 9;
    assert_eq!(zstd_tar.codec_level(), Some(22));

    let mut seven_zip = CompressOptions::new(ArchiveFormat::SevenZip);
    seven_zip.level = 0;
    assert_eq!(seven_zip.codec(), None);
    assert_eq!(seven_zip.effective_dictionary_size(), None);

    assert_eq!(CompressOptions::new(ArchiveFormat::Tar).codec(), None);
    assert_eq!(CompressOptions::new(ArchiveFormat::Zip).codec_level(), Some(10));
}

#[test]
fn progress_reports_the_archive_size_and_ratio() {
    for format in ArchiveFormat::ALL {
        let work = TempDir::new().unwrap();
        let tree = sample_tree(work.path());
        let input = if format.is_single_file() { tree.join("docs/text.txt") } else { tree };
        let archive = work.path().join(format!("out.{}", format.extension()));
        let progress = Progress::default();
        rustyzip_core::compress(&[input], &archive, &CompressOptions::new(format), &progress).unwrap();

        let size = fs::metadata(&archive).unwrap().len();
        assert_eq!(progress.written(), size, "{format}");
        let expected = size as f64 / progress.total() as f64;
        let ratio = progress.packed_fraction().unwrap();
        assert!((ratio - expected).abs() < 0.02, "{format}: {ratio} is not {expected}");
    }
}
