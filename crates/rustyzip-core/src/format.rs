use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamCodec {
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchiveFormat {
    SevenZip,
    Zip,
    Tar,
    TarGzip,
    TarBzip2,
    TarXz,
    TarZstd,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Copy,
    Deflate,
    Bzip2,
    Lzma,
    Lzma2,
    Ppmd,
    Xz,
    Zstd,
}

const SEVEN_ZIP_MAGIC: &[u8] = b"7z\xBC\xAF\x27\x1C";
const ZIP_MAGIC: &[u8] = b"PK";
const GZIP_MAGIC: &[u8] = b"\x1F\x8B";
const BZIP2_MAGIC: &[u8] = b"BZh";
const XZ_MAGIC: &[u8] = b"\xFD7zXZ\x00";
const ZSTD_MAGIC: &[u8] = b"\x28\xB5\x2F\xFD";
const TAR_MAGIC: &[u8] = b"ustar";
const TAR_MAGIC_OFFSET: usize = 257;
const SNIFF_LEN: usize = 512;

const SEVEN_ZIP_METHODS: &[Method] =
    &[Method::Lzma2, Method::Lzma, Method::Ppmd, Method::Bzip2, Method::Deflate, Method::Zstd, Method::Copy];
const ZIP_METHODS: &[Method] = &[Method::Deflate, Method::Zstd, Method::Bzip2, Method::Xz, Method::Copy];

impl ArchiveFormat {
    pub const ALL: [ArchiveFormat; 11] = [
        ArchiveFormat::SevenZip,
        ArchiveFormat::Zip,
        ArchiveFormat::Tar,
        ArchiveFormat::TarGzip,
        ArchiveFormat::TarBzip2,
        ArchiveFormat::TarXz,
        ArchiveFormat::TarZstd,
        ArchiveFormat::Gzip,
        ArchiveFormat::Bzip2,
        ArchiveFormat::Xz,
        ArchiveFormat::Zstd,
    ];

    pub fn extension(self) -> &'static str {
        match self {
            ArchiveFormat::SevenZip => "7z",
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGzip => "tar.gz",
            ArchiveFormat::TarBzip2 => "tar.bz2",
            ArchiveFormat::TarXz => "tar.xz",
            ArchiveFormat::TarZstd => "tar.zst",
            ArchiveFormat::Gzip => "gz",
            ArchiveFormat::Bzip2 => "bz2",
            ArchiveFormat::Xz => "xz",
            ArchiveFormat::Zstd => "zst",
        }
    }

    /// The compression of the whole stream, for tar and single-file formats.
    pub fn stream_codec(self) -> Option<StreamCodec> {
        match self {
            ArchiveFormat::TarGzip | ArchiveFormat::Gzip => Some(StreamCodec::Gzip),
            ArchiveFormat::TarBzip2 | ArchiveFormat::Bzip2 => Some(StreamCodec::Bzip2),
            ArchiveFormat::TarXz | ArchiveFormat::Xz => Some(StreamCodec::Xz),
            ArchiveFormat::TarZstd | ArchiveFormat::Zstd => Some(StreamCodec::Zstd),
            ArchiveFormat::SevenZip | ArchiveFormat::Zip | ArchiveFormat::Tar => None,
        }
    }

    pub fn is_tar(self) -> bool {
        matches!(
            self,
            ArchiveFormat::Tar
                | ArchiveFormat::TarGzip
                | ArchiveFormat::TarBzip2
                | ArchiveFormat::TarXz
                | ArchiveFormat::TarZstd
        )
    }

    /// Formats that hold exactly one file, with no names inside.
    pub fn is_single_file(self) -> bool {
        matches!(self, ArchiveFormat::Gzip | ArchiveFormat::Bzip2 | ArchiveFormat::Xz | ArchiveFormat::Zstd)
    }

    pub fn methods(self) -> &'static [Method] {
        match self {
            ArchiveFormat::SevenZip => SEVEN_ZIP_METHODS,
            ArchiveFormat::Zip => ZIP_METHODS,
            _ => &[],
        }
    }

    pub fn default_method(self) -> Option<Method> {
        self.methods().first().copied()
    }

    pub fn supports_password(self) -> bool {
        matches!(self, ArchiveFormat::SevenZip | ArchiveFormat::Zip)
    }

    pub fn supports_name_encryption(self) -> bool {
        self == ArchiveFormat::SevenZip
    }

    pub fn supports_solid(self) -> bool {
        self == ArchiveFormat::SevenZip
    }

    /// Whether the codec has a dictionary size the user can set.
    pub fn supports_dictionary(self, method: Option<Method>) -> bool {
        match self {
            ArchiveFormat::SevenZip => matches!(method, Some(Method::Lzma | Method::Lzma2)),
            ArchiveFormat::TarXz | ArchiveFormat::Xz => true,
            _ => false,
        }
    }

    /// Detects the format of an existing archive from its signature, using the name only to
    /// tell a compressed tar from a single compressed file.
    pub fn detect(path: &Path) -> Result<ArchiveFormat> {
        let mut head = Vec::with_capacity(SNIFF_LEN);
        File::open(path).map_err(Error::at(path))?.take(SNIFF_LEN as u64).read_to_end(&mut head)?;
        let name = archive_name(path);

        Self::from_signature(&head, &name)
            .or_else(|| Self::from_name(&name))
            .ok_or_else(|| Error::UnknownFormat(path.to_path_buf()))
    }

    fn from_signature(head: &[u8], name: &str) -> Option<ArchiveFormat> {
        let holds_tar = name_holds_tar(name);
        let pick = |tar, single| if holds_tar { tar } else { single };

        if head.starts_with(SEVEN_ZIP_MAGIC) {
            return Some(ArchiveFormat::SevenZip);
        }

        if head.starts_with(ZIP_MAGIC) {
            return Some(ArchiveFormat::Zip);
        }

        if head.starts_with(GZIP_MAGIC) {
            return Some(pick(ArchiveFormat::TarGzip, ArchiveFormat::Gzip));
        }

        if head.starts_with(BZIP2_MAGIC) {
            return Some(pick(ArchiveFormat::TarBzip2, ArchiveFormat::Bzip2));
        }

        if head.starts_with(XZ_MAGIC) {
            return Some(pick(ArchiveFormat::TarXz, ArchiveFormat::Xz));
        }

        if head.starts_with(ZSTD_MAGIC) {
            return Some(pick(ArchiveFormat::TarZstd, ArchiveFormat::Zstd));
        }

        let tar_magic = head.get(TAR_MAGIC_OFFSET..TAR_MAGIC_OFFSET + TAR_MAGIC.len());
        if tar_magic == Some(TAR_MAGIC) {
            return Some(ArchiveFormat::Tar);
        }

        None
    }

    /// Picks the format a new archive's name asks for.
    pub fn from_name(name: &str) -> Option<ArchiveFormat> {
        Self::match_suffix(name).map(|(_, format)| format)
    }

    /// How many bytes of `name` its archive extension takes, dot included.
    pub(crate) fn suffix_len(name: &str) -> Option<usize> {
        Self::match_suffix(name).map(|(suffix_len, _)| suffix_len)
    }

    fn match_suffix(name: &str) -> Option<(usize, ArchiveFormat)> {
        let name = name.to_ascii_lowercase();
        let extensions = ArchiveFormat::ALL.into_iter().map(|format| (format!(".{}", format.extension()), format));
        let aliases = TAR_ALIASES.iter().map(|(alias, format)| (alias.to_string(), *format));

        extensions
            .chain(aliases)
            .find(|(suffix, _)| name.ends_with(suffix.as_str()))
            .map(|(suffix, format)| (suffix.len(), format))
    }
}

