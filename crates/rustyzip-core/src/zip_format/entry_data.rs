//! Opens the data of an entry: takes the encryption off, unpacks it and checks what comes out.

use std::cell::RefCell;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Take};
use std::rc::Rc;

use bzip2::bufread::BzDecoder;
use crc32fast::Hasher;
use deflate64::Deflate64Decoder;
use flate2::bufread::DeflateDecoder;
use ppmd_rust::Ppmd8Decoder;
use rustyzip_lzma::{LzmaDecoder, LzmaHeader};
use zip::read::ZipFileEntry;
use zip::{CompressionMethod, HasZipMetadata, ZipReadOptions};

use crate::archive_source::ArchiveSource;
use crate::error::{Error, Result, damaged, io_or_damage};
use crate::format::StreamCodec;
use crate::streams::{self, DecoderSettings, small_xz_decoder};

use super::encryption::Decrypted;

/// How to open entries.
#[derive(Clone, Copy)]
pub(super) struct Settings<'p> {
    pub password: Option<&'p str>,
    pub decoder: DecoderSettings<'p>,
}

/// The unpacked data of an entry. It ends with an error if it is not what went into the archive.
pub(super) struct EntryData<'a> {
    unpacked: Box<dyn Read + 'a>,
    packed: PackedData<'a>,
    expected: Expected,
    checksum: Hasher,
}

/// What the directory says about the data.
struct Expected {
    size_left: u64,
    checksum: Option<u32>,
}

impl Expected {
    /// The second version of the encryption leaves the checksum out, since that tells something
    /// about the data.
    fn of(entry: &ZipFileEntry) -> Self {
        let has_checksum = !(entry.encrypted() && is_without_checksum(entry));

        Self { size_left: entry.size(), checksum: has_checksum.then(|| entry.crc32()) }
    }
}

fn is_without_checksum(entry: &ZipFileEntry) -> bool {
    entry.get_metadata().aes_settings().is_some_and(|(_, version)| version.is_ae2_encrypted())
}

impl<'a> EntryData<'a> {
    pub fn open(entry: ZipFileEntry<'a>, settings: Settings<'a>, archive: &'a mut ArchiveSource) -> Result<Self> {
        Self::try_to_open(entry, settings, archive).map_err(|error| match error {
            Error::Io(error) => io_or_damage(error),
            other => other,
        })
    }

    fn try_to_open(entry: ZipFileEntry<'a>, settings: Settings<'a>, archive: &'a mut ArchiveSource) -> Result<Self> {
        let expected = Expected::of(&entry);
        let packing = Packing { method: entry.compression(), size: entry.size(), settings: settings.decoder };
        let packed = match Lock::of(&entry, settings.password)? {
            Lock::None => PackedData::new(find_data(&entry, archive)?),
            Lock::Aes { salt_size, password } => {
                PackedData::new(Decrypted::new(find_data(&entry, archive)?, salt_size, password)?)
            }
            Lock::Old { password } => return Self::open_old(entry, password, archive),
        };

        Ok(Self { unpacked: packing.decoder(packed.clone())?, packed, expected, checksum: Hasher::new() })
    }

    /// The old encryption is easy to break and hardly used any more, so it is left to the library.
    fn open_old(entry: ZipFileEntry<'a>, password: &str, archive: &'a mut ArchiveSource) -> Result<Self> {
        let expected = Expected::of(&entry);
        let options = ZipReadOptions::new().password(Some(password.as_bytes()));
        let unpacked = Box::new(entry.with_reader(archive, options)?);

        Ok(Self { unpacked, packed: PackedData::new(io::empty()), expected, checksum: Hasher::new() })
    }

    fn read_checked(&mut self, space: &mut [u8]) -> io::Result<usize> {
        let read = self.unpacked.read(space)?;
        if read == 0 && !space.is_empty() {
            self.check_end()?;
        }

        self.checksum.update(&space[..read]);
        self.expected.size_left = self.expected.size_left.checked_sub(read as u64).ok_or(ErrorKind::InvalidData)?;

        Ok(read)
    }

    /// Not every decoder needs all of the packed data, but only its end proves that it is genuine.
    fn check_end(&mut self) -> io::Result<()> {
        io::copy(&mut self.packed, &mut io::sink())?;

        let is_as_expected = match self.expected.checksum {
            Some(checksum) => checksum == self.checksum.clone().finalize(),
            None => self.expected.size_left == 0,
        };

        if is_as_expected { Ok(()) } else { Err(ErrorKind::InvalidData.into()) }
    }
}

impl Read for EntryData<'_> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        self.read_checked(space).map_err(|error| io::Error::other(io_or_damage(error)))
    }
}

