use std::cmp::Reverse;
use std::mem;
use std::ops::Range;

use rustyzip_lzma::dictionary_from_code;
use sevenz_rust2::{Archive, ArchiveEntry, Block, Coder, EncoderMethod, Password, SIGNATURE_HEADER_SIZE};

use super::decryption::{Keys, PackedStream};
use super::filter::filter_of;
use super::job::Limits;
use super::units::{Unit, UnitFinder};
use super::{is_symbolic_link, read_archive};
use crate::archive_source::ArchiveSource;
use crate::error::Result;
use crate::filters::Filter;
use crate::output::EntryHandler;
use crate::progress::Progress;

/// What a decoder needs besides its dictionary or model.
const DECODER_OVERHEAD: u64 = 4 << 20;
const LARGEST_ZSTD_WINDOW: u64 = 128 << 20;
const SMALLEST_DICTIONARY: u32 = 4 << 10;
/// Blocks are started from large to small, but blocks of about the same size in their order,
/// because the archive is read faster that way.
const SIZE_STEP: u64 = 16 << 20;

/// An archive and what to take out of it.
pub(super) struct Contents<'s> {
    pub source: ArchiveSource<'s>,
    pub archive: Archive,
    pub keys: Keys,
    checksums: Vec<Option<u32>>,
    wanted: Vec<bool>,
}

impl<'s> Contents<'s> {
    pub fn read(source: ArchiveSource<'s>, password: Password, handler: &dyn EntryHandler) -> Result<Self> {
        let mut archive = read_archive(&source, &password)?;
        let checksums = archive.files.iter_mut().map(take_checksum).collect();
        let wanted = archive.files.iter().map(|entry| choose(entry, handler, source.progress())).collect();

        Ok(Self { source, archive, keys: Keys::new(password), checksums, wanted })
    }

    /// Where the packed data of a block is. `None` if it cannot be there.
    pub fn packed_streams(&self, block: usize) -> Option<Vec<PackedStream>> {
        let map = &self.archive.stream_map;
        let start_of_all = SIGNATURE_HEADER_SIZE.checked_add(self.archive.pack_pos())?;
        let first = map.block_first_pack_stream_index()[block];
        let count = self.archive.blocks[block].packed_streams().len();

        (first..first + count)
            .map(|stream| {
                let start = start_of_all.checked_add(*map.pack_stream_offsets().get(stream)?)?;
                let end = start.checked_add(*self.archive.pack_sizes().get(stream)?)?;

                Some(PackedStream { place: start..end, decryption: None })
            })
            .collect()
    }

    pub fn checksum(&self, file: usize) -> Option<u32> {
        self.checksums[file]
    }

    pub fn wants_data_of(&self, file: usize) -> bool {
        self.wanted[file] && has_data(&self.archive.files[file])
    }

    /// The wanted folders and empty files.
    pub fn entries_without_data(&self) -> impl Iterator<Item = &ArchiveEntry> {
        let entries = self.archive.files.iter().zip(&self.wanted);

        entries.filter(|(entry, wanted)| **wanted && !has_data(entry)).map(|(entry, _)| entry)
    }

    /// What to do for the blocks that hold something wanted, in the order to do it.
    pub fn plan_blocks(&self, limits: &Limits) -> Vec<BlockPlan> {
        let mut plans = Vec::new();
        let mut first = 0;

        for files in self.archive.stream_map.file_block_index.chunk_by(|left, right| left == right) {
            let next = first + files.len();
            plans.extend(files[0].and_then(|block| BlockPlan::new(self, block, first..next)));
            first = next;
        }

        plans.sort_by_key(|plan| Reverse(plan.size / SIZE_STEP));
        share_threads(&mut plans, limits);

        plans
    }
}

