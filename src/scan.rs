//! Walks a directory tree once and collects everything a report needs.
//!
//! Only the best `limit` entries are kept in memory; totals are accumulated while walking.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs::Metadata;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use clap::ValueEnum;
use globset::GlobSet;
use humansize::{DECIMAL, format_size};
use walkdir::{DirEntry, WalkDir};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ReportKind {
    Files,
    Dirs,
    All,
    Types,
    Summary,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub(crate) enum SortKey {
    /// Apparent size, largest first
    Size,
    /// On-disk size, largest first
    Disk,
    /// File name, A to Z
    Name,
    /// Modification time, newest first
    Modified,
}

pub(crate) struct ScanOptions {
    pub root: PathBuf,
    pub kind: ReportKind,
    pub min_size: u64,
    pub limit: usize,
    pub follow_links: bool,
    pub one_file_system: bool,
    /// Lowercase, without the leading dot. Empty means every file.
    pub extensions: Vec<String>,
    pub exclude: GlobSet,
    /// Only count files modified before this instant.
    pub modified_before: Option<SystemTime>,
    /// Only count files modified after this instant.
    pub modified_after: Option<SystemTime>,
    pub max_depth: Option<usize>,
    pub sort: SortKey,
    pub reverse: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub disk: u64,
    pub modified: Option<SystemTime>,
    /// Number of files below a directory; 1 for a file.
    pub files: u64,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Totals {
    pub files: u64,
    pub size: u64,
    pub disk: u64,
}

impl Totals {
    fn add(&mut self, other: Totals) {
        self.files += other.files;
        self.size = self.size.saturating_add(other.size);
        self.disk = self.disk.saturating_add(other.disk);
    }
}

pub(crate) struct TypeRow {
    /// Lowercase extension; `None` for files without one.
    pub extension: Option<String>,
    pub totals: Totals,
}

pub(crate) struct Scan {
    /// The best `limit` files and/or directories in display order.
    pub rows: Vec<Row>,
    /// The best `limit` extensions in display order.
    pub types: Vec<TypeRow>,
    /// Whether anything matched, even if `limit` cut it off.
    pub any_match: bool,
    pub totals: Totals,
    /// Directories visited, not counting the root.
    pub dirs: u64,
    /// Entries that could not be read.
    pub errors: u64,
    pub largest: Option<Row>,
    pub elapsed: Duration,
}

/// The display order: `Less` means "shown first".
#[derive(Clone, Copy)]
struct Order {
    key: SortKey,
    reverse: bool,
}

impl Order {
    fn directed(self, ordering: Ordering) -> Ordering {
        if self.reverse {
            ordering.reverse()
        } else {
            ordering
        }
    }

    fn rows(self, a: &Row, b: &Row) -> Ordering {
        let ordering = match self.key {
            SortKey::Size => b.size.cmp(&a.size),
            SortKey::Disk => b.disk.cmp(&a.disk),
            SortKey::Name => a.path.file_name().cmp(&b.path.file_name()),
            SortKey::Modified => b.modified.cmp(&a.modified),
        };
        // Ties are always broken by path so that the output is deterministic.
        self.directed(ordering).then_with(|| a.path.cmp(&b.path))
    }

    fn types(self, a: &TypeRow, b: &TypeRow) -> Ordering {
        let ordering = match self.key {
            SortKey::Disk => b.totals.disk.cmp(&a.totals.disk),
            SortKey::Name => a.extension.cmp(&b.extension),
            SortKey::Size | SortKey::Modified => b.totals.size.cmp(&a.totals.size),
        };
        self.directed(ordering)
            .then_with(|| a.extension.cmp(&b.extension))
    }
}

struct Ranked {
    row: Row,
    order: Order,
}

impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        self.order.rows(&self.row, &other.row)
    }
}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Ranked {}

/// Keeps the first `limit` rows of the display order; the heap's top is the worst one kept.
struct TopRows {
    heap: BinaryHeap<Ranked>,
    limit: usize,
    order: Order,
    any: bool,
}

impl TopRows {
    fn new(limit: usize, order: Order) -> Self {
        Self {
            heap: BinaryHeap::new(),
            limit,
            order,
            any: false,
        }
    }

    fn push(&mut self, row: Row) {
        self.any = true;
        let ranked = Ranked {
            row,
            order: self.order,
        };
        if self.heap.len() < self.limit {
            self.heap.push(ranked);
        } else if let Some(mut worst) = self.heap.peek_mut()
            && ranked < *worst
        {
            *worst = ranked;
        }
    }

