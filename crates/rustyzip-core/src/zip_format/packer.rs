use std::ops::Range;

use crc32fast::Hasher;

use crate::deflate::Deflater;
use crate::error::{Error, Result};
use crate::format::Method;
use crate::options::{CompressOptions, LEVEL_STORE};
use crate::positional::read_exact_at;
use crate::progress::Progress;
use crate::source::{OpenSource, SourceEntry};

use super::encryption::Encryption;
use super::headers::Encoding;
use super::large_entry::{LargeFile, Piece};
use super::stream_codec::{STEP_SIZE, StreamCodec};

/// How the files of an archive are packed.
#[derive(Clone, Copy)]
pub(super) struct Settings<'j> {
    pub encoding: Encoding,
    pub level: u8,
    pub threads: usize,
    pub password: Option<&'j str>,
    pub progress: &'j Progress,
}

impl<'j> Settings<'j> {
    pub fn new(options: &'j CompressOptions, progress: &'j Progress) -> Self {
        Self {
            encoding: encoding(options),
            level: options.level,
            threads: options.threads,
            password: options.password.as_deref(),
            progress,
        }
    }

    /// Opens a file. The progress counts one that is left out as done.
    pub fn open(&self, source: &SourceEntry) -> Option<OpenSource> {
        let open = source.open(self.progress);
        if open.is_none() {
            self.progress.advance(source.size);
        }

        open
    }
}

fn encoding(options: &CompressOptions) -> Encoding {
    if options.level == LEVEL_STORE {
        return Encoding::Stored;
    }

    match options.method.unwrap_or(Method::Deflate) {
        Method::Copy => Encoding::Stored,
        Method::Deflate => Encoding::Deflate,
        Method::Bzip2 => Encoding::Bzip2,
        Method::Xz => Encoding::Xz,
        Method::Zstd => Encoding::Zstd,
        Method::Lzma | Method::Lzma2 | Method::Ppmd => unreachable!("validated: zip has no such method"),
    }
}

/// A file, or a piece of one, as it goes into the archive.
pub(super) struct Packed {
    pub encoding: Encoding,
    pub checksum: Hasher,
    pub size: u64,
    pub data: Vec<u8>,
}

enum Codec {
    Store,
    Deflate(Deflater),
    Stream(StreamCodec),
}

/// Packs files on one thread. The codec keeps its memory from one file to the next.
pub(super) struct Packer<'j> {
    settings: Settings<'j>,
    codec: Codec,
}

impl<'j> Packer<'j> {
    pub fn new(settings: Settings<'j>) -> Result<Self> {
        let threads = 1;
        let codec = match StreamCodec::new(settings.encoding, settings.level, threads)? {
            Some(codec) => Codec::Stream(codec),
            None if settings.encoding == Encoding::Deflate => Codec::Deflate(Deflater::new(settings.level)),
            None => Codec::Store,
        };

        Ok(Self { settings, codec })
    }

    /// Packs a whole file. Gives `None` for one that cannot be opened.
    pub fn pack_file(&mut self, source: &SourceEntry) -> Result<Option<Packed>> {
        self.settings.progress.check_cancelled()?;
        let Some(open) = self.settings.open(source) else {
            return Ok(None);
        };

        let data = read_range(source, &open, 0..open.size)?;
        let checksum = checksum(&data);
        let (encoding, content) = match self.encode(&data)? {
            Some(packed) if packed.len() < data.len() => (self.settings.encoding, packed),
            _ => (Encoding::Stored, data),
        };
        let data = match self.settings.password {
            Some(password) => encrypt(content, password)?,
            None => content,
        };

        Ok(Some(Packed { encoding, checksum, size: open.size, data }))
    }

    /// Gives `None` for data that is not worth packing.
    fn encode(&mut self, data: &[u8]) -> Result<Option<Vec<u8>>> {
        let progress = self.settings.progress;
        let packed = match &mut self.codec {
            Codec::Stream(codec) => return pack_stream(codec, data, progress).map(Some),
            Codec::Deflate(deflater) => deflater.pack_file(data),
            Codec::Store => None,
        };
        progress.advance(data.len() as u64);

        Ok(packed)
    }

    pub fn pack_piece(&mut self, piece: &Piece) -> Result<Packed> {
        let progress = self.settings.progress;
        progress.check_cancelled()?;
        let LargeFile { source, open } = &*piece.file;
        let size = piece.range.end - piece.range.start;
        let data = read_range(source, open, piece.range.clone())?;
        let checksum = checksum(&data);
        let data = match &mut self.codec {
            Codec::Deflate(deflater) => deflate_piece(deflater, piece, &data),
            _ => data,
        };
        progress.advance(size);

        Ok(Packed { encoding: self.settings.encoding, checksum, size, data })
    }
}

fn read_range(source: &SourceEntry, open: &OpenSource, range: Range<u64>) -> Result<Vec<u8>> {
    let mut data = vec![0; (range.end - range.start) as usize];
    read_exact_at(&open.file, &mut data, range.start).map_err(Error::at(&source.disk_path))?;

    Ok(data)
}

fn checksum(data: &[u8]) -> Hasher {
    let mut hasher = Hasher::new();
    hasher.update(data);

    hasher
}

fn deflate_piece(deflater: &mut Deflater, piece: &Piece, data: &[u8]) -> Vec<u8> {
    if piece.is_last() { deflater.pack_last_piece(data) } else { deflater.pack_piece(data) }
}

fn pack_stream(codec: &mut StreamCodec, data: &[u8], progress: &Progress) -> Result<Vec<u8>> {
    let mut stream = codec.start(data.len() as u64, progress)?;

    for step in data.chunks(STEP_SIZE) {
        stream.add(step)?;
        progress.advance(step.len() as u64);
    }

    while !stream.finish()? {}

    stream.packed.shrink_to_fit();

    Ok(stream.packed)
}

fn encrypt(data: Vec<u8>, password: &str) -> Result<Vec<u8>> {
    let mut data = data;
    let mut encryption = Encryption::new(password)?;
    encryption.encrypt(&mut data);

    Ok([encryption.start(), data, encryption.end()].concat())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::read_range;
    use crate::progress::Progress;
    use crate::source::{OpenSource, collect_sources};

    #[test]
    fn a_file_that_got_shorter_is_named() {
        let folder = TempDir::new().unwrap();
        let path = folder.path().join("log.txt");
        fs::write(&path, b"only a little").unwrap();
        let progress = Progress::default();
        let source = &collect_sources(&[path], &[], &progress).unwrap()[0];
        let open = OpenSource { size: 1000, ..source.open(&progress).unwrap() };

        let error = read_range(source, &open, 0..open.size).unwrap_err().to_string();

        assert!(error.contains("log.txt") && error.contains("shorter"), "{error}");
    }
}
