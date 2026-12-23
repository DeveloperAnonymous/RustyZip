//! How the LZMA2 encoder, which also makes xz files, works at each level.

use rustyzip_lzma::{LARGEST_WINDOW, Parsing, Properties, RepeatSearch, StreamSettings};

use crate::memory::physical_memory;
use crate::options::{LARGEST_DICTIONARY, LEVEL_FASTEST};

const KIB: usize = 1 << 10;
const MIB: usize = 1 << 20;

struct Strength {
    parsing: Parsing,
    dictionary: usize,
    /// Decoders can work on blocks of this size side by side, but no block helps the next one
    /// to get smaller. `usize::MAX` makes a single block.
    block: usize,
    tree_span: usize,
    repeats: RepeatSearch,
    section: usize,
    /// Sections shrink down to this size to give all threads a part of a small job.
    smallest_section: usize,
}

const fn quick(depth: u32) -> Strength {
    Strength {
        parsing: Parsing::Quick { depth },
        dictionary: 64 * MIB,
        block: 64 * MIB,
        tree_span: 0,
        repeats: RepeatSearch { shortest: 64, sparsity: 7 },
        section: 4 * MIB,
        smallest_section: 512 * KIB,
    }
}

const fn thorough(nice_length: usize, depth: u32) -> Strength {
    Strength {
        parsing: Parsing::Optimal { nice_length, depth },
        dictionary: 128 * MIB,
        block: 128 * MIB,
        tree_span: 64 * MIB,
        repeats: RepeatSearch { shortest: 64, sparsity: 6 },
        section: 4 * MIB,
        smallest_section: 512 * KIB,
    }
}

/// Levels 1 to 9.
const STRENGTHS: [Strength; 9] = [
    quick(1),
    quick(2),
    Strength { tree_span: 32 * MIB, ..thorough(16, 4) },
    Strength { tree_span: 32 * MIB, ..thorough(24, 8) },
    thorough(48, 24),
    thorough(64, 32),
    Strength {
        dictionary: 256 * MIB,
        block: 256 * MIB,
        tree_span: 128 * MIB,
        repeats: RepeatSearch { shortest: 32, sparsity: 6 },
        ..thorough(64, 48)
    },
    Strength {
        dictionary: 512 * MIB,
        block: usize::MAX,
        tree_span: 128 * MIB,
        repeats: RepeatSearch { shortest: 32, sparsity: 5 },
        section: 8 * MIB,
        smallest_section: 4 * MIB,
        ..thorough(128, 80)
    },
    Strength {
        dictionary: LARGEST_DICTIONARY as usize,
        block: usize::MAX,
        tree_span: 256 * MIB,
        repeats: RepeatSearch { shortest: 32, sparsity: 5 },
        section: 8 * MIB,
        smallest_section: 8 * MIB,
        ..thorough(273, 152)
    },
];

fn strength(level: u8) -> &'static Strength {
    &STRENGTHS[usize::from(level.max(LEVEL_FASTEST) - LEVEL_FASTEST)]
}

/// Whoever unpacks the archive needs as much memory as the dictionary, so it only gets about an
/// eighth of what this computer has.
const DICTIONARY_SHARE_OF_MEMORY: u64 = 8;

/// The dictionary size of a level.
pub(crate) fn dictionary_size(level: u8) -> u32 {
    physical_memory().map_or(strength(level).dictionary as u32, |memory| affordable_dictionary(level, memory))
}

fn affordable_dictionary(level: u8, memory: u64) -> u32 {
    let affordable = (memory / DICTIONARY_SHARE_OF_MEMORY).next_power_of_two();

    affordable.min(strength(level).dictionary as u64) as u32
}

/// What there is to encode.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Workload {
    pub level: u8,
    pub dictionary_size: u32,
    pub threads: usize,
    pub size: u64,
    pub largest_stream: u64,
}

const SECTIONS_PER_THREAD: usize = 2;
/// The history is copied once per batch, so batches must not be much smaller than it.
const BATCHES_PER_HISTORY: usize = 8;

const LARGEST_TREE_COUNT: usize = 1 << 28;
const SMALLEST_SHRUNK_TREE_COUNT: usize = 1 << 26;

