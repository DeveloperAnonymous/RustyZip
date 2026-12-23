//! Times as Windows stores them: in steps of 100 nanoseconds from the start of 1601 on.

use std::time::{Duration, SystemTime};

/// From the start of 1601 to that of 1970.
const WINDOWS_TO_UNIX_EPOCH: Duration = Duration::from_secs(11_644_473_600);
const NANOSECONDS_PER_TICK: u32 = 100;
const TICKS_PER_SECOND: u64 = 10_000_000;

/// `None` for a number that stands for no time. Windows reads it as a signed one, and refuses those
/// below zero.
pub(crate) fn system_time(file_time: u64) -> Option<SystemTime> {
    let is_valid = i64::try_from(file_time).is_ok();
    if !is_valid {
        return None;
    }

    let ticks = (file_time % TICKS_PER_SECOND) as u32;
    let since_1601 = Duration::new(file_time / TICKS_PER_SECOND, ticks * NANOSECONDS_PER_TICK);

    SystemTime::UNIX_EPOCH.checked_sub(WINDOWS_TO_UNIX_EPOCH)?.checked_add(since_1601)
}

pub(crate) fn file_time(time: SystemTime) -> u64 {
    let since_1601 = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after_1970) => WINDOWS_TO_UNIX_EPOCH + after_1970,
        Err(error) => WINDOWS_TO_UNIX_EPOCH.saturating_sub(error.duration()),
    };

    (since_1601.as_nanos() / u128::from(NANOSECONDS_PER_TICK)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_count_from_1601() {
        let second = 10_000_000;
        assert_eq!(file_time(SystemTime::UNIX_EPOCH), 116_444_736_000_000_000);
        assert_eq!(file_time(SystemTime::UNIX_EPOCH - Duration::from_secs(1)), 116_444_736_000_000_000 - second);
    }

    #[test]
    fn times_come_back_as_they_were() {
        for time in [0, 1, 116_444_736_000_000_000, 133_801_632_001_234_567] {
            assert_eq!(system_time(time).map(file_time), Some(time));
        }
    }

    #[test]
    fn a_time_beyond_all_calendars_is_none() {
        for time in [1 << 63, u64::MAX] {
            assert_eq!(system_time(time), None);
        }
    }
}
