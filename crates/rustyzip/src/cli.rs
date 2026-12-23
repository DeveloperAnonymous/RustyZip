use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use rustyzip_core::ArchiveFormat;

use crate::batch::BatchKind;

const COMPRESS: &str = "compress";
const ADD_TO: &str = "add-to";
const EXTRACT: &str = "extract";
const EXTRACT_HERE: &str = "extract-here";
const EXTRACT_TO: &str = "extract-to";
const TEST: &str = "test";
const LIST_FLAG: &str = "--list";
const OPEN: &str = "opening";
const ADD_TO_FORMATS: [ArchiveFormat; 2] = [ArchiveFormat::SevenZip, ArchiveFormat::Zip];

pub enum Launch {
    Browse(Option<PathBuf>),
    Extract(PathBuf),
    Compress(Vec<PathBuf>),
    AddTo(ArchiveFormat, Vec<PathBuf>),
    Batch(BatchKind, Vec<PathBuf>),
}

impl Launch {
    pub fn parse(arguments: Vec<OsString>) -> Result<Self, String> {
        let Some(first) = arguments.first().cloned() else {
            return Ok(Launch::Browse(None));
        };

        if first == LIST_FLAG {
            return read_one_path(arguments, OPEN).map(|path| Launch::Browse(Some(path)));
        }

        let rest = arguments[1..].to_vec();

        match first.to_str() {
            Some(COMPRESS) => Ok(Launch::Compress(read_paths(rest, COMPRESS)?)),
            Some(ADD_TO) => parse_add_to(rest),
            Some(EXTRACT) => read_one_path(rest, EXTRACT).map(Launch::Extract),
            Some(EXTRACT_HERE) => Ok(Launch::Batch(BatchKind::ExtractHere, read_paths(rest, EXTRACT_HERE)?)),
            Some(EXTRACT_TO) => Ok(Launch::Batch(BatchKind::ExtractTo, read_paths(rest, EXTRACT_TO)?)),
            Some(TEST) => Ok(Launch::Batch(BatchKind::Test, read_paths(rest, TEST)?)),
            _ if rest.is_empty() => Ok(Launch::Browse(Some(PathBuf::from(first)))),
            _ => Err("only one archive or folder can be opened at a time".to_string()),
        }
    }

    pub fn is_quick(&self) -> bool {
        !matches!(self, Launch::Browse(_) | Launch::Extract(_))
    }
}

fn parse_add_to(arguments: Vec<OsString>) -> Result<Launch, String> {
    let mut rest = arguments.into_iter();
    let wanted = rest.next().ok_or_else(|| format!("{ADD_TO} needs a format: 7z or zip"))?;
    let format = ADD_TO_FORMATS.into_iter().find(|format| wanted.to_str() == Some(format.extension()));
    let format = format.ok_or_else(|| format!("{ADD_TO} cannot make a {} archive", wanted.to_string_lossy()))?;

    Ok(Launch::AddTo(format, read_paths(rest.collect(), ADD_TO)?))
}

fn read_one_path(arguments: Vec<OsString>, mode: &str) -> Result<PathBuf, String> {
    match &read_paths(arguments, mode)?[..] {
        [single] => Ok(single.clone()),
        _ => Err(format!("{mode} needs exactly one archive")),
    }
}

fn read_paths(arguments: Vec<OsString>, mode: &str) -> Result<Vec<PathBuf>, String> {
    let paths = match &arguments[..] {
        [flag, list] if flag == LIST_FLAG => read_list(Path::new(list))?,
        [flag, ..] if flag == LIST_FLAG => return Err(format!("{LIST_FLAG} needs exactly one file")),
        _ => arguments.into_iter().map(PathBuf::from).collect(),
    };
    if paths.is_empty() {
        return Err(format!("{mode} needs at least one file or folder"));
    }

    Ok(paths)
}

fn read_list(list: &Path) -> Result<Vec<PathBuf>, String> {
    let text = fs::read_to_string(list).map_err(|error| format!("cannot read {}: {error}", list.display()))?;
    fs::remove_file(list).map_err(|error| format!("cannot delete {}: {error}", list.display()))?;

    Ok(text.lines().map(PathBuf::from).collect())
}
