//! Puts folders into a 7z one after another, and the header behind them.

use std::io::{self, Seek, SeekFrom, Write};

use rustyzip_lzma::Properties;

use super::bcj2::{self, SplitFolder, TARGET_PROPERTIES};
use super::encryption::{ArchiveKey, Encryptor};
use super::header::{encode_header, encode_packed_header};
use super::lzma2::MemoryPacker;
use super::recipe::{Coder, Folder, PackedFile, Step};
use crate::error::Result;
use crate::options::CompressOptions;
use crate::progress::Progress;
use crate::source::SourceEntry;

const SIGNATURE: [u8; 6] = [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];
const FORMAT_VERSION: [u8; 2] = [0, 4];
const START_SIZE: usize = 32;

pub(crate) struct Archive<'a, W> {
    output: W,
    options: &'a CompressOptions,
    progress: &'a Progress,
    key: Option<ArchiveKey>,
    stream: PackedStream,
    folders: Vec<Folder>,
}

impl<'a, W: Write + Seek> Archive<'a, W> {
    /// Leaves room for the start, which says where the header is and so is written last.
    pub fn new(output: W, (options, progress): (&'a CompressOptions, &'a Progress)) -> Result<Self> {
        let mut output = output;
        output.write_all(&[0; START_SIZE])?;
        let key = options.password.as_deref().map(ArchiveKey::new).transpose()?;
        let stream = PackedStream::new(key.as_ref())?;

        Ok(Self { output, options, progress, key, stream, folders: Vec::new() })
    }

    /// Adds packed data to the current folder.
    pub fn write(&mut self, packed: &[u8]) -> Result<()> {
        self.stream.write(packed, &mut self.output)?;

        Ok(())
    }

    /// Ends the current folder, whose files come out of its packed data through `coders`.
    pub fn end_folder(&mut self, coders: Vec<Coder>, files: Vec<PackedFile>) -> Result<()> {
        let next = PackedStream::new(self.key.as_ref())?;
        let stream = std::mem::replace(&mut self.stream, next).finish(&mut self.output)?;
        self.folders.push(stream.into_folder(coders, files));

        Ok(())
    }

    /// Ends the current folder, whose packed data gives the rest of split programs.
    pub fn end_split_folder(&mut self, coder: Coder, folder: SplitFolder) -> Result<()> {
        let SplitFolder { files, branches } = folder;
        let unpacked_size = size_of_files(&files);
        let packer = MemoryPacker { options: self.options, properties: TARGET_PROPERTIES, progress: self.progress };
        let (calls, calls_coder) = packer.pack(&branches.calls)?;
        let (jumps, jumps_coder) = packer.pack(&branches.jumps)?;
        let steps = [
            Step::new(jumps_coder, branches.jumps.len() as u64),
            Step::new(calls_coder, branches.calls.len() as u64),
            Step::new(coder, unpacked_size - branches.size()),
            Step::new(bcj2::coder(), unpacked_size),
        ];
        let rest_size = std::mem::replace(&mut self.stream, PackedStream::new(None)?).stored_size;

        let others = [branches.decisions, calls, jumps];
        for stream in &others {
            self.output.write_all(stream)?;
        }

        let [decisions_size, calls_size, jumps_size] = others.map(|stream| stream.len() as u64);
        let packed_sizes = [rest_size, decisions_size, calls_size, jumps_size];
        self.folders.push(Folder::split(steps, packed_sizes, files));

        Ok(())
    }

    /// Writes the header, then the start that leads to it.
    pub fn finish(mut self, sources: &[SourceEntry], without_data: &[usize]) -> Result<()> {
        let header = encode_header(sources, &self.folders, without_data);
        let header = self.pack_header(header)?;
        let position = self.packed_size();
        self.output.write_all(&header)?;
        self.output.seek(SeekFrom::Start(0))?;
        self.output.write_all(&start(position, &header))?;

        Ok(())
    }

    /// Headers repeat a lot. One that does not get smaller stays as it is, unless it is secret.
    fn pack_header(&mut self, header: Vec<u8>) -> Result<Vec<u8>> {
        let is_secret = self.options.encrypt_names;

        let unseen = &self.progress.unseen();
        let packer = MemoryPacker { options: self.options, properties: Properties::default(), progress: unseen };

        let (packed, coder) = packer.pack(&header)?;
        if packed.len() >= header.len() && !is_secret {
            return Ok(header);
        }

        let position = self.packed_size();
        let key = self.key.as_ref().filter(|_| is_secret);
        let mut stream = PackedStream::new(key)?;
        stream.write(&packed, &mut self.output)?;
        let file = PackedFile { source: 0, size: header.len() as u64, crc: crc32fast::hash(&header) };
        let folder = stream.finish(&mut self.output)?.into_folder(vec![coder], vec![file]);
        let description = encode_packed_header(position, &folder);
        self.folders.push(folder);

        Ok(description)
    }

    fn packed_size(&self) -> u64 {
        self.folders.iter().flat_map(|folder| &folder.packed_sizes).sum()
    }
}

fn start(header_position: u64, header: &[u8]) -> Vec<u8> {
    let position = header_position.to_le_bytes();
    let size = (header.len() as u64).to_le_bytes();
    let place = [&position[..], &size, &crc32fast::hash(header).to_le_bytes()].concat();

    [&SIGNATURE[..], &FORMAT_VERSION, &crc32fast::hash(&place).to_le_bytes(), &place].concat()
}

fn size_of_files(files: &[PackedFile]) -> u64 {
    files.iter().map(|file| file.size).sum()
}

/// Packed data on its way into the archive.
struct PackedStream {
    encryptor: Option<Encryptor>,
    size: u64,
    stored_size: u64,
}

impl PackedStream {
    fn new(key: Option<&ArchiveKey>) -> io::Result<Self> {
        let encryptor = key.map(ArchiveKey::encryptor).transpose()?;

        Ok(Self { encryptor, size: 0, stored_size: 0 })
    }

    fn write(&mut self, packed: &[u8], output: &mut impl Write) -> io::Result<()> {
        self.size += packed.len() as u64;
        match &mut self.encryptor {
            Some(encryptor) => {
                let encrypted = encryptor.encrypt(packed);
                self.stored_size += encrypted.len() as u64;
                output.write_all(&encrypted)
            }
            None => {
                self.stored_size += packed.len() as u64;
                output.write_all(packed)
            }
        }
    }

    fn finish(self, output: &mut impl Write) -> io::Result<StoredStream> {
        let Some(encryptor) = self.encryptor else {
            return Ok(StoredStream { size: self.stored_size, decryption: None });
        };

        let (end, coder) = encryptor.finish();
        output.write_all(&end)?;
        let decryption = Some(Step::new(coder, self.size));

        Ok(StoredStream { size: self.stored_size + end.len() as u64, decryption })
    }
}

/// A complete stream of packed data in the archive.
struct StoredStream {
    size: u64,
    decryption: Option<Step>,
}

impl StoredStream {
    fn into_folder(self, coders: Vec<Coder>, files: Vec<PackedFile>) -> Folder {
        let unpacked_size = size_of_files(&files);
        let unpacking = coders.into_iter().map(|coder| Step::new(coder, unpacked_size));

        Folder::line(self.decryption.into_iter().chain(unpacking).collect(), self.size, files)
    }
}