const TAR_ALIASES: &[(&str, ArchiveFormat)] = &[
    (".tgz", ArchiveFormat::TarGzip),
    (".tbz2", ArchiveFormat::TarBzip2),
    (".tbz", ArchiveFormat::TarBzip2),
    (".txz", ArchiveFormat::TarXz),
    (".tzst", ArchiveFormat::TarZstd),
];

/// The archive's file name without a split-volume suffix such as `.001`.
fn archive_name(path: &Path) -> String {
    let name = path.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match crate::volume::strip_volume_suffix(&name) {
        Some(base) => base.to_string(),
        None => name,
    }
}

fn name_holds_tar(name: &str) -> bool {
    let without_codec = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let is_alias = TAR_ALIASES.iter().any(|(alias, _)| name.ends_with(alias));

    without_codec.ends_with(".tar") || is_alias
}

impl fmt::Display for ArchiveFormat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            ArchiveFormat::SevenZip => "7z",
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGzip => "tar.gz",
            ArchiveFormat::TarBzip2 => "tar.bz2",
            ArchiveFormat::TarXz => "tar.xz",
            ArchiveFormat::TarZstd => "tar.zst",
            ArchiveFormat::Gzip => "gzip",
            ArchiveFormat::Bzip2 => "bzip2",
            ArchiveFormat::Xz => "xz",
            ArchiveFormat::Zstd => "zstd",
        };
        formatter.write_str(label)
    }
}

impl fmt::Display for Method {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Method::Copy => "Copy",
            Method::Deflate => "Deflate",
            Method::Bzip2 => "BZip2",
            Method::Lzma => "LZMA",
            Method::Lzma2 => "LZMA2",
            Method::Ppmd => "PPMd",
            Method::Xz => "XZ",
            Method::Zstd => "Zstandard",
        };
        formatter.write_str(label)
    }
}
