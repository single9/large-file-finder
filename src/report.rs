//! Renders the result of a scan as aligned text or JSON.

use std::fmt::Write as _;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::MAIN_SEPARATOR;
use std::time::SystemTime;

use clap::ValueEnum;
use humansize::{DECIMAL, format_size};
use jiff::{Timestamp, tz::TimeZone};
use serde::Serialize;

use crate::scan::{ReportKind, Row, Scan, ScanOptions, SortKey, extension_of};

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub(crate) enum ColorChoice {
    /// Only on a terminal, and only if NO_COLOR is not set
    Auto,
    Always,
    Never,
}

pub(crate) struct OutputOptions {
    pub json: bool,
    pub long: bool,
    pub bytes: bool,
    pub color: ColorChoice,
}

const BAR_WIDTH: usize = 10;
const MAX_TYPE_WIDTH: usize = 12;

const PLAIN: &str = "";
const BOLD: &str = "1";
const DIM: &str = "2";
const GREEN: &str = "32";
const BLUE: &str = "34";
const CYAN: &str = "36";

/// Writes the report to stdout. A reader that went away early (`| head`) is not an error.
pub(crate) fn print(scan: &Scan, opts: &ScanOptions, output: &OutputOptions) -> io::Result<()> {
    let stdout = io::stdout();
    let is_terminal = stdout.is_terminal();
    let mut out = BufWriter::new(stdout.lock());

    let result = if output.json {
        write_json(&mut out, scan, opts)
    } else {
        let style = Style {
            color: match output.color {
                ColorChoice::Always => ansi_supported() || !is_terminal,
                ColorChoice::Never => false,
                ColorChoice::Auto => {
                    is_terminal
                        && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
                        && ansi_supported()
                }
            },
            bars: is_terminal,
            bytes: output.bytes,
        };
        write_text(&mut out, scan, opts, output.long, &style, is_terminal)
    };
    match result.and_then(|()| out.flush()) {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

/// Whether escape sequences work on this terminal; switches them on for Windows consoles.
pub(crate) fn ansi_supported() -> bool {
    #[cfg(windows)]
    {
        crossterm::ansi_support::supports_ansi()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

struct Style {
    color: bool,
    bars: bool,
    bytes: bool,
}

impl Style {
    fn paint(&self, code: &str, text: &str) -> String {
        if self.color && !code.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn size(&self, bytes: u64) -> String {
        if self.bytes {
            bytes.to_string()
        } else {
            format_size(bytes, DECIMAL)
        }
    }

    /// Like `size`, but with a unit even for raw byte counts.
    fn size_with_unit(&self, bytes: u64) -> String {
        if self.bytes {
            format!("{bytes} bytes")
        } else {
            format_size(bytes, DECIMAL)
        }
    }
}

struct Column {
    header: &'static str,
    align_right: bool,
    color: &'static str,
    cells: Vec<String>,
}

fn write_table(out: &mut impl Write, columns: &[Column], style: &Style) -> io::Result<()> {
    let widths: Vec<usize> = columns
        .iter()
        .map(|column| {
            let cells = column.cells.iter().map(|cell| cell.chars().count());
            cells.max().unwrap_or(0).max(column.header.len())
        })
        .collect();

    let mut write_line = |line: Option<usize>| {
        for (i, (column, &width)) in columns.iter().zip(&widths).enumerate() {
            let (text, color) = match line {
                Some(row) => (column.cells[row].as_str(), column.color),
                None => (column.header, BOLD),
            };
            let text = if column.align_right {
                format!("{text:>width$}")
            } else if i + 1 < columns.len() {
                format!("{text:<width$}")
            } else {
                text.to_string()
            };
            let gap = if i == 0 { "" } else { "  " };
            write!(out, "{gap}{}", style.paint(color, &text))?;
        }
        writeln!(out)
    };

    write_line(None)?;
    for row in 0..columns.first().map_or(0, |column| column.cells.len()) {
        write_line(Some(row))?;
    }
    Ok(())
}

fn write_text(
    out: &mut impl Write,
    scan: &Scan,
    opts: &ScanOptions,
    long: bool,
    style: &Style,
    is_terminal: bool,
) -> io::Result<()> {
    if opts.kind == ReportKind::Summary {
        return write_summary(out, scan, style);
    }

    if !scan.any_match {
        let what = match opts.kind {
            ReportKind::Dirs => "directories",
            ReportKind::All => "files or directories",
            _ => "files",
        };
        let _ = writeln!(io::stderr(), "no matching {what} found");
    } else if !(scan.rows.is_empty() && scan.types.is_empty()) {
        let columns = if opts.kind == ReportKind::Types {
            type_columns(scan, opts, long, style)
        } else {
            entry_columns(scan, opts, long, style)
        };
        write_table(out, &columns, style)?;
    }

    // Flush first so that the footer comes last even if both streams end up in one place.
    let footer = footer(scan, style);
    if is_terminal {
        writeln!(out, "{}", style.paint(DIM, &footer))
    } else {
        out.flush()?;
        let _ = writeln!(io::stderr(), "{footer}");
        Ok(())
    }
}

fn column<T>(
    header: &'static str,
    align_right: bool,
    color: &'static str,
    rows: &[T],
    cell: impl Fn(&T) -> String,
) -> Column {
    Column {
        header,
        align_right,
        color,
        cells: rows.iter().map(cell).collect(),
    }
}

/// The size, share and bar columns that every table starts with.
fn size_columns<T>(rows: &[T], total: u64, style: &Style, size: impl Fn(&T) -> u64) -> Vec<Column> {
    let mut columns = vec![
        column("SIZE", true, GREEN, rows, |row| style.size(size(row))),
        column("SHARE", true, PLAIN, rows, |row| {
            format!("{:.1}%", share(size(row), total) * 100.0)
        }),
    ];
    if style.bars {
        columns.push(column("", false, CYAN, rows, |row| {
            bar(share(size(row), total))
        }));
    }
    columns
}

fn entry_columns(scan: &Scan, opts: &ScanOptions, long: bool, style: &Style) -> Vec<Column> {
    let rows = &scan.rows;
    let mut columns = size_columns(rows, scan.totals.size, style, |row| row.size);
    // The column that the table is sorted by is always shown.
    if long || opts.sort == SortKey::Disk {
        columns.push(column("ON DISK", true, GREEN, rows, |row| {
            style.size(row.disk)
        }));
    }
    if long || opts.sort == SortKey::Modified {
        let zone = TimeZone::system();
        columns.push(column("MODIFIED", false, PLAIN, rows, |row| {
            row.modified
                .and_then(timestamp)
                .map(|time| {
                    let local = zone.to_datetime(time);
                    local.strftime("%Y-%m-%d %H:%M").to_string()
                })
                .unwrap_or_else(|| "-".into())
        }));
    }
    if long {
        if opts.kind != ReportKind::Files {
            columns.push(column("FILES", true, PLAIN, rows, |row| {
                group_digits(row.files)
            }));
        }
        columns.push(column("TYPE", false, CYAN, rows, |row| {
            if row.is_dir {
                "dir".into()
            } else {
                shorten(&type_label(extension_of(&row.path).as_deref()))
            }
        }));
    }
    let color = if opts.kind == ReportKind::Dirs {
        BLUE
    } else {
        PLAIN
    };
    columns.push(column("PATH", false, color, rows, |row| {
        let mut path = escape_control(&row.path.to_string_lossy());
        if row.is_dir && !path.ends_with(MAIN_SEPARATOR) {
            path.push(MAIN_SEPARATOR);
        }
        path
    }));
    columns
}

fn type_columns(scan: &Scan, opts: &ScanOptions, long: bool, style: &Style) -> Vec<Column> {
    let rows = &scan.types;
    let mut columns = size_columns(rows, scan.totals.size, style, |row| row.totals.size);
    if long || opts.sort == SortKey::Disk {
        columns.push(column("ON DISK", true, GREEN, rows, |row| {
            style.size(row.totals.disk)
        }));
    }
    columns.push(column("FILES", true, PLAIN, rows, |row| {
        group_digits(row.totals.files)
    }));
    columns.push(column("TYPE", false, CYAN, rows, |row| {
        type_label(row.extension.as_deref())
    }));
    columns
}

fn write_summary(out: &mut impl Write, scan: &Scan, style: &Style) -> io::Result<()> {
    let largest = match &scan.largest {
        Some(row) => format!(
            "{}  {}",
            style.size_with_unit(row.size),
            escape_control(&row.path.to_string_lossy())
        ),
        None => "-".into(),
    };
    for (label, value) in [
        ("Files", group_digits(scan.totals.files)),
        ("Directories", group_digits(scan.dirs)),
        ("Total size", style.size_with_unit(scan.totals.size)),
        ("On disk", style.size_with_unit(scan.totals.disk)),
        ("Skipped", group_digits(scan.errors)),
        ("Largest file", largest),
        ("Elapsed", format!("{:.1}s", scan.elapsed.as_secs_f64())),
    ] {
        writeln!(
            out,
            "{}  {value}",
            style.paint(BOLD, &format!("{label:<12}"))
        )?;
    }
    Ok(())
}

fn footer(scan: &Scan, style: &Style) -> String {
    let plural = |n: u64, one: &'static str, many: &'static str| if n == 1 { one } else { many };
    let mut footer = format!(
        "{} {} · {} {} · {} total",
        group_digits(scan.totals.files),
        plural(scan.totals.files, "file", "files"),
        group_digits(scan.dirs),
        plural(scan.dirs, "dir", "dirs"),
        style.size_with_unit(scan.totals.size),
    );
    if scan.errors > 0 {
        let _ = write!(footer, " · {} skipped", group_digits(scan.errors));
    }
    let _ = write!(footer, " · {:.1}s", scan.elapsed.as_secs_f64());
    footer
}

fn share(size: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        size as f64 / total as f64
    }
}

fn bar(share: f64) -> String {
    let filled = ((share * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
    "█".repeat(filled) + &"░".repeat(BAR_WIDTH - filled)
}

fn type_label(extension: Option<&str>) -> String {
    extension.map_or_else(|| "(none)".into(), escape_control)
}

fn shorten(text: &str) -> String {
    if text.chars().count() <= MAX_TYPE_WIDTH {
        return text.to_string();
    }
    text.chars().take(MAX_TYPE_WIDTH - 1).chain(['…']).collect()
}

/// `1234567` becomes `1,234,567`.
pub(crate) fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// Keeps line breaks and escape sequences in file names from garbling the output.
pub(crate) fn escape_control(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            escaped.extend(c.escape_default());
        } else {
            escaped.push(c);
        }
    }
    escaped
}

fn timestamp(time: SystemTime) -> Option<Timestamp> {
    Timestamp::try_from(time).ok()
}

#[derive(Serialize)]
struct JsonReport<'a> {
    report: &'static str,
    root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    entries: Option<Vec<JsonEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    types: Option<Vec<JsonType<'a>>>,
    summary: JsonSummary,
}

#[derive(Serialize)]
struct JsonEntry {
    path: String,
    #[serde(rename = "type")]
    kind: &'static str,
    extension: Option<String>,
    size: u64,
    disk_size: u64,
    share: f64,
    files: u64,
    modified: Option<String>,
}

#[derive(Serialize)]
struct JsonType<'a> {
    extension: Option<&'a str>,
    size: u64,
    disk_size: u64,
    share: f64,
    files: u64,
}

#[derive(Serialize)]
struct JsonSummary {
    files: u64,
    directories: u64,
    size: u64,
    disk_size: u64,
    errors: u64,
    largest_file: Option<JsonEntry>,
    elapsed_seconds: f64,
}

fn json_entry(row: &Row, total: u64) -> JsonEntry {
    JsonEntry {
        path: row.path.to_string_lossy().into_owned(),
        kind: if row.is_dir { "dir" } else { "file" },
        extension: if row.is_dir {
            None
        } else {
            extension_of(&row.path)
        },
        size: row.size,
        disk_size: row.disk,
        share: share(row.size, total),
        files: row.files,
        modified: row
            .modified
            .and_then(timestamp)
            .map(|time| format!("{time:.0}")),
    }
}

fn write_json(out: &mut impl Write, scan: &Scan, opts: &ScanOptions) -> io::Result<()> {
    let total = scan.totals.size;
    let entries = || Some(scan.rows.iter().map(|row| json_entry(row, total)).collect());
    let types = || {
        let types = scan.types.iter().map(|row| JsonType {
            extension: row.extension.as_deref(),
            size: row.totals.size,
            disk_size: row.totals.disk,
            share: share(row.totals.size, total),
            files: row.totals.files,
        });
        Some(types.collect())
    };
    let (report, entries, types) = match opts.kind {
        ReportKind::Files => ("files", entries(), None),
        ReportKind::Dirs => ("dirs", entries(), None),
        ReportKind::All => ("all", entries(), None),
        ReportKind::Types => ("types", None, types()),
        ReportKind::Summary => ("summary", None, None),
    };
    let document = JsonReport {
        report,
        root: opts.root.to_string_lossy().into_owned(),
        entries,
        types,
        summary: JsonSummary {
            files: scan.totals.files,
            directories: scan.dirs,
            size: total,
            disk_size: scan.totals.disk,
            errors: scan.errors,
            largest_file: scan.largest.as_ref().map(|row| json_entry(row, total)),
            elapsed_seconds: scan.elapsed.as_secs_f64(),
        },
    };
    serde_json::to_writer_pretty(&mut *out, &document)?;
    writeln!(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_are_grouped() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1000), "1,000");
        assert_eq!(group_digits(1234567), "1,234,567");
    }

    #[test]
    fn bars_have_a_fixed_width() {
        assert_eq!(bar(0.0), "░░░░░░░░░░");
        assert_eq!(bar(0.5), "█████░░░░░");
        // The second name of a hard link can push a share above 100%.
        assert_eq!(bar(2.0), "██████████");
        assert_eq!(share(5, 0), 0.0);
    }

    #[test]
    fn control_characters_are_escaped() {
        assert_eq!(escape_control("a\nb\x1b[31m é"), "a\\nb\\u{1b}[31m é");
    }

    #[test]
    fn timestamps_are_rfc3339_utc() {
        let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_700_000_000_900);
        let formatted = format!("{:.0}", timestamp(time).unwrap());
        assert_eq!(formatted, "2023-11-14T22:13:20Z");
    }

    #[test]
    fn table_columns_are_aligned() {
        let rows = [("1 B", "a"), ("100 kB", "b c")];
        let columns = [
            column("SIZE", true, GREEN, &rows, |row| row.0.into()),
            column("PATH", false, PLAIN, &rows, |row| row.1.into()),
        ];
        let mut style = Style {
            color: false,
            bars: false,
            bytes: false,
        };
        let mut out = Vec::new();
        write_table(&mut out, &columns, &style).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "  SIZE  PATH\n   1 B  a\n100 kB  b c\n"
        );

        style.color = true;
        assert_eq!(style.paint(GREEN, "x"), "\x1b[32mx\x1b[0m");
    }
}