    fn into_sorted(self) -> Vec<Row> {
        self.heap
            .into_sorted_vec()
            .into_iter()
            .map(|ranked| ranked.row)
            .collect()
    }
}

/// A directory whose contents are still being walked.
struct OpenDir {
    path: PathBuf,
    depth: usize,
    modified: Option<SystemTime>,
    totals: Totals,
}

/// A throttled one-line progress display on stderr, active only on a terminal.
struct Progress {
    enabled: bool,
    visible: bool,
    last: Instant,
}

impl Progress {
    const INTERVAL: Duration = Duration::from_millis(150);

    fn new() -> Self {
        Self {
            enabled: io::stderr().is_terminal() && crate::report::ansi_supported(),
            visible: false,
            last: Instant::now(),
        }
    }

    fn update(&mut self, totals: &Totals) {
        if !self.enabled || self.last.elapsed() < Self::INTERVAL {
            return;
        }
        self.last = Instant::now();
        self.visible = true;
        let mut stderr = io::stderr().lock();
        let _ = write!(
            stderr,
            "\r\x1b[Kscanning: {} files, {}",
            crate::report::group_digits(totals.files),
            format_size(totals.size, DECIMAL)
        );
        let _ = stderr.flush();
    }

    fn clear(&mut self) {
        if std::mem::take(&mut self.visible) {
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[K");
            let _ = stderr.flush();
        }
    }

    fn warn(&mut self, message: &str) {
        self.clear();
        let _ = writeln!(
            io::stderr(),
            "warning: {}",
            crate::report::escape_control(message)
        );
    }
}

/// Lowercase extension of a path, without the dot.
pub(crate) fn extension_of(path: &Path) -> Option<String> {
    let extension = path.extension()?.to_string_lossy().to_lowercase();
    (!extension.is_empty()).then_some(extension)
}

/// Whether the file name ends in one of `extensions`; also handles `tar.gz`.
fn has_extension(path: &Path, extensions: &[String]) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = name.to_string_lossy().to_lowercase();
    extensions.iter().any(|extension| {
        name.strip_suffix(extension.as_str())
            .and_then(|stem| stem.strip_suffix('.'))
            .is_some_and(|stem| !stem.is_empty())
    })
}

