use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::format::{ArchiveFormat, Method, StreamCodec};
use crate::levels::{bzip2_level, deflate_level, lzma_dictionary_size, zstd_level};
use crate::lzma2;
use crate::sevenzip::suits_ppmd;
use crate::size::format_round_size;

pub const LEVEL_STORE: u8 = 0;
pub const LEVEL_FASTEST: u8 = 1;
pub const LEVEL_FAST: u8 = 3;
pub const LEVEL_NORMAL: u8 = 5;
pub const LEVEL_MAXIMUM: u8 = 7;
pub const LEVEL_ULTRA: u8 = 9;

const SMALLEST_DICTIONARY: u32 = 4 << 10;
/// The largest that 7-Zip packs with.
pub(crate) const LARGEST_DICTIONARY: u32 = 3840 << 20;
const LARGEST_LZMA_DICTIONARY: u32 = 768 << 20;

#[derive(Debug, Clone)]
pub struct CompressOptions {
    pub format: ArchiveFormat,
    /// 0 (store) to 9 (ultra), as in 7-Zip.
    pub level: u8,
    /// One of the format's methods, or `None` if it has none to choose from.
    pub method: Option<Method>,
    pub threads: usize,
    pub password: Option<String>,
    pub encrypt_names: bool,
    pub solid: bool,
    /// Splits the archive into `name.001`, `name.002`, ... of this many bytes.
    pub volume_size: Option<u64>,
    pub dictionary_size: Option<u32>,
    /// Glob patterns, matched against archive paths, of files to leave out.
    pub exclude: Vec<String>,
}

impl CompressOptions {
    pub fn new(format: ArchiveFormat) -> Self {
        Self {
            format,
            level: LEVEL_NORMAL,
            method: format.default_method(),
            threads: available_threads(),
            password: None,
            encrypt_names: false,
            solid: format.supports_solid(),
            volume_size: None,
            dictionary_size: None,
            exclude: Vec::new(),
        }
    }

    /// The method that actually encodes the data, or `None` when it goes in uncompressed.
    pub fn codec(&self) -> Option<Method> {
        let codec = match self.format.stream_codec() {
            Some(StreamCodec::Gzip) => Method::Deflate,
            Some(StreamCodec::Bzip2) => Method::Bzip2,
            Some(StreamCodec::Xz) => Method::Xz,
            Some(StreamCodec::Zstd) => Method::Zstd,
            None => self.method?,
        };

        let stores_by_level = self.level == LEVEL_STORE && codec_stores_at_zero(self.format, codec);
        if codec == Method::Copy || stores_by_level {
            return None;
        }

        Some(codec)
    }

    /// The level the codec runs at, numbered as its own library does: zstd 1 to 22, libdeflate 1 to 12.
    pub fn codec_level(&self) -> Option<u32> {
        Some(match self.codec()? {
            Method::Deflate => deflate_level(self.level),
            Method::Bzip2 => bzip2_level(self.level),
            Method::Zstd if self.format.stream_codec().is_some() => crate::levels::zstd_stream_level(self.level),
            Method::Zstd => zstd_level(self.level),
            Method::Lzma | Method::Lzma2 | Method::Ppmd | Method::Xz | Method::Copy => u32::from(self.level),
        })
    }

    /// The dictionary size the job will use, for the methods that have one.
    pub fn effective_dictionary_size(&self) -> Option<u32> {
        let codec = self.codec().filter(|_| self.format.supports_dictionary(self.method))?;
        let size_of_level = match codec {
            Method::Lzma => lzma_dictionary_size(self.level),
            _ => lzma2::dictionary_size(self.level),
        };

        Some(self.dictionary_size.unwrap_or(size_of_level))
    }

    /// The largest dictionary size that the method takes.
    pub fn largest_dictionary(&self) -> u32 {
        match self.method {
            Some(Method::Lzma) => LARGEST_LZMA_DICTIONARY,
            _ => LARGEST_DICTIONARY,
        }
    }

    /// Whether PPMd packs the texts that it makes smaller than the method does.
    pub fn may_use_ppmd(&self) -> bool {
        suits_ppmd(self)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let format = self.format;
        let invalid = |message: String| Err(Error::InvalidOption(message));

        if self.level > LEVEL_ULTRA {
            return invalid(format!("level {} is above {LEVEL_ULTRA}", self.level));
        }

        if self.threads == 0 {
            return invalid("threads must be at least 1".to_string());
        }

        if let Some(method) = self.method
            && !format.methods().contains(&method)
        {
            return invalid(format!("{format} archives cannot use {method}"));
        }

        if self.password.is_some() && !format.supports_password() {
            return invalid(format!("{format} archives cannot be encrypted"));
        }

        if self.encrypt_names && !format.supports_name_encryption() {
            return invalid(format!("{format} archives cannot encrypt file names"));
        }

        if self.encrypt_names && self.password.is_none() {
            return invalid("encrypting file names needs a password".to_string());
        }

        if self.dictionary_size.is_some() && !format.supports_dictionary(self.method) {
            return invalid(format!("{format} with this method has no dictionary size"));
        }

        let dictionary_sizes = SMALLEST_DICTIONARY..=self.largest_dictionary();
        if self.dictionary_size.is_some_and(|size| !dictionary_sizes.contains(&size)) {
            let [smallest, largest] =
                [dictionary_sizes.start(), dictionary_sizes.end()].map(|size| format_round_size(u64::from(*size)));

            return invalid(format!("the dictionary size must be between {smallest} and {largest}"));
        }

        if self.volume_size == Some(0) {
            return invalid("volume size must be above 0".to_string());
        }

        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverwriteMode {
    /// Stop with an error when a file is already there.
    #[default]
    Fail,
    Overwrite,
    Skip,
    /// Keep the old file and write the new one as `name (1).ext`.
    RenameNew,
}

/// Gets the first file that is already there, and tells what to do about all of them. `None` stops
/// the job.
pub type OverwriteQuestion = Arc<dyn Fn(&Path) -> Option<OverwriteMode> + Send + Sync>;

#[derive(Clone)]
pub struct ExtractOptions {
    pub output_dir: PathBuf,
    pub password: Option<String>,
    pub overwrite: OverwriteMode,
    /// Asked when [`OverwriteMode::Fail`] would end the job, and only once: the answer counts for
    /// all files.
    pub question: Option<OverwriteQuestion>,
    /// `false` drops folders and writes every file straight into `output_dir`.
    pub keep_paths: bool,
    pub threads: usize,
    /// Archive paths to extract; a folder path takes everything under it. Empty takes all.
    pub selection: Vec<String>,
}

impl ExtractOptions {
    pub fn new(output_dir: impl Into<PathBuf>) -> Self {
        Self {
            output_dir: output_dir.into(),
            password: None,
            overwrite: OverwriteMode::default(),
            question: None,
            keep_paths: true,
            threads: available_threads(),
            selection: Vec::new(),
        }
    }
}

/// 7z, zip and gzip store data as it is at level 0; zstd, bzip2 and xz still compress.
fn codec_stores_at_zero(format: ArchiveFormat, codec: Method) -> bool {
    let container_stores = matches!(format, ArchiveFormat::SevenZip | ArchiveFormat::Zip);

    container_stores || codec == Method::Deflate
}

pub fn available_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |count| count.get())
}