/// Whether to unpack `entry`. A link is left out with a message.
fn choose(entry: &ArchiveEntry, handler: &dyn EntryHandler, progress: &Progress) -> bool {
    let is_wanted = handler.wants(&entry.name);
    if is_wanted && is_symbolic_link(entry) {
        progress.warn(format!("skipped {}: it is a symbolic link", entry.name));

        return false;
    }

    is_wanted
}

/// An empty file may have a place in a block all the same.
fn has_data(entry: &ArchiveEntry) -> bool {
    entry.has_stream && entry.size > 0
}

/// The crate would give up a whole block over one file with a wrong checksum, so it does not
/// get to see them.
fn take_checksum(entry: &mut ArchiveEntry) -> Option<u32> {
    mem::take(&mut entry.has_crc).then_some(entry.crc as u32)
}

/// Lets several threads work on a block that would take one of them longer than its share of
/// what is left to do when the block is started.
fn share_threads(plans: &mut [BlockPlan], limits: &Limits) {
    let mut left = 0;

    for plan in plans.iter_mut().rev() {
        left += plan.size;
        let is_large = plan.size > limits.smallest_unit && plan.size > left / limits.threads as u64;
        plan.is_divided = plan.lzma2.is_some() && (is_large || !plan.wants_everything());
    }
}

/// A block that is one LZMA2 stream, with or without encryption and a filter.
pub(super) struct Lzma2Stream {
    pub packed: PackedStream,
    dictionary: u32,
    pub filter: Option<Filter>,
}

impl Lzma2Stream {
    fn of(contents: &Contents, block: usize) -> Option<Self> {
        let [mut packed]: [PackedStream; 1] = contents.packed_streams(block)?.try_into().ok()?;
        let coders: Vec<&Coder> = contents.archive.blocks[block].ordered_coder_iter().map(|(_, coder)| coder).collect();

        let mut coders = coders.as_slice();
        if let [encryption, others @ ..] = coders
            && is_encryption(encryption)
        {
            packed.decryption = Some(contents.keys.decryption(encryption.properties())?);
            coders = others;
        }

        let (coder, filter) = match *coders {
            [coder] => (coder, None),
            [coder, filter] => (coder, Some(filter_of(filter)?)),
            _ => return None,
        };

        if coder.encoder_method_id() != EncoderMethod::ID_LZMA2 {
            return None;
        }

        let dictionary = dictionary_from_code(*coder.properties().first()?)?;

        Some(Self { packed, dictionary, filter })
    }

    /// The dictionary that a part of the stream really uses.
    pub fn dictionary_for(&self, unit: &Unit) -> u32 {
        let most_used = u32::try_from(unit.unpacked_size()).unwrap_or(u32::MAX);

        self.dictionary.min(most_used).max(SMALLEST_DICTIONARY)
    }
}

/// What there is to do for one block of the archive.
pub(super) struct BlockPlan {
    pub block: usize,
    /// The files of the block up to the last wanted one.
    pub files: Range<usize>,
    /// How much has to be unpacked to get them.
    pub size: u64,
    pub lzma2: Option<Lzma2Stream>,
    pub is_encrypted: bool,
    /// Whether it is worth looking for parts that can be unpacked on their own.
    pub is_divided: bool,
    wanted_data: Vec<Range<u64>>,
    chain_memory: u64,
}

impl BlockPlan {
    fn new(contents: &Contents, block: usize, files: Range<usize>) -> Option<Self> {
        let last_wanted = files.clone().rfind(|&file| contents.wants_data_of(file))?;
        let files = files.start..last_wanted + 1;
        let wanted_data = wanted_data(contents, files.clone());
        let block_size = contents.archive.blocks[block].get_unpack_size();
        let wants_whole_block = matches!(wanted_data.as_slice(), [all] if *all == (0..block_size));

        Some(Self {
            block,
            files,
            size: wanted_data.last()?.end,
            // A filter cannot leave out any data, and needs to know where it ends.
            lzma2: Lzma2Stream::of(contents, block).filter(|stream| stream.filter.is_none() || wants_whole_block),
            is_encrypted: is_encrypted(&contents.archive.blocks[block]),
            is_divided: false,
            wanted_data,
            chain_memory: chain_memory(&contents.archive.blocks[block]),
        })
    }

