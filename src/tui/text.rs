//! Fitting text into terminal cells, and formatting sizes and times.

use std::path::Path;
use std::time::{Duration, SystemTime};

use humansize::{DECIMAL, format_size};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::model::Size;

pub fn width(s: &str) -> usize {
    s.width()
}

fn char_width(c: char) -> usize {
    c.width().unwrap_or(0)
}

/// File names may contain control characters or bidirectional overrides that
/// would hide what the name really is; make them visible.
pub fn clean(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            c if c.is_control() => '\u{fffd}',
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                '\u{fffd}'
            }
            c => c,
        })
        .collect()
}

pub fn show_path(path: &Path) -> String {
    let text = clean(&path.to_string_lossy());
    // `canonicalize` on Windows returns verbatim paths; the prefix is noise.
    match text.strip_prefix(r"\\?\") {
        Some(rest) if cfg!(windows) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.to_string(),
        },
        _ => text,
    }
}

/// Longest prefix that fits in `max` cells.
pub fn head(s: &str, max: usize) -> &str {
    let mut used = 0;
    for (i, c) in s.char_indices() {
        used += char_width(c);
        if used > max {
            return &s[..i];
        }
    }
    s
}

/// Longest suffix that fits in `max` cells.
pub fn tail(s: &str, max: usize) -> &str {
    let mut used = 0;
    for (i, c) in s.char_indices().rev() {
        used += char_width(c);
        if used > max {
            return &s[i + c.len_utf8()..];
        }
    }
    s
}

/// Shortens in the middle, keeping the start and the extension readable.
pub fn truncate_middle(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let room = max - 1;
    let start = head(s, room.div_ceil(2));
    format!("{start}…{}", tail(s, room - width(start).min(room)))
}

pub fn truncate_end(s: &str, max: usize) -> String {
    if width(s) <= max {
        s.to_string()
    } else if max == 0 {
        String::new()
    } else {
        format!("{}…", head(s, max - 1))
    }
}

pub fn pad_right(s: &str, to: usize) -> String {
    format!("{s}{}", " ".repeat(to.saturating_sub(width(s))))
}

pub fn pad_left(s: &str, to: usize) -> String {
    format!("{}{s}", " ".repeat(to.saturating_sub(width(s))))
}

/// Breaks at exactly `max` cells; nothing is lost.
pub fn wrap(s: &str, max: usize) -> Vec<String> {
    let max = max.max(2); // room for one wide character
    let mut lines = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let line = head(rest, max);
        lines.push(line.to_string());
        rest = &rest[line.len()..];
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub fn bytes(n: u64) -> String {
    format_size(n, DECIMAL)
}

pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn plural(n: usize, one: &str) -> String {
    format!("{} {one}{}", count(n as u64), if n == 1 { "" } else { "s" })
}

/// How a single item's size reads in a sentence.
pub fn size_phrase(size: Size) -> String {
    match size {
        Size::Known(n) => bytes(n),
        Size::Pending(0) => "calculating…".into(),
        Size::Pending(n) | Size::Partial(n) => format!("at least {}", bytes(n)),
        Size::Denied | Size::Skipped => "size unknown".into(),
    }
}

/// Compact form for the list, at most 10 cells for real-world sizes.
pub fn size_cell(size: Size) -> String {
    match size {
        Size::Known(n) => bytes(n),
        Size::Pending(0) => "…".into(),
        Size::Pending(n) => format!("{}…", bytes(n)),
        Size::Partial(n) => format!("{}+", bytes(n)),
        Size::Denied => "no access".into(),
        Size::Skipped => "skipped".into(),
    }
}

pub fn ago(time: SystemTime, now: SystemTime) -> String {
    const MIN: u64 = 60;
    const HOUR: u64 = 60 * MIN;
    const DAY: u64 = 24 * HOUR;
    let secs = now.duration_since(time).unwrap_or(Duration::ZERO).as_secs();
    match secs {
        s if s < MIN => "just now".into(),
        s if s < HOUR => format!("{}m ago", s / MIN),
        s if s < DAY => format!("{}h ago", s / HOUR),
        s if s < 14 * DAY => format!("{}d ago", s / DAY),
        s if s < 60 * DAY => format!("{}w ago", s / (7 * DAY)),
        s if s < 365 * DAY => format!("{}mo ago", s / (30 * DAY)),
        s => format!("{}y ago", s / (365 * DAY)),
    }
}

/// `YYYY-MM-DD HH:MM UTC`, without pulling in a date library.
pub fn timestamp(time: SystemTime) -> String {
    let secs = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_counts_cells_not_characters() {
        assert_eq!(truncate_middle("short", 10), "short");
        assert_eq!(truncate_middle("abcdefghij.txt", 9), "abcd….txt");
        for max in 0..14 {
            for s in ["資料夾名稱很長.tar.gz", "abcdefghijklmnopq", "é中é中é中é中"] {
                assert!(width(&truncate_middle(s, max)) <= max);
                assert!(width(&truncate_end(s, max)) <= max);
            }
        }
    }

    #[test]
    fn wrapping_loses_nothing() {
        let s = "/資料/a/b/long-name-here";
        let lines = wrap(s, 7);
        assert!(lines.iter().all(|l| width(l) <= 7));
        assert_eq!(lines.concat(), s);
    }

    #[test]
    fn hidden_characters_are_made_visible() {
        assert_eq!(clean("a\x1b[31m\u{202e}b"), "a\u{fffd}[31m\u{fffd}b");
    }

    #[test]
    fn formats_times() {
        let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(timestamp(at(0)), "1970-01-01 00:00 UTC");
        assert_eq!(timestamp(at(1_709_210_096)), "2024-02-29 12:34 UTC");
        assert_eq!(ago(at(0), at(30)), "just now");
        assert_eq!(ago(at(0), at(7200)), "2h ago");
        assert_eq!(ago(at(100), at(0)), "just now");
        assert_eq!(ago(at(0), at(400 * 86_400)), "1y ago");
        assert_eq!(count(1_234_567), "1,234,567");
    }
}
