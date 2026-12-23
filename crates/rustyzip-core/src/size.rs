use crate::error::{Error, Result};

const UNITS: [(char, u64); 4] = [('K', 1 << 10), ('M', 1 << 20), ('G', 1 << 30), ('T', 1 << 40)];
const DISPLAY_UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
const UNIT_STEP: f64 = 1024.0;

/// Reads a byte count as 7-Zip writes it: `4096`, `64K`, `100M`, `4G`, `1T` (binary units).
pub fn parse_size(text: &str) -> Result<u64> {
    let text = text.trim();
    let invalid = || Error::InvalidOption(format!("'{text}' is not a size like 64K, 100M or 4G"));
    let last = text.chars().last().ok_or_else(invalid)?.to_ascii_uppercase();
    let (digits, multiplier) = match UNITS.iter().find(|(unit, _)| *unit == last) {
        Some((_, multiplier)) => (&text[..text.len() - 1], *multiplier),
        None => (text.trim_end_matches(['b', 'B']), 1),
    };
    let count: u64 = digits.trim().parse().map_err(|_| invalid())?;

    count.checked_mul(multiplier).ok_or_else(invalid)
}

pub fn format_size(bytes: u64) -> String {
    match in_largest_unit(bytes) {
        (_, 0) => format!("{bytes} B"),
        (value, unit) => format!("{value:.1} {}", DISPLAY_UNITS[unit]),
    }
}

/// For sizes that are mostly round, such as those of dictionaries: 64 MiB, 3.75 GiB.
pub fn format_round_size(bytes: u64) -> String {
    let (value, unit) = in_largest_unit(bytes);
    let digits = format!("{value:.2}");
    let digits = digits.trim_end_matches('0').trim_end_matches('.');

    format!("{digits} {}", DISPLAY_UNITS[unit])
}

/// The size in the largest unit that it fills, and which one that is.
fn in_largest_unit(bytes: u64) -> (f64, usize) {
    let mut value = bytes as f64;
    let mut unit = 0;

    while value >= UNIT_STEP && unit < DISPLAY_UNITS.len() - 1 {
        value /= UNIT_STEP;
        unit += 1;
    }

    (value, unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_units() {
        assert_eq!(parse_size("4096").unwrap(), 4096);
        assert_eq!(parse_size("64k").unwrap(), 64 << 10);
        assert_eq!(parse_size("100M").unwrap(), 100 << 20);
        assert_eq!(parse_size("4G").unwrap(), 4 << 30);
        assert!(parse_size("ten").is_err());
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KiB");
    }

    #[test]
    fn round_sizes_have_no_empty_decimals() {
        for (bytes, text) in
            [(100, "100 B"), (64 << 10, "64 KiB"), (1 << 30, "1 GiB"), (3 << 29, "1.5 GiB"), (3840 << 20, "3.75 GiB")]
        {
            assert_eq!(format_round_size(bytes), text);
        }
    }
}
