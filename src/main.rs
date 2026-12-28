mod cache_paths;
mod report;
mod scan;
mod size;
mod tui;

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use globset::{Glob, GlobSet, GlobSetBuilder};

use report::{ColorChoice, OutputOptions};
use scan::{ReportKind, ScanOptions, SortKey};
use size::parse_age;
pub(crate) use size::parse_size;

const REPORT: &str = "Report (each implies --list)";
const FILTER: &str = "Filters (all but --min-size imply --list)";
const OUTPUT: &str = "Output (all but --limit imply --list)";
const WALK: &str = "Scanning (reports and the interactive explorer)";

const EXAMPLES: &str = "\
Examples:
  lff ~/Downloads                      Browse interactively
  lff --list -n 50 -s 100M ~           The 50 largest files of at least 100 MB
  lff --dirs -d 2 /var                 Largest directories, at most two levels down
  lff --types ~/Pictures               Which file types use the space
  lff -l -e mp4,mkv --older-than 1y ~  Videos not modified for a year, with details
  lff --all --exclude node_modules .   Files and directories, ignoring node_modules
  lff --dirs --json . | jq -r '.entries[].path'

Sizes: k, m, g, t (or kB, MB, ...) are decimal; KiB, MiB, GiB, TiB are binary.
Durations: h hours, d days, w weeks, m months (30 days), y years (365 days).";

/// Find the largest files and directories under a directory tree.
///
/// Starts an interactive explorer unless --list or a flag that implies it is given.
#[derive(Parser)]
#[command(name = "lff", version, about, after_help = EXAMPLES)]
struct Args {
    /// Directory to search
    #[arg(default_value = ".")]
    path: PathBuf,

    /// Print the largest files instead of launching the interactive file explorer
    #[arg(long, help_heading = REPORT)]
    list: bool,

    /// Rank directories by their recursive total instead of files
    #[arg(long, group = "kind", help_heading = REPORT)]
    dirs: bool,

    /// Rank files and directories together
    #[arg(long, group = "kind", help_heading = REPORT)]
    all: bool,

    /// Break the total down by file extension
    #[arg(long, group = "kind", help_heading = REPORT)]
    types: bool,

    /// Print only the totals
    #[arg(long, group = "kind", help_heading = REPORT)]
    summary: bool,

    /// Only show entries at least this big, e.g. 10M, 1.5GiB; with --types and --summary, only count such files
    #[arg(short = 's', long, value_name = "SIZE", default_value = "0", value_parser = parse_size, help_heading = FILTER)]
    min_size: u64,

    /// Only count files with these extensions (comma-separated, leading dot optional)
    #[arg(short, long, value_name = "EXT,...", value_delimiter = ',', value_parser = parse_extension, help_heading = FILTER)]
    ext: Vec<String>,

    /// Ignore entries whose name matches, including everything below them (repeatable)
    #[arg(long, value_name = "GLOB", value_parser = parse_glob, help_heading = FILTER)]
    exclude: Vec<Glob>,

    /// Only count files last modified longer ago than this, e.g. 30d, 6m, 1y
    #[arg(long, value_name = "DUR", value_parser = parse_age, help_heading = FILTER)]
    older_than: Option<Duration>,

    /// Only count files modified more recently than this, e.g. 12h, 2w
    #[arg(long, value_name = "DUR", value_parser = parse_age, help_heading = FILTER)]
    newer_than: Option<Duration>,

    /// Only show entries at most this many levels down; totals still include everything below
    #[arg(short = 'd', long, value_name = "N", help_heading = FILTER)]
    max_depth: Option<usize>,

    /// Number of results to show (no effect in the interactive explorer)
    #[arg(short = 'n', long, value_name = "N", default_value_t = 20, help_heading = OUTPUT)]
    limit: usize,

    /// Sort order [default: size]
    #[arg(long, value_name = "KEY", value_enum, help_heading = OUTPUT)]
    sort: Option<SortKey>,

    /// Reverse the sort order before applying --limit, e.g. to get the smallest or oldest entries
    #[arg(long, help_heading = OUTPUT)]
    reverse: bool,

    /// Also show on-disk size, modification time and type
    #[arg(short, long, help_heading = OUTPUT)]
    long: bool,

    /// Print sizes as plain byte counts
    #[arg(long, help_heading = OUTPUT)]
    bytes: bool,

    /// Print one JSON document
    #[arg(long, help_heading = OUTPUT)]
    json: bool,

    /// When to use colors [default: auto]
    #[arg(long, value_name = "WHEN", value_enum, help_heading = OUTPUT)]
    color: Option<ColorChoice>,

    /// Follow symlinks while walking
    #[arg(long, help_heading = WALK)]
    follow_links: bool,

    /// Do not cross into other file systems
    #[arg(short = 'x', long, help_heading = WALK)]
    one_file_system: bool,
}