    /// The parts of a divided block that hold something wanted. Other blocks have no parts.
    pub fn wanted_units<'u>(
        &'u self,
        archive: ArchiveSource<'u>,
        smallest: u64,
    ) -> Option<impl Iterator<Item = Unit> + 'u> {
        let stream = self.lzma2.as_ref().filter(|_| self.is_divided)?;
        let units = UnitFinder::new(stream.packed.open(archive), self.whole(), smallest);

        Some(units.filter(|unit| self.wants_any_of(&unit.unpacked)))
    }

    fn wants_any_of(&self, data: &Range<u64>) -> bool {
        let next = self.wanted_data.partition_point(|wanted| wanted.end <= data.start);

        self.wanted_data.get(next).is_some_and(|wanted| wanted.start < data.end)
    }

    fn wants_everything(&self) -> bool {
        matches!(self.wanted_data.as_slice(), [all] if all.start == 0)
    }

    /// Whether the start of the block is needed, wherever its first unit may end.
    pub fn wants_first_unit(&self) -> bool {
        !self.is_divided || self.wants_everything()
    }

    /// The filter that the unpacked data still has on it.
    pub fn filter(&self) -> Option<Filter> {
        self.lzma2.as_ref().and_then(|stream| stream.filter)
    }

    /// The whole block as a single unit.
    pub fn whole(&self) -> Unit {
        let packed = self.lzma2.as_ref().map_or(0..0, |stream| stream.packed.place.clone());

        Unit { packed, unpacked: 0..self.size }
    }

    /// How much memory it takes to unpack a part of the block.
    pub fn decoder_memory(&self, unit: &Unit) -> u64 {
        match &self.lzma2 {
            Some(stream) => u64::from(stream.dictionary_for(unit)) + DECODER_OVERHEAD,
            None => self.chain_memory,
        }
    }
}

/// Where the wanted ones among neighbouring files are in the data of their block.
fn wanted_data(contents: &Contents, files: Range<usize>) -> Vec<Range<u64>> {
    let mut parts: Vec<Range<u64>> = Vec::new();
    let mut end = 0;

    for file in files {
        let start = end;
        end += contents.archive.files[file].size;

        if !contents.wants_data_of(file) {
            continue;
        }

        match parts.last_mut() {
            Some(part) if part.end == start => part.end = end,
            _ => parts.push(start..end),
        }
    }

    parts
}

fn is_encrypted(block: &Block) -> bool {
    block.coders.iter().any(is_encryption)
}

fn is_encryption(coder: &Coder) -> bool {
    coder.encoder_method_id() == EncoderMethod::ID_AES256_SHA256
}

fn chain_memory(block: &Block) -> u64 {
    let decoders = block.coders.iter().enumerate();

    decoders.map(|(index, coder)| coder_memory(coder, block.get_unpack_size_at_index(index)) + DECODER_OVERHEAD).sum()
}

/// A coder with properties that make no sense gets nothing, since it will not start anyway.
fn coder_memory(coder: &Coder, unpacked_size: u64) -> u64 {
    let properties = coder.properties();
    let size_in_properties = || Some(u64::from(u32::from_le_bytes(*properties.get(1..)?.first_chunk()?)));

    match coder.encoder_method_id() {
        EncoderMethod::ID_LZMA => size_in_properties().map(|size| size.min(unpacked_size)),
        EncoderMethod::ID_LZMA2 => properties
            .first()
            .and_then(|&property| dictionary_from_code(property))
            .map(|size| u64::from(size).min(unpacked_size)),
        EncoderMethod::ID_PPMD => size_in_properties(),
        EncoderMethod::ID_ZSTD => Some(LARGEST_ZSTD_WINDOW.min(unpacked_size)),
        _ => None,
    }
    .unwrap_or(0)
}
