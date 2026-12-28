//! Parsing of sizes (`10M`, `1.5GiB`) and ages (`30d`, `6m`) given on the command line.

use std::time::Duration;

/// Parses a byte count with an optional, case-insensitive unit.
///
/// `k`/`m`/`g`/`t` and `kB`/`MB`/... are decimal; `Ki`/`KiB`/`Mi`/... are binary.
pub(crate) fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let number = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = s[number.len()..].to_ascii_lowercase();
    let number = number.trim_end();
    let invalid = || format!("invalid size `{s}` (expected e.g. 500K, 10MB, 1.5GiB)");
    let too_large = || format!("size `{s}` is too large");

    let multiplier: u64 = match unit.as_str() {
        "" | "b" => 1,
        "k" | "kb" => 1_000,
        "m" | "mb" => 1_000_000,
        "g" | "gb" => 1_000_000_000,
        "t" | "tb" => 1_000_000_000_000,
        "ki" | "kib" => 1 << 10,
        "mi" | "mib" => 1 << 20,
        "gi" | "gib" => 1 << 30,
        "ti" | "tib" => 1 << 40,
        _ => return Err(invalid()),
    };

    // Whole numbers stay in integer arithmetic so that large values are exact.
    if let Ok(value) = number.parse::<u64>() {
        return value.checked_mul(multiplier).ok_or_else(too_large);
    }

    let value: f64 = number.parse().map_err(|_| invalid())?;
    if value.is_nan() {
        return Err(invalid());
    }
    if value < 0.0 {
        return Err(format!("size `{s}` must not be negative"));
    }
    let bytes = value * multiplier as f64;
    // `u64::MAX as f64` rounds up to 2^64, the first value that does not fit.
    if bytes >= u64::MAX as f64 {
        return Err(too_large());
    }
    Ok(bytes as u64)
}

/// Parses an age: a whole number followed by `h`, `d`, `w`, `m` (30 days) or `y` (365 days).
pub(crate) fn parse_age(s: &str) -> Result<Duration, String> {
    const HOUR: u64 = 60 * 60;
    const DAY: u64 = 24 * HOUR;

    let s = s.trim();
    let number = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let seconds: u64 = match s[number.len()..].to_ascii_lowercase().as_str() {
        "h" => HOUR,
        "d" => DAY,
        "w" => 7 * DAY,
        "m" => 30 * DAY,
        "y" => 365 * DAY,
        _ => 0,
    };
    match number.trim_end().parse::<u32>() {
        Ok(value) if seconds > 0 => Ok(Duration::from_secs(u64::from(value) * seconds)),
        _ => Err(format!(
            "invalid duration `{s}` (expected a whole number and a unit: 12h, 30d, 2w, 6m (months), 1y)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_with_decimal_and_binary_units() {
        for (input, expected) in [
            ("0", 0),
            ("1234", 1234),
            ("10B", 10),
            ("500k", 500_000),
            ("10M", 10_000_000),
            ("10mb", 10_000_000),
            ("10 MB", 10_000_000),
            ("1.5G", 1_500_000_000),
            ("2TB", 2_000_000_000_000),
            ("1Ki", 1024),
            ("10MiB", 10 * 1024 * 1024),
            ("1.5gib", 3 << 29),
            ("1TiB", 1 << 40),
            ("18446744073709551615", u64::MAX),
        ] {
            assert_eq!(parse_size(input), Ok(expected), "{input}");
        }
    }

    #[test]
    fn invalid_sizes_are_rejected() {
        for input in [
            "", "M", "NaN", "inf", "infinity", "-inf", "-1", "-5M", "10X", "10MBB", "1.2.3M", "10é",
        ] {
            assert!(parse_size(input).is_err(), "{input}");
        }
        for input in ["18446744073709551616", "99999999T", "1e30", "1e999"] {
            assert!(parse_size(input).unwrap_err().contains("too large"));
        }
        assert!(parse_size("-5M").unwrap_err().contains("negative"));
    }

    #[test]
    fn ages() {
        let days = |n: u64| Ok(Duration::from_secs(n * 86_400));
        assert_eq!(parse_age("12h"), Ok(Duration::from_secs(12 * 3600)));
        assert_eq!(parse_age("30d"), days(30));
        assert_eq!(parse_age("2W"), days(14));
        assert_eq!(parse_age("6m"), days(180));
        assert_eq!(parse_age("1y"), days(365));
        for input in ["", "d", "30", "-1d", "1.5d", "5min", "99999999999y"] {
            assert!(parse_age(input).is_err(), "{input}");
        }
    }
}
