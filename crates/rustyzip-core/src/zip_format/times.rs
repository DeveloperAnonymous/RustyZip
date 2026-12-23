//! When the entries of an archive were changed. Each has a time in steps of two seconds, taken
//! from the clock on the wall where the archive was made. Most programs store the exact time too.

use std::io::{self, Read, Seek, SeekFrom};
use std::iter;
use std::time::{Duration, SystemTime};

use chrono::{Local, NaiveDateTime, TimeZone};
use zip::read::ZipFileEntry;

use crate::file_time::system_time;

/// Where a header in the directory has the lengths of the name and of the extra fields.
const LENGTHS_POSITION: u64 = 28;
const NAME_POSITION: u64 = 46;

const WINDOWS_TIMES: u16 = 0x000A;
const WINDOWS_RESERVED_BYTES: usize = 4;
/// Marks the times inside of the field, which may hold other things as well.
const WINDOWS_TIMES_INSIDE: u16 = 1;

const UNIX_TIMES: u16 = 0x5455;
const HAS_MODIFIED: u8 = 1;

/// Older programs for Unix and macOS store the time of the last access here, and then that of the
/// last change.
const OLD_UNIX_TIMES: u16 = 0x5855;
const OLD_MODIFIED_POSITION: usize = 4;

/// The exact time if `archive` has it, else the one from the clock on the wall.
pub(super) fn modified_time(entry: &ZipFileEntry, archive: &mut (impl Read + Seek)) -> io::Result<Option<SystemTime>> {
    let extra_fields = read_extra_fields(entry, archive)?;

    Ok(exact_time(&extra_fields).or_else(|| wall_clock_time(entry)))
}

/// Reads the extra fields of an entry from the directory. The zip library has them too, but only
/// gives them away after it has read the header in front of the data.
fn read_extra_fields(entry: &ZipFileEntry, archive: &mut (impl Read + Seek)) -> io::Result<Vec<u8>> {
    let header = entry.central_header_start();
    let mut lengths = [0; 4];
    archive.seek(SeekFrom::Start(header + LENGTHS_POSITION))?;
    archive.read_exact(&mut lengths)?;
    let [name_low, name_high, fields_low, fields_high] = lengths;
    let name_length = u16::from_le_bytes([name_low, name_high]);

    let mut fields = vec![0; usize::from(u16::from_le_bytes([fields_low, fields_high]))];
    archive.seek(SeekFrom::Start(header + NAME_POSITION + u64::from(name_length)))?;
    archive.read_exact(&mut fields)?;

    Ok(fields)
}

fn exact_time(extra_fields: &[u8]) -> Option<SystemTime> {
    let windows_time = field(extra_fields, WINDOWS_TIMES).and_then(windows_time);
    let unix_time = || field(extra_fields, UNIX_TIMES).and_then(unix_time);
    let old_unix_time = || field(extra_fields, OLD_UNIX_TIMES)?.get(OLD_MODIFIED_POSITION..).and_then(seconds);

    windows_time.or_else(unix_time).or_else(old_unix_time)
}

/// Zero stands for a time that is not known.
fn windows_time(data: &[u8]) -> Option<SystemTime> {
    let times = field(data.get(WINDOWS_RESERVED_BYTES..)?, WINDOWS_TIMES_INSIDE)?;
    let modified = u64::from_le_bytes(*times.first_chunk()?);

    Some(modified).filter(|time| *time > 0).and_then(system_time)
}

fn unix_time(data: &[u8]) -> Option<SystemTime> {
    let (flags, times) = data.split_first()?;
    let has_modified = flags & HAS_MODIFIED != 0;

    has_modified.then_some(times).and_then(seconds)
}

/// The time that is stored as seconds after the start of 1970.
fn seconds(data: &[u8]) -> Option<SystemTime> {
    let seconds = u32::from_le_bytes(*data.first_chunk()?);

    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(seconds)))
}

/// The data of the first field of a kind.
fn field(fields: &[u8], wanted: u16) -> Option<&[u8]> {
    split_fields(fields).find(|(kind, _)| *kind == wanted).map(|(_, data)| data)
}