const JOB_SHARE_OF_MEMORY: u64 = 2;
const SMALLEST_SHRUNK_SECTION: usize = 2 * MIB;
const SMALLEST_SHRUNK_SPAN: usize = 64 * MIB;

/// The settings that suit `workload` and this computer's memory.
pub(crate) fn stream_settings(workload: Workload) -> StreamSettings {
    let mut settings = ideal_settings(workload);

    if let Some(memory) = physical_memory() {
        shrink_to_fit(&mut settings, (memory / JOB_SHARE_OF_MEMORY) as usize);
    }

    settings
}

fn ideal_settings(workload: Workload) -> StreamSettings {
    let strength = strength(workload.level);
    // The sizes may be outdated. Without a lower limit, a file that is not empty after all would
    // be packed badly.
    let size = (workload.size as usize).max(strength.smallest_section);
    let dictionary = workload.dictionary_size as usize;
    let reach = dictionary.min((workload.largest_stream as usize).max(strength.smallest_section));
    let share = size / (workload.threads * SECTIONS_PER_THREAD);
    let section = share.next_power_of_two().clamp(strength.smallest_section, strength.section);
    let batch = (workload.threads * SECTIONS_PER_THREAD * section).max(reach / BATCHES_PER_HISTORY);
    let largest_batch = (LARGEST_WINDOW - reach) / section * section;

    StreamSettings {
        properties: Properties::default(),
        parsing: strength.parsing,
        reach,
        tree_span: strength.tree_span,
        tree_count: LARGEST_TREE_COUNT,
        repeats: strength.repeats,
        block: strength.block.max(dictionary),
        section,
        batch: batch.min(size).next_multiple_of(section).min(largest_batch),
        threads: workload.threads,
    }
}

/// Gives up first what costs the least, and speed last.
fn shrink_to_fit(settings: &mut StreamSettings, memory: usize) {
    while settings.memory() > memory {
        if settings.tree_count > SMALLEST_SHRUNK_TREE_COUNT {
            settings.tree_count /= 2;
        } else if settings.section > SMALLEST_SHRUNK_SECTION {
            settings.section /= 2;
        } else if settings.tree_span > SMALLEST_SHRUNK_SPAN {
            settings.tree_span /= 2;
        } else if settings.threads > 1 {
            settings.threads = settings.threads.div_ceil(2);
        } else {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workload(level: u8, size: u64) -> Workload {
        Workload { level, dictionary_size: strength(level).dictionary as u32, threads: 16, size, largest_stream: size }
    }

    #[test]
    fn every_level_fits_into_the_memory() {
        for (level, gibibytes) in (1..=9).flat_map(|level| [8, 16, 24, 32, 64].map(|size| (level, size))) {
            let memory: u64 = gibibytes << 30;
            let dictionary_size = affordable_dictionary(level, memory);
            let mut settings = ideal_settings(Workload { dictionary_size, ..workload(level, 1 << 40) });
            let limit = (memory / JOB_SHARE_OF_MEMORY) as usize;
            shrink_to_fit(&mut settings, limit);

            assert!(
                settings.memory() <= limit,
                "level {level} takes {} MiB of {gibibytes} GiB",
                settings.memory() / MIB
            );
        }
    }

    #[test]
    fn no_dictionary_is_too_large() {
        for (level, threads) in (1..=9).flat_map(|level| [1, 16, 200].map(|threads| (level, threads))) {
            let huge = Workload { dictionary_size: 3840 << 20, threads, ..workload(level, 1 << 40) };
            let settings = ideal_settings(huge);

            assert_eq!(settings.reach, 3840 * MIB);
            assert!(settings.reach + settings.batch <= LARGEST_WINDOW);
            assert!(settings.batch >= settings.section && settings.batch.is_multiple_of(settings.section));
        }
    }

    #[test]
    fn small_jobs_take_little_memory() {
        for level in 1..=7 {
            let memory = ideal_settings(workload(level, 1 << 20)).memory();

            assert!(memory <= 512 * MIB, "level {level} takes {} MiB", memory / MIB);
        }
    }
}