/// How an entry is encrypted.
enum Lock<'p> {
    None,
    Aes { salt_size: usize, password: &'p str },
    Old { password: &'p str },
}

impl<'p> Lock<'p> {
    fn of(entry: &ZipFileEntry, password: Option<&'p str>) -> Result<Self> {
        if !entry.encrypted() {
            return Ok(Lock::None);
        }

        let password = password.ok_or(Error::PasswordRequired)?;

        Ok(match entry.get_metadata().aes_settings() {
            Some((mode, _)) => Lock::Aes { salt_size: mode.salt_length(), password },
            None => Lock::Old { password },
        })
    }
}

/// Goes to what `archive` holds of the data.
fn find_data<'a, 'p>(
    entry: &ZipFileEntry,
    archive: &'a mut ArchiveSource<'p>,
) -> Result<Take<&'a mut ArchiveSource<'p>>> {
    let start = entry.get_metadata().data_start(archive)?;
    archive.seek(SeekFrom::Start(start))?;

    Ok(archive.take(entry.compressed_size()))
}

/// What a decoder reads. Whatever it leaves over can still be read by others.
#[derive(Clone)]
struct PackedData<'a>(Rc<RefCell<dyn Read + 'a>>);

impl<'a> PackedData<'a> {
    fn new(data: impl Read + 'a) -> Self {
        Self(Rc::new(RefCell::new(data)))
    }
}

impl Read for PackedData<'_> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        self.0.borrow_mut().read(space)
    }
}

/// How data was packed, and how to unpack it.
struct Packing<'p> {
    method: CompressionMethod,
    /// How many bytes were packed.
    size: u64,
    settings: DecoderSettings<'p>,
}

impl<'p> Packing<'p> {
    fn decoder(self, packed: PackedData<'p>) -> Result<Box<dyn Read + 'p>> {
        let has_threads = self.settings.threads > 1;

        match self.method {
            CompressionMethod::Bzip2 if has_threads => streams::decoder(StreamCodec::Bzip2, packed, self.settings),
            CompressionMethod::Xz if has_threads => streams::decoder(StreamCodec::Xz, packed, self.settings),
            _ => self.decoder_on_one_thread(BufReader::new(packed)),
        }
    }

    fn decoder_on_one_thread(self, packed: impl BufRead + 'p) -> Result<Box<dyn Read + 'p>> {
        Ok(match self.method {
            CompressionMethod::Stored => Box::new(packed),
            CompressionMethod::Deflated => Box::new(DeflateDecoder::new(packed)),
            CompressionMethod::Deflate64 => Box::new(Deflate64Decoder::with_buffer(packed)),
            CompressionMethod::Bzip2 => Box::new(BzDecoder::new(packed)),
            CompressionMethod::Zstd => Box::new(zstd::Decoder::with_buffer(packed)?),
            CompressionMethod::Xz => Box::new(small_xz_decoder(packed)?),
            CompressionMethod::Lzma => Box::new(lzma_decoder(packed, self.size)?),
            CompressionMethod::Ppmd => Box::new(ppmd_decoder(packed)?),
            other => return Err(not_supported(other)),
        })
    }
}

/// The version of the program that packed the data and the size of the header come first.
fn lzma_decoder<R: BufRead>(mut packed: R, size: u64) -> Result<LzmaDecoder<R>> {
    let (mut version, mut header_size, mut header) = ([0; 2], [0; 2], LzmaHeader::default());
    packed.read_exact(&mut version)?;
    packed.read_exact(&mut header_size)?;
    packed.read_exact(&mut header)?;

    let header_size = usize::from(u16::from_le_bytes(header_size));
    if header_size != header.len() {
        return Err(damaged());
    }

    Ok(LzmaDecoder::new(packed, header, size)?)
}

/// Two bytes in front of the data hold the order, the memory in MiB and what happens once that is
/// full.
fn ppmd_decoder<R: BufRead>(mut packed: R) -> Result<Ppmd8Decoder<R>> {
    let mut settings = [0; 2];
    packed.read_exact(&mut settings)?;
    let settings = u32::from(u16::from_le_bytes(settings));
    let order = (settings & 0xF) + 1;
    let memory = ((settings >> 4 & 0xFF) + 1) << 20;
    let when_full = settings >> 12;

    Ok(Ppmd8Decoder::new(packed, order, memory, when_full.into())?)
}

#[expect(deprecated, reason = "there is no other way to the number of a method")]
fn not_supported(method: CompressionMethod) -> Error {
    let text = format!("the way it is packed is not supported: method {}", method.to_u16());

    Error::Io(io::Error::new(ErrorKind::Unsupported, text))
}
