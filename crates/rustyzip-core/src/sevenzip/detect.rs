//! Tells which filter makes a file easier to pack.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use super::filter::Filter;
use crate::source::SourceEntry;

/// Files with other extensions are not looked into, which would take time. Those without any
/// are, because programs for Linux and macOS have none.
const EXTENSIONS: [&str; 19] = [
    "acm", "ax", "bin", "cpl", "dll", "drv", "dylib", "efi", "elf", "exe", "node", "ocx", "pyd", "scr", "so", "sys",
    "vst3", "wav", "xll",
];
/// Filters gain next to nothing on smaller files.
const SMALLEST_FILE: u64 = 4 << 10;
const HEAD_SIZE: u64 = 4 << 10;

pub(crate) fn filter_for(source: &SourceEntry) -> Option<Filter> {
    let is_candidate = source.size >= SMALLEST_FILE && has_candidate_name(&source.archive_path);
    if !is_candidate {
        return None;
    }

    // Whoever packs the file tells the user when it cannot be read.
    let file = File::open(&source.disk_path).ok()?;
    let mut head = Vec::new();
    file.take(HEAD_SIZE).read_to_end(&mut head).ok()?;

    filter_for_head(&head)
}

fn has_candidate_name(path: &str) -> bool {
    let Some(extension) = Path::new(path).extension().and_then(|extension| extension.to_str()) else {
        return true;
    };

    let is_version_number = extension.bytes().all(|byte| byte.is_ascii_digit());

    is_version_number || EXTENSIONS.iter().any(|candidate| candidate.eq_ignore_ascii_case(extension))
}

fn filter_for_head(head: &[u8]) -> Option<Filter> {
    match head {
        [b'M', b'Z', ..] => windows_program(head),
        [0x7F, b'E', b'L', b'F', ..] => linux_program(head),
        [0xCE | 0xCF, 0xFA, 0xED, 0xFE, ..] => mac_program(head),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => wave_sound(head),
        _ => None,
    }
}

fn windows_program(head: &[u8]) -> Option<Filter> {
    const HEADER_POSITION: usize = 0x3C;
    const SIGNATURE: u32 = u32::from_le_bytes(*b"PE\0\0");

    let header = number_at(head, HEADER_POSITION)? as usize;
    if number_at(head, header)? != SIGNATURE {
        return None;
    }

    match short_at(head, header + size_of_val(&SIGNATURE))? {
        0x014C | 0x8664 => Some(Filter::X86),
        0xAA64 => Some(Filter::Arm64),
        _ => None,
    }
}

fn linux_program(head: &[u8]) -> Option<Filter> {
    const PROGRAM: u16 = 2;
    const SHARED_LIBRARY: u16 = 3;

    let is_linked = matches!(short_at(head, 16)?, PROGRAM | SHARED_LIBRARY);

    match short_at(head, 18)? {
        3 | 62 if is_linked => Some(Filter::X86),
        183 if is_linked => Some(Filter::Arm64),
        _ => None,
    }
}

fn mac_program(head: &[u8]) -> Option<Filter> {
    match number_at(head, 4)? {
        0x0000_0007 | 0x0100_0007 => Some(Filter::X86),
        0x0100_000C => Some(Filter::Arm64),
        _ => None,
    }
}

fn wave_sound(head: &[u8]) -> Option<Filter> {
    const FIRST_CHUNK: usize = 12;
    const CHUNK_HEADER: usize = 8;
    const FORMAT_CHUNK: u32 = u32::from_le_bytes(*b"fmt ");
    const UNCOMPRESSED: u16 = 1;
    const EXTENDED: u16 = 0xFFFE;

    let mut chunk = FIRST_CHUNK;
    while number_at(head, chunk)? != FORMAT_CHUNK {
        chunk += CHUNK_HEADER + (number_at(head, chunk + 4)? as usize).next_multiple_of(2);
    }

    let format = chunk + CHUNK_HEADER;
    let encoding = match short_at(head, format)? {
        EXTENDED => short_at(head, format + 24)?,
        encoding => encoding,
    };
    let sample_bytes = short_at(head, format + 14)? / 8;
    let distance = short_at(head, format + 2)?.checked_mul(sample_bytes)?;

    match u8::try_from(distance) {
        Ok(distance @ 1..) if encoding == UNCOMPRESSED => Some(Filter::Delta { distance }),
        _ => None,
    }
}

fn short_at(head: &[u8], position: usize) -> Option<u16> {
    head.get(position..)?.first_chunk().map(|bytes| u16::from_le_bytes(*bytes))
}

fn number_at(head: &[u8], position: usize) -> Option<u32> {
    head.get(position..)?.first_chunk().map(|bytes| u32::from_le_bytes(*bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(parts: &[(usize, &[u8])]) -> Vec<u8> {
        let mut head = vec![0; 1024];

        for (position, bytes) in parts {
            head[*position..position + bytes.len()].copy_from_slice(bytes);
        }

        head
    }

    #[test]
    fn programs_are_told_apart_by_their_processor() {
        let windows =
            |machine: u16| head(&[(0, b"MZ"), (0x3C, &[0x80]), (0x80, b"PE\0\0"), (0x84, &machine.to_le_bytes())]);
        let linux = |kind: u8, machine: u8| head(&[(0, b"\x7FELF"), (16, &[kind]), (18, &[machine])]);
        let mac = |processor: u32| head(&[(0, &[0xCF, 0xFA, 0xED, 0xFE]), (4, &processor.to_le_bytes())]);

        assert_eq!(filter_for_head(&windows(0x8664)), Some(Filter::X86));
        assert_eq!(filter_for_head(&windows(0xAA64)), Some(Filter::Arm64));
        assert_eq!(filter_for_head(&windows(0x01C4)), None);
        assert_eq!(filter_for_head(&linux(3, 62)), Some(Filter::X86));
        assert_eq!(filter_for_head(&linux(1, 62)), None, "object files get larger");
        assert_eq!(filter_for_head(&linux(2, 183)), Some(Filter::Arm64));
        assert_eq!(filter_for_head(&mac(0x0100_0007)), Some(Filter::X86));
        assert_eq!(filter_for_head(&mac(0x0100_000C)), Some(Filter::Arm64));
        assert_eq!(filter_for_head(b"MZ"), None);
    }

    #[test]
    fn sound_is_filtered_by_the_size_of_a_moment() {
        let wave = |encoding: u16, channels: u8, bits: u8| {
            let encoding = encoding.to_le_bytes();
            head(&[
                (0, b"RIFF"),
                (8, b"WAVEJUNK\x03"),
                (24, b"fmt \x10"),
                (32, &[encoding[0], encoding[1], channels]),
                (46, &[bits]),
            ])
        };

        assert_eq!(filter_for_head(&wave(1, 2, 16)), Some(Filter::Delta { distance: 4 }));
        assert_eq!(filter_for_head(&wave(1, 1, 24)), Some(Filter::Delta { distance: 3 }));
        assert_eq!(filter_for_head(&wave(3, 2, 32)), None, "fractions do not profit");
        assert_eq!(filter_for_head(&wave(1, 0, 16)), None);
        assert_eq!(filter_for_head(b"RIFF\0\0\0\0WAVE"), None);
    }

    #[test]
    fn only_likely_files_are_looked_into() {
        for likely in ["bin/tool", "Setup.EXE", "lib/libz.so.1", "libz.so", "ding.wav"] {
            assert!(has_candidate_name(likely), "{likely}");
        }

        for unlikely in ["notes.txt", "photo.jpg", "data.archive"] {
            assert!(!has_candidate_name(unlikely), "{unlikely}");
        }
    }
}