impl Args {
    /// Whether to print a report: `--list`, or any flag the interactive explorer has no use for.
    fn wants_report(&self) -> bool {
        self.list
            || self.kind() != ReportKind::Files
            || !self.ext.is_empty()
            || !self.exclude.is_empty()
            || self.older_than.is_some()
            || self.newer_than.is_some()
            || self.max_depth.is_some()
            || self.sort.is_some()
            || self.reverse
            || self.long
            || self.bytes
            || self.json
            || self.color.is_some()
    }

    fn kind(&self) -> ReportKind {
        if self.dirs {
            ReportKind::Dirs
        } else if self.all {
            ReportKind::All
        } else if self.types {
            ReportKind::Types
        } else if self.summary {
            ReportKind::Summary
        } else {
            ReportKind::Files
        }
    }
}

fn parse_extension(s: &str) -> Result<String, String> {
    let s = s.trim();
    let extension = s.strip_prefix('.').unwrap_or(s);
    if extension.is_empty() {
        return Err("extension must not be empty".into());
    }
    Ok(extension.to_lowercase())
}

fn parse_glob(s: &str) -> Result<Glob, String> {
    // Only names are matched, so accept the common `target/` spelling but not real paths.
    let name = s.strip_suffix('/').unwrap_or(s);
    if name.is_empty() || name.contains('/') {
        return Err("must be a pattern for a single name, not a path".into());
    }
    Glob::new(name).map_err(|err| err.to_string())
}

/// The instant `age` ago.
fn cutoff(age: Option<Duration>) -> Result<Option<SystemTime>, String> {
    age.map(|age| {
        SystemTime::now()
            .checked_sub(age)
            .ok_or_else(|| "duration is too long".to_string())
    })
    .transpose()
}

fn fail(message: impl std::fmt::Display, code: u8) -> ExitCode {
    let _ = writeln!(io::stderr(), "error: {message}");
    ExitCode::from(code)
}

fn main() -> ExitCode {
    let args = Args::parse();

    if !args.wants_report() {
        if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
            return fail("interactive mode needs a terminal; use --list", 2);
        }
        let opts = tui::TuiOptions {
            root: args.path,
            min_size: args.min_size,
            follow_links: args.follow_links,
            one_file_system: args.one_file_system,
        };
        if let Err(err) = tui::run(opts) {
            return fail(err, 1);
        }
        return ExitCode::SUCCESS;
    }

    if args.types && args.sort == Some(SortKey::Modified) {
        Args::command()
            .error(
                ErrorKind::ArgumentConflict,
                "--types cannot be sorted by modification time",
            )
            .exit();
    }
    run_report(args)
}

fn run_report(args: Args) -> ExitCode {
    let kind = args.kind();
    let output = OutputOptions {
        json: args.json,
        long: args.long,
        bytes: args.bytes,
        color: args.color.unwrap_or(ColorChoice::Auto),
    };
    let (modified_before, modified_after) = match (cutoff(args.older_than), cutoff(args.newer_than))
    {
        (Ok(before), Ok(after)) => (before, after),
        (Err(err), _) | (_, Err(err)) => return fail(err, 2),
    };
    let exclude = match build_globs(args.exclude) {
        Ok(exclude) => exclude,
        Err(err) => return fail(err, 2),
    };
    let opts = ScanOptions {
        root: args.path,
        kind,
        min_size: args.min_size,
        limit: args.limit,
        follow_links: args.follow_links,
        one_file_system: args.one_file_system,
        extensions: args.ext,
        exclude,
        modified_before,
        modified_after,
        max_depth: args.max_depth,
        sort: args.sort.unwrap_or(SortKey::Size),
        reverse: args.reverse,
    };

    let scan = match scan::scan(&opts) {
        Ok(scan) => scan,
        Err(err) => return fail(format_args!("{}: {err}", opts.root.display()), 1),
    };
    match report::print(&scan, &opts, &output) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => fail(err, 1),
    }
}

fn build_globs(globs: Vec<Glob>) -> Result<GlobSet, globset::Error> {
    let mut builder = GlobSetBuilder::new();
    for glob in globs {
        builder.add(glob);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_definition_is_valid() {
        Args::command().debug_assert();
    }

    #[test]
    fn report_flags_imply_list() {
        let wants = |args: &[&str]| {
            Args::try_parse_from([&["lff"], args].concat())
                .unwrap_or_else(|err| panic!("{err}"))
                .wants_report()
        };
        assert!(!wants(&[]));
        assert!(!wants(&[
            "-s",
            "10M",
            "-n",
            "5",
            "--follow-links",
            "-x",
            "/tmp"
        ]));
        for args in [
            &["--list"][..],
            &["--dirs"],
            &["--types"],
            &["--json"],
            &["-l"],
            &["-e", "rs"],
            &["-d", "1"],
            &["--sort", "size"],
        ] {
            assert!(wants(args), "{args:?}");
        }
        assert!(Args::try_parse_from(["lff", "--dirs", "--all"]).is_err());
    }

    #[test]
    fn extensions_and_globs() {
        assert_eq!(parse_extension(".MP4"), Ok("mp4".into()));
        assert!(parse_extension(".").is_err());
        assert!(parse_glob("target/").is_ok());
        assert!(parse_glob("a/b").is_err());
        assert!(parse_glob("[").is_err());
    }
}