#[cfg(unix)]
pub(crate) fn disk_size(metadata: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
pub(crate) fn disk_size(metadata: &Metadata) -> u64 {
    metadata.len()
}

/// Recognises files that were already counted under another name.
#[derive(Default)]
pub(crate) struct SeenFiles {
    ids: HashSet<(u64, u64)>,
}

impl SeenFiles {
    /// Returns `true` the first time a file is seen. A file is only remembered if it can turn up
    /// again.
    pub(crate) fn first_visit(&mut self, metadata: &Metadata, follow_links: bool) -> bool {
        repeatable_id(metadata, follow_links).is_none_or(|id| self.ids.insert(id))
    }
}

/// Identifies a file that can turn up again under another name: through another hard link, or
/// through any symlink when those are followed.
#[cfg(unix)]
pub(crate) fn repeatable_id(metadata: &Metadata, follow_links: bool) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    (metadata.nlink() > 1 || follow_links).then(|| (metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
pub(crate) fn repeatable_id(_metadata: &Metadata, _follow_links: bool) -> Option<(u64, u64)> {
    None
}

#[cfg(target_os = "linux")]
const PSEUDO_FS: [&str; 4] = ["proc", "sys", "dev", "run"];

/// Whether the canonical path `target` is in /proc, /sys, /dev or /run while `root` is not.
#[cfg(target_os = "linux")]
pub(crate) fn is_pseudo_fs_outside(root: &Path, target: &Path) -> bool {
    PSEUDO_FS.iter().any(|name| {
        let pseudo = Path::new("/").join(name);
        target.starts_with(&pseudo) && !root.starts_with(&pseudo)
    })
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn is_pseudo_fs_outside(_root: &Path, _target: &Path) -> bool {
    false
}

/// Whether `entry` leads from a normal root into /proc, /sys, /dev or /run.
#[cfg(target_os = "linux")]
pub(crate) fn enters_pseudo_fs(root: &Path, entry: &DirEntry, follow_links: bool) -> bool {
    let named_like_one = || PSEUDO_FS.iter().any(|name| entry.file_name() == *name);

    if entry.depth() == 1 && root == Path::new("/") {
        return named_like_one();
    }
    if follow_links && (entry.path_is_symlink() || named_like_one()) {
        let target = entry.path().canonicalize();
        return target.is_ok_and(|target| is_pseudo_fs_outside(root, &target));
    }
    false
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn enters_pseudo_fs(_root: &Path, _entry: &DirEntry, _follow_links: bool) -> bool {
    false
}

struct Collector<'a> {
    opts: &'a ScanOptions,
    top: TopRows,
    types: HashMap<Option<String>, Totals>,
    totals: Totals,
    largest: Option<Row>,
    /// Ancestors of the current entry; only maintained when directories are reported.
    open_dirs: Vec<OpenDir>,
    seen: SeenFiles,
}

impl Collector<'_> {
    fn reports_dirs(&self) -> bool {
        matches!(self.opts.kind, ReportKind::Dirs | ReportKind::All)
    }

    fn within_depth(&self, depth: usize) -> bool {
        self.opts.max_depth.is_none_or(|max| depth <= max)
    }

    /// Whether some files are left out, so that a directory without files is just noise.
    fn filters_files(&self) -> bool {
        !self.opts.extensions.is_empty()
            || self.opts.modified_before.is_some()
            || self.opts.modified_after.is_some()
    }

    fn accepts_file(&self, path: &Path, size: u64, modified: Option<SystemTime>) -> bool {
        let opts = self.opts;
        // Aggregated reports have no per-file rows, so there the size limit selects files.
        if matches!(opts.kind, ReportKind::Types | ReportKind::Summary) && size < opts.min_size {
            return false;
        }
        opts.modified_before
            .is_none_or(|limit| modified.is_some_and(|time| time < limit))
            && opts
                .modified_after
                .is_none_or(|limit| modified.is_some_and(|time| time > limit))
            && (opts.extensions.is_empty() || has_extension(path, &opts.extensions))
    }

    fn add_file(&mut self, path: PathBuf, depth: usize, metadata: &Metadata) {
        let size = metadata.len();
        let modified = metadata.modified().ok();
        if !self.accepts_file(&path, size, modified) {
            return;
        }

        let file = Totals {
            files: 1,
            size,
            disk: disk_size(metadata),
        };
        if self.seen.first_visit(metadata, self.opts.follow_links) {
            self.totals.add(file);
            if let Some(dir) = self.open_dirs.last_mut() {
                dir.totals.add(file);
            }
            if self.opts.kind == ReportKind::Types {
                self.types.entry(extension_of(&path)).or_default().add(file);
            }
        }

        let row = Row {
            path,
            is_dir: false,
            size,
            disk: file.disk,
            modified,
            files: 1,
        };
        if self.largest.as_ref().is_none_or(|best| size > best.size) {
            self.largest = Some(row.clone());
        }
        if matches!(self.opts.kind, ReportKind::Files | ReportKind::All)
            && size >= self.opts.min_size
            && self.within_depth(depth)
        {
            self.top.push(row);
        }
    }

    /// Finishes every open directory at `depth` or deeper, adding its totals to its parent.
    fn close_dirs(&mut self, depth: usize) {
        while let Some(dir) = self.open_dirs.pop_if(|dir| dir.depth >= depth) {
            if let Some(parent) = self.open_dirs.last_mut() {
                parent.totals.add(dir.totals);
            }
            if dir.depth > 0
                && self.within_depth(dir.depth)
                && dir.totals.size >= self.opts.min_size
                && !(dir.totals.files == 0 && self.filters_files())
            {
                self.top.push(Row {
                    path: dir.path,
                    is_dir: true,
                    size: dir.totals.size,
                    disk: dir.totals.disk,
                    modified: dir.modified,
                    files: dir.totals.files,
                });
            }
        }
    }
}

/// Walks the tree. Fails only if the root itself cannot be read; problems further down are
/// printed as warnings and counted.
pub(crate) fn scan(opts: &ScanOptions) -> io::Result<Scan> {
    let started = Instant::now();
    let root_metadata = std::fs::metadata(&opts.root)?;
    if root_metadata.is_dir() {
        std::fs::read_dir(&opts.root)?;
    }
    let canonical_root = opts.root.canonicalize().unwrap_or(opts.root.clone());

    let order = Order {
        key: opts.sort,
        reverse: opts.reverse,
    };
    let mut collector = Collector {
        opts,
        top: TopRows::new(opts.limit, order),
        types: HashMap::new(),
        totals: Totals::default(),
        largest: None,
        open_dirs: Vec::new(),
        seen: SeenFiles::default(),
    };
    let mut progress = Progress::new();
    let mut dirs = 0;
    let mut errors = 0;

    let walk = WalkDir::new(&opts.root)
        .follow_links(opts.follow_links)
        .same_file_system(opts.one_file_system)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !(opts.exclude.is_match(Path::new(entry.file_name()))
                    || enters_pseudo_fs(&canonical_root, entry, opts.follow_links))
        });

    for entry in walk {
        progress.update(&collector.totals);
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                errors += 1;
                progress.warn(&err.to_string());
                continue;
            }
        };
        let depth = entry.depth();
        collector.close_dirs(depth);

        // The root may be a symlink, which is always followed.
        let (is_dir, is_file) = if depth == 0 {
            (root_metadata.is_dir(), root_metadata.is_file())
        } else {
            (entry.file_type().is_dir(), entry.file_type().is_file())
        };
        if is_dir && depth > 0 {
            dirs += 1;
        }
        if !(is_file || is_dir && collector.reports_dirs()) {
            continue;
        }

        let metadata = if depth == 0 {
            Ok(root_metadata.clone())
        } else {
            entry.metadata()
        };
        let metadata = match metadata {
            Ok(metadata) => Some(metadata),
            Err(err) => {
                errors += 1;
                progress.warn(&err.to_string());
                None
            }
        };
        if is_dir {
            collector.open_dirs.push(OpenDir {
                path: entry.into_path(),
                depth,
                modified: metadata.and_then(|metadata| metadata.modified().ok()),
                totals: Totals::default(),
            });
        } else if let Some(metadata) = metadata {
            collector.add_file(entry.into_path(), depth, &metadata);
        }
    }
    collector.close_dirs(0);
    progress.clear();

    let mut types: Vec<TypeRow> = collector
        .types
        .into_iter()
        .map(|(extension, totals)| TypeRow { extension, totals })
        .collect();
    let any_match = collector.top.any || !types.is_empty();
    types.sort_by(|a, b| order.types(a, b));
    types.truncate(opts.limit);

    Ok(Scan {
        rows: collector.top.into_sorted(),
        types,
        any_match,
        totals: collector.totals,
        dirs,
        errors,
        largest: collector.largest,
        elapsed: started.elapsed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn options(root: &Path, kind: ReportKind) -> ScanOptions {
        ScanOptions {
            root: root.to_path_buf(),
            kind,
            min_size: 0,
            limit: 100,
            follow_links: false,
            one_file_system: false,
            extensions: Vec::new(),
            exclude: GlobSet::empty(),
            modified_before: None,
            modified_after: None,
            max_depth: None,
            sort: SortKey::Size,
            reverse: false,
        }
    }

    fn write(root: &Path, name: &str, size: usize) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'x'; size]).unwrap();
    }

    fn listed(root: &Path, scan: &Scan) -> Vec<(String, u64)> {
        scan.rows
            .iter()
            .map(|row| {
                let path = row.path.strip_prefix(root).unwrap();
                (path.to_string_lossy().replace('\\', "/"), row.size)
            })
            .collect()
    }

    fn row(name: &str, size: u64, disk: u64, modified: u64) -> Row {
        Row {
            path: name.into(),
            is_dir: false,
            size,
            disk,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(modified)),
            files: 1,
        }
    }

    #[test]
    fn top_rows_keeps_the_best_in_display_order() {
        let top = |key, reverse| {
            let mut top = TopRows::new(2, Order { key, reverse });
            for row in [
                row("z/a", 1, 9, 5),
                row("c", 3, 1, 7),
                row("b", 3, 2, 6),
                row("d", 2, 3, 8),
            ] {
                top.push(row);
            }
            top.into_sorted()
                .into_iter()
                .map(|row| row.path.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(top(SortKey::Size, false), ["b", "c"]);
        assert_eq!(top(SortKey::Size, true), ["z/a", "d"]);
        assert_eq!(top(SortKey::Disk, false), ["z/a", "d"]);
        assert_eq!(top(SortKey::Name, false), ["z/a", "b"]);
        assert_eq!(top(SortKey::Modified, false), ["d", "c"]);
        assert_eq!(top(SortKey::Modified, true), ["z/a", "b"]);
    }

    #[test]
    fn a_limit_of_zero_keeps_nothing_but_notices_matches() {
        let mut top = TopRows::new(
            0,
            Order {
                key: SortKey::Size,
                reverse: false,
            },
        );
        top.push(row("a", 1, 1, 1));
        assert!(top.any);
        assert!(top.into_sorted().is_empty());
    }

    #[test]
    fn directory_totals_are_recursive() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(root, "top.bin", 1000);
        write(root, "a/one", 10);
        write(root, "a/deep/er/two", 200);
        write(root, "b/three", 50);
        fs::create_dir(root.join("empty")).unwrap();

        let mut opts = options(root, ReportKind::Dirs);
        let all = scan(&opts).unwrap();
        assert_eq!(
            listed(root, &all),
            [
                ("a".into(), 210),
                ("a/deep".into(), 200),
                ("a/deep/er".into(), 200),
                ("b".into(), 50),
                ("empty".into(), 0),
            ]
        );
        assert_eq!((all.totals.files, all.totals.size), (4, 1260));
        assert_eq!(all.dirs, 5);
        assert_eq!(all.rows[0].files, 2);

        opts.max_depth = Some(1);
        opts.min_size = 50;
        let shallow = scan(&opts).unwrap();
        assert_eq!(
            listed(root, &shallow),
            [("a".into(), 210), ("b".into(), 50)]
        );
        assert_eq!(shallow.totals, all.totals);
    }

    #[test]
    fn types_are_case_insensitive() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(root, "a.JPG", 10);
        write(root, "b.jpg", 20);
        write(root, "README", 5);
        write(root, ".hidden", 6);

        let scan = scan(&options(root, ReportKind::Types)).unwrap();
        let types: Vec<_> = scan
            .types
            .iter()
            .map(|t| (t.extension.as_deref(), t.totals.files, t.totals.size))
            .collect();
        assert_eq!(types, [(Some("jpg"), 2, 30), (None, 2, 11)]);
    }

    #[test]
    fn extension_filter() {
        let wanted = ["gz".to_string(), "tar.xz".to_string()];
        assert!(has_extension(Path::new("a/B.TAR.GZ"), &wanted));
        assert!(has_extension(Path::new("a.tar.xz"), &wanted));
        assert!(!has_extension(Path::new("a.xz"), &wanted));
        assert!(!has_extension(Path::new("bgz"), &wanted));
        assert!(!has_extension(Path::new(".gz"), &wanted));
    }

    #[test]
    fn age_filters_select_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(root, "old/file", 10);
        write(root, "new/file", 20);
        let now = SystemTime::now();
        fs::File::options()
            .write(true)
            .open(root.join("old/file"))
            .unwrap()
            .set_modified(now - Duration::from_secs(1_000_000))
            .unwrap();
        let cutoff = Some(now - Duration::from_secs(1000));

        let mut opts = options(root, ReportKind::Dirs);
        opts.modified_before = cutoff;
        assert_eq!(
            listed(root, &scan(&opts).unwrap()),
            [("old".to_string(), 10)]
        );
        opts.modified_before = None;
        opts.modified_after = cutoff;
        assert_eq!(
            listed(root, &scan(&opts).unwrap()),
            [("new".to_string(), 20)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_are_counted_once() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(root, "a/file", 100);
        fs::create_dir(root.join("b")).unwrap();
        fs::hard_link(root.join("a/file"), root.join("b/link")).unwrap();

        let files = scan(&options(root, ReportKind::Files)).unwrap();
        assert_eq!(files.rows.len(), 2);
        assert_eq!((files.totals.files, files.totals.size), (1, 100));

        let dirs = scan(&options(root, ReportKind::Dirs)).unwrap();
        assert_eq!(dirs.rows.iter().map(|row| row.size).sum::<u64>(), 100);
    }

    #[cfg(unix)]
    #[test]
    fn followed_symlinks_do_not_count_a_file_twice() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(root, "a/file", 100);
        std::os::unix::fs::symlink(root.join("a"), root.join("link")).unwrap();

        let mut opts = options(root, ReportKind::Files);
        assert_eq!(scan(&opts).unwrap().rows.len(), 1);
        opts.follow_links = true;
        let followed = scan(&opts).unwrap();
        assert_eq!(followed.rows.len(), 2);
        assert_eq!(followed.totals.size, 100);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pseudo_file_systems_are_only_entered_explicitly() {
        let enters = |root: &str, follow_links| {
            WalkDir::new(root)
                .follow_links(follow_links)
                .max_depth(1)
                .into_iter()
                .filter_map(Result::ok)
                .filter(|entry| entry.depth() == 1)
                .filter(|entry| enters_pseudo_fs(Path::new(root), entry, follow_links))
                .count()
        };
        assert!(enters("/", false) >= 3);
        assert_eq!(enters("/proc", false), 0);

        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("dev")).unwrap();
        std::os::unix::fs::symlink("/proc", temp.path().join("link")).unwrap();
        assert_eq!(enters(temp.path().to_str().unwrap(), false), 0);
        assert_eq!(enters(temp.path().to_str().unwrap(), true), 1);
    }
}