/// The kind and the data of each field, up to one that is cut off.
fn split_fields(fields: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut rest = fields;

    iter::from_fn(move || {
        let (&[kind_low, kind_high, length_low, length_high], after) = rest.split_first_chunk()?;
        let length = u16::from_le_bytes([length_low, length_high]);
        let (data, after) = after.split_at_checked(usize::from(length))?;
        rest = after;

        Some((u16::from_le_bytes([kind_low, kind_high]), data))
    })
}

fn wall_clock_time(entry: &ZipFileEntry) -> Option<SystemTime> {
    let time = NaiveDateTime::try_from(entry.last_modified()?).ok()?;

    Some(Local.from_local_datetime(&time).earliest()?.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_time::file_time;

    const SECONDS: u64 = 1_700_000_000;
    const OTHER_SECONDS: u32 = 1_600_000_000;
    const NOT_KNOWN: u64 = 0;

    fn time_to_the_second() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(SECONDS)
    }

    fn time_to_the_tick() -> SystemTime {
        time_to_the_second() + Duration::from_nanos(123_456_700)
    }

    fn stored_field(kind: u16, data: &[u8]) -> Vec<u8> {
        [&kind.to_le_bytes()[..], &(data.len() as u16).to_le_bytes(), data].concat()
    }

    fn windows_field(modified: u64) -> Vec<u8> {
        let times = [modified, 1, 1].map(u64::to_le_bytes).concat();
        let something_else = stored_field(7, b"something");

        stored_field(WINDOWS_TIMES, &[vec![0; 4], something_else, stored_field(WINDOWS_TIMES_INSIDE, &times)].concat())
    }

    fn unix_field(flags: u8, seconds: u32) -> Vec<u8> {
        stored_field(UNIX_TIMES, &[&[flags][..], &seconds.to_le_bytes()].concat())
    }

    fn old_unix_field(modified: u32) -> Vec<u8> {
        stored_field(OLD_UNIX_TIMES, &[OTHER_SECONDS, modified].map(u32::to_le_bytes).concat())
    }

    #[test]
    fn every_kind_of_field_tells_the_time() {
        let unknown = stored_field(0xCAFE, b"unknown");
        let windows = windows_field(file_time(time_to_the_tick()));

        assert_eq!(exact_time(&[unknown.clone(), windows].concat()), Some(time_to_the_tick()));
        assert_eq!(
            exact_time(&[unknown, unix_field(HAS_MODIFIED, SECONDS as u32)].concat()),
            Some(time_to_the_second())
        );
        assert_eq!(exact_time(&old_unix_field(SECONDS as u32)), Some(time_to_the_second()));
    }

    #[test]
    fn the_most_exact_time_counts() {
        let windows = windows_field(file_time(time_to_the_tick()));
        let unix = unix_field(HAS_MODIFIED, OTHER_SECONDS);

        assert_eq!(exact_time(&[unix.clone(), windows.clone()].concat()), Some(time_to_the_tick()));
        assert_eq!(exact_time(&[windows, unix].concat()), Some(time_to_the_tick()));
    }

    #[test]
    fn times_that_are_not_known_are_passed_over() {
        let not_there = [windows_field(NOT_KNOWN), windows_field(u64::MAX), unix_field(0, OTHER_SECONDS)];

        for fields in &not_there {
            assert_eq!(exact_time(fields), None, "{fields:?}");
        }

        let known = unix_field(HAS_MODIFIED, SECONDS as u32);
        assert_eq!(exact_time(&[windows_field(NOT_KNOWN), known].concat()), Some(time_to_the_second()));
    }

    #[test]
    fn fields_that_are_cut_off_tell_nothing() {
        let fields = [windows_field(file_time(time_to_the_tick())), unix_field(1, 1), old_unix_field(1)];
        for field in &fields {
            for length in 0..field.len() {
                assert_eq!(exact_time(&field[..length]), None, "{length} bytes of {field:?}");
            }
        }

        for kind in [WINDOWS_TIMES, UNIX_TIMES, OLD_UNIX_TIMES] {
            assert_eq!(exact_time(&stored_field(kind, b"")), None);
            assert_eq!(exact_time(&stored_field(kind, b"\x01\x00\x00\x00")), None);
        }
    }
}
