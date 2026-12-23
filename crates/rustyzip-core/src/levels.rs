//! What each 7-Zip level (0 store to 9 ultra) means for every codec.

/// For libdeflate, which has levels up to 12. From 10 on it takes four times as long.
const DEFLATE_LEVELS: [u32; 10] = [0, 4, 5, 6, 9, 10, 10, 11, 11, 12];
const ZSTD_LEVELS: [u32; 10] = [1, 1, 2, 2, 3, 3, 6, 9, 15, 19];
/// Level 22 takes too much memory to pack many files side by side, as a zip does.
const ZSTD_STREAM_LEVELS: [u32; 10] = [1, 1, 2, 2, 3, 3, 6, 9, 15, 22];
/// The size of a block in units of 100,000 bytes. Larger blocks pack better in about the same time.
const BZIP2_LEVELS: [u32; 10] = [1, 1, 3, 5, 7, 9, 9, 9, 9, 9];
const LZMA_DICTIONARY_SIZES: [u32; 10] =
    [1 << 18, 1 << 20, 1 << 21, 1 << 22, 1 << 22, 1 << 23, 1 << 23, 1 << 24, 1 << 25, 1 << 26];

pub(crate) fn deflate_level(level: u8) -> u32 {
    DEFLATE_LEVELS[level as usize]
}

pub(crate) fn zstd_level(level: u8) -> u32 {
    ZSTD_LEVELS[level as usize]
}

/// For zst files, with or without a tar in them.
pub(crate) fn zstd_stream_level(level: u8) -> u32 {
    ZSTD_STREAM_LEVELS[level as usize]
}

pub(crate) fn bzip2_level(level: u8) -> u32 {
    BZIP2_LEVELS[level as usize]
}

/// The dictionary size of each level for the LZMA method, the same as in xz.
pub(crate) fn lzma_dictionary_size(level: u8) -> u32 {
    LZMA_DICTIONARY_SIZES[level as usize]
}
