use std::path::Path;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Local};
use rustyzip_core::format_size;

const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 60 * SECONDS_PER_MINUTE;
const MILLISECONDS_PER_SECOND: f64 = 1000.0;
/// Anything shorter would read "0.0 s".
const SHORTEST_IN_SECONDS: Duration = Duration::from_millis(100);
const THOUSAND: usize = 1000;
const PERCENT: f64 = 100.0;

pub fn format_modified(time: SystemTime) -> String {
    DateTime::<Local>::from(time).format("%-d %b %Y").to_string()
}

pub fn format_elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs_f64();

    if duration < SHORTEST_IN_SECONDS {
        return format!("{:.0} ms", (seconds * MILLISECONDS_PER_SECOND).ceil());
    }

    if duration.as_secs() < SECONDS_PER_MINUTE {
        return format!("{seconds:.1} s");
    }

    let total = duration.as_secs();
    let minutes = total % SECONDS_PER_HOUR / SECONDS_PER_MINUTE;

    match total / SECONDS_PER_HOUR {
        0 => format!("{minutes} min {} s", total % SECONDS_PER_MINUTE),
        hours => format!("{hours} h {minutes} min"),
    }
}

/// For a time that counts up or down: `13:48`, or `1:02:03` from an hour on.
pub fn format_clock(duration: Duration) -> String {
    let total = duration.as_secs();
    let minutes = total % SECONDS_PER_HOUR / SECONDS_PER_MINUTE;
    let seconds = total % SECONDS_PER_MINUTE;

    match total / SECONDS_PER_HOUR {
        0 => format!("{minutes}:{seconds:02}"),
        hours => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
}

pub fn format_speed(bytes_per_second: f64) -> String {
    format!("{}/s", format_size(bytes_per_second as u64))
}

pub fn format_percent(fraction: f64) -> String {
    format!("{:.0}%", fraction * PERCENT)
}

pub fn format_count(count: usize) -> String {
    if count < THOUSAND {
        return count.to_string();
    }

    format!("{},{:03}", format_count(count / THOUSAND), count % THOUSAND)
}

pub fn pluralize(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ => format!("{} {noun}s", format_count(count)),
    }
}

/// Ends a list that shows only the first `listed` of `count` items.
pub fn describe_rest(count: usize, listed: usize) -> Option<String> {
    (count > listed).then(|| format!("and {} more", format_count(count - listed)))
}

pub fn file_name(path: &Path) -> String {
    match path.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_jobs_show_their_milliseconds() {
        assert_eq!(format_elapsed(Duration::from_micros(300)), "1 ms");
        assert_eq!(format_elapsed(Duration::from_millis(45)), "45 ms");
        assert_eq!(format_elapsed(Duration::from_millis(100)), "0.1 s");
    }

    #[test]
    fn long_jobs_show_their_minutes_and_hours() {
        assert_eq!(format_elapsed(Duration::from_secs(125)), "2 min 5 s");
        assert_eq!(format_elapsed(Duration::from_secs(3599)), "59 min 59 s");
        assert_eq!(format_elapsed(Duration::from_secs(7545)), "2 h 5 min");
    }

    #[test]
    fn a_clock_shows_hours_only_when_there_are_any() {
        assert_eq!(format_clock(Duration::from_millis(5900)), "0:05");
        assert_eq!(format_clock(Duration::from_secs(13 * 60 + 48)), "13:48");
        assert_eq!(format_clock(Duration::from_secs(3599)), "59:59");
        assert_eq!(format_clock(Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn only_a_list_that_is_cut_short_has_a_rest() {
        assert_eq!(describe_rest(4, 4), None);
        assert_eq!(describe_rest(5, 4).unwrap(), "and 1 more");
        assert_eq!(describe_rest(100_000, 4).unwrap(), "and 99,996 more");
    }
}
