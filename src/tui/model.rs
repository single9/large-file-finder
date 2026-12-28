//! Plain data shared by the scanner, the app state and the renderer.

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::cache_paths::{self, CacheEntry};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Completeness {
    Full,
    /// Some descendants could not be read, so the totals are lower bounds.
    Partial,
    /// The directory itself could not be listed at all.
    Denied,
}

/// Totals for one directory tree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirStat {
    pub bytes: u64,
    /// Space allocated on disk (Unix only, otherwise the same as `bytes`).
    pub disk: u64,
    /// Files and directories below this one.
    pub items: u64,
    pub state: Completeness,
    /// Contains files that may also be linked from elsewhere. Totals of two
    /// such trees can't simply be added up.
    pub linked: bool,
}

impl DirStat {
    pub const EMPTY: DirStat = DirStat {
        bytes: 0,
        disk: 0,
        items: 0,
        state: Completeness::Full,
        linked: false,
    };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Size {
    /// Still being scanned; holds the running total so far.
    Pending(u64),
    Known(u64),
    Partial(u64),
    Denied,
    /// Deliberately not scanned: a pseudo filesystem or another file system.
    Skipped,
}

impl Size {
    /// Best known number of bytes, a lower bound unless `Known`.
    pub fn bytes(self) -> u64 {
        match self {
            Size::Pending(s) | Size::Known(s) | Size::Partial(s) => s,
            Size::Denied | Size::Skipped => 0,
        }
    }

    pub fn is_pending(self) -> bool {
        matches!(self, Size::Pending(_))
    }
}

impl From<DirStat> for Size {
    fn from(stat: DirStat) -> Self {
        match stat.state {
            Completeness::Full => Size::Known(stat.bytes),
            Completeness::Partial => Size::Partial(stat.bytes),
            Completeness::Denied => Size::Denied,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Dir,
    File,
    Link,
    Other,
}

impl Kind {
    /// `file_type` must not have followed symlinks.
    pub fn of(file_type: std::fs::FileType) -> Self {
        if file_type.is_symlink() {
            Kind::Link
        } else if file_type.is_dir() {
            Kind::Dir
        } else if file_type.is_file() {
            Kind::File
        } else {
            Kind::Other
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Dir => "directory",
            Kind::File => "file",
            Kind::Link => "symbolic link",
            Kind::Other => "special file",
        }
    }
}

pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub kind: Kind,
    pub size: Size,
    /// Of the entry itself; symlinks are not followed.
    pub meta: Option<Metadata>,
    pub protected: bool,
    pub contents_only: bool,
    /// Display mirror of the app's cross-folder selection.
    pub selected: bool,
}

impl Entry {
    pub fn modified(&self) -> Option<SystemTime> {
        self.meta.as_ref().and_then(|m| m.modified().ok())
    }
}

/// A selection persists across navigation (unlike `Entry`, which is rebuilt
/// from scratch every time a view loads), so items picked in different folders
/// can be reviewed and deleted together in one batch.
#[derive(Clone, Debug)]
pub struct SelectedItem {
    pub path: PathBuf,
    pub kind: Kind,
    pub size: Size,
    pub contents_only: bool,
}

impl SelectedItem {
    pub fn from_entry(e: &Entry) -> Self {
        // Deleting a link never touches its target, whatever the list shows.
        let size = match (e.kind, &e.meta) {
            (Kind::Link, Some(meta)) => Size::Known(meta.len()),
            (Kind::Link, None) => Size::Known(0),
            _ => e.size,
        };
        Self {
            path: e.path.clone(),
            kind: e.kind,
            size,
            contents_only: e.contents_only,
        }
    }

    /// Last line of defence, checked again right before deleting.
    pub fn is_refused(&self) -> bool {
        if self.contents_only {
            !cache_paths::may_empty(&self.path)
        } else {
            cache_paths::is_protected_path(&self.path)
        }
    }
}

/// Drops items that live inside another selected directory: they disappear
/// with it, so keeping them would count their size twice and then report a
/// failure for a path that is already gone.
pub fn drop_nested(items: &[SelectedItem]) -> Vec<SelectedItem> {
    let dirs: std::collections::HashSet<&Path> = items
        .iter()
        .filter(|i| i.kind == Kind::Dir)
        .map(|i| i.path.as_path())
        .collect();
    items
        .iter()
        .filter(|i| !i.path.ancestors().skip(1).any(|a| dirs.contains(a)))
        .cloned()
        .collect()
}

/// Sum of a batch, with how much it can be trusted.
pub struct Total {
    pub bytes: u64,
    pub pending: bool,
    pub lower_bound: bool,
}

impl Total {
    pub fn of(items: &[SelectedItem]) -> Self {
        Self {
            bytes: items.iter().map(|i| i.size.bytes()).sum(),
            pending: items.iter().any(|i| i.size.is_pending()),
            lower_bound: items.iter().any(|i| !matches!(i.size, Size::Known(_))),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SortKey {
    Size,
    Name,
    Modified,
}

impl SortKey {
    pub fn next(self) -> Self {
        match self {
            SortKey::Size => SortKey::Name,
            SortKey::Name => SortKey::Modified,
            SortKey::Modified => SortKey::Size,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Size => "size",
            SortKey::Name => "name",
            SortKey::Modified => "modified",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum CacheCategory {
    Ai,
    System,
}

impl CacheCategory {
    pub const ALL: [CacheCategory; 2] = [CacheCategory::Ai, CacheCategory::System];

    pub fn label(self) -> &'static str {
        match self {
            CacheCategory::Ai => "AI caches",
            CacheCategory::System => "System caches",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            CacheCategory::Ai => "models and tool caches",
            CacheCategory::System => "temp and cache folders, emptied but kept",
        }
    }

    pub fn candidates(self) -> Vec<CacheEntry> {
        match self {
            CacheCategory::Ai => cache_paths::ai_cache_candidates(),
            CacheCategory::System => cache_paths::system_cache_candidates(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ViewKind {
    Explorer,
    Clean(CacheCategory),
    /// Largest files anywhere below the current directory.
    Largest,
    /// Windows only: list of mounted drive letters, shown when backing out
    /// of a drive root (which has no filesystem parent) or via the `D` key.
    Drives,
}

/// Mounted drive roots (e.g. `C:\`, `D:\`) on Windows; empty everywhere else,
/// since other platforms have a single filesystem root with no drive concept.
pub fn drives() -> Vec<PathBuf> {
    if !cfg!(windows) {
        return Vec::new();
    }
    (b'A'..=b'Z')
        .map(|letter| PathBuf::from(format!("{}:\\", letter as char)))
        .filter(|path| path.is_dir())
        .collect()
}

/// Identifies the file system an entry lives on, where the platform offers it.
pub fn device(meta: &Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        Some(std::os::unix::fs::MetadataExt::dev(meta))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// Free (to this user) and total bytes of the file system holding `path`.
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        let s = rustix::fs::statvfs(path).ok()?;
        let total = s.f_blocks.checked_mul(s.f_frsize)?;
        (total > 0).then(|| (s.f_bavail.saturating_mul(s.f_frsize), total))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}
