use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// A named cache/temp location we know how to look for. `exists` filters candidates
/// down to what's actually present, so listing wrong guesses for other platforms or
/// uninstalled tools is harmless.
pub struct CacheEntry {
    pub label: &'static str,
    pub path: PathBuf,
    /// Shared roots such as `/tmp` or `~/.cache`: the system and running
    /// programs expect the directory itself to exist, so cleaning removes what
    /// is inside and keeps the directory.
    pub contents_only: bool,
}

impl CacheEntry {
    fn whole(label: &'static str, path: PathBuf) -> Self {
        Self {
            label,
            path,
            contents_only: false,
        }
    }

    fn contents(label: &'static str, path: PathBuf) -> Self {
        Self {
            label,
            path,
            contents_only: true,
        }
    }
}

pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE");
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME");
    home.map(PathBuf::from).filter(|p| p.is_absolute())
}

#[cfg(windows)]
fn local_app_data() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

#[cfg(target_os = "macos")]
const SYSTEM_DIRS: &[&str] = &[
    "/Applications",
    "/Applications/Utilities",
    "/Library",
    "/Library/Application Support",
    "/Library/Extensions",
    "/Library/Frameworks",
    "/Library/LaunchAgents",
    "/Library/LaunchDaemons",
    "/Library/Preferences",
    "/Network",
    "/System",
    "/System/Applications",
    "/System/Library",
    "/System/Volumes",
    "/System/Volumes/Data",
    "/Users",
    "/Users/Shared",
    "/Volumes",
    "/bin",
    "/cores",
    "/dev",
    "/etc",
    "/opt",
    "/opt/homebrew",
    "/private",
    "/private/etc",
    "/private/var",
    "/private/var/db",
    "/private/var/folders",
    "/sbin",
    "/usr",
    "/usr/bin",
    "/usr/lib",
    "/usr/libexec",
    "/usr/local",
    "/usr/sbin",
    "/usr/share",
    "/var",
];

#[cfg(all(unix, not(target_os = "macos")))]
const SYSTEM_DIRS: &[&str] = &[
    "/bin",
    "/boot",
    "/boot/efi",
    "/dev",
    "/etc",
    "/etc/systemd",
    "/home",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/lost+found",
    "/media",
    "/mnt",
    "/nix",
    "/nix/store",
    "/opt",
    "/proc",
    "/root",
    "/run",
    "/sbin",
    "/snap",
    "/srv",
    "/sys",
    "/usr",
    "/usr/bin",
    "/usr/include",
    "/usr/lib",
    "/usr/lib/modules",
    "/usr/lib/systemd",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/usr/lib32",
    "/usr/lib64",
    "/usr/libexec",
    "/usr/local",
    "/usr/local/bin",
    "/usr/local/lib",
    "/usr/sbin",
    "/usr/share",
    "/var",
    "/var/cache",
    "/var/lib",
    "/var/lib/dpkg",
    "/var/lib/pacman",
    "/var/lib/rpm",
    "/var/lib/systemd",
    "/var/log",
    "/var/run",
    "/var/spool",
];

#[cfg(unix)]
const SHARED_TEMP_DIRS: &[&str] = &["/tmp", "/var/tmp"];

#[cfg(unix)]
fn system_dirs() -> Vec<PathBuf> {
    SYSTEM_DIRS.iter().map(PathBuf::from).collect()
}

#[cfg(windows)]
fn system_dirs() -> Vec<PathBuf> {
    // The usual names on C:, plus wherever this installation really keeps them.
    let mut drives = vec![PathBuf::from("C:\\")];
    if let Some(drive) = std::env::var_os("SystemDrive") {
        let mut drive = drive;
        drive.push("\\");
        drives.push(PathBuf::from(drive));
    }
    let mut windows: Vec<PathBuf> = drives.iter().map(|d| d.join("Windows")).collect();
    windows.extend(std::env::var_os("SystemRoot").map(PathBuf::from));
    let mut programs: Vec<PathBuf> = drives
        .iter()
        .flat_map(|d| [d.join("Program Files"), d.join("Program Files (x86)")])
        .collect();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        programs.extend(std::env::var_os(var).map(PathBuf::from));
    }

    let mut v = Vec::new();
    for drive in &drives {
        for name in [
            "Users",
            "Users\\Public",
            "Users\\Default",
            "ProgramData",
            "ProgramData\\Microsoft",
            "Recovery",
            "Boot",
            "System Volume Information",
            "$Recycle.Bin",
        ] {
            v.push(drive.join(name));
        }
    }
    for dir in windows {
        for name in [
            "System32",
            "System32\\drivers",
            "System32\\config",
            "SysWOW64",
            "WinSxS",
            "Installer",
            "servicing",
            "Fonts",
            "assembly",
        ] {
            v.push(dir.join(name));
        }
        v.push(dir);
    }
    for dir in programs {
        v.push(dir.join("Common Files"));
        v.push(dir.join("WindowsApps"));
        v.push(dir);
    }
    v.extend(std::env::var_os("ProgramData").map(PathBuf::from));
    v
}

#[cfg(not(any(unix, windows)))]
fn system_dirs() -> Vec<PathBuf> {
    Vec::new()
}

/// Comparison form of a path: Windows and macOS file systems normally ignore
/// case, and `canonicalize` on Windows yields a `\\?\` prefix that ordinary
/// paths don't have.
fn comparable(path: &Path) -> PathBuf {
    if cfg!(windows) {
        let text = path.to_string_lossy().to_lowercase();
        PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text))
    } else if cfg!(target_os = "macos") {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_path_buf()
    }
}

/// The path of the object itself with every symlink *above* it resolved. The
/// last component is deliberately left alone: deleting a link to `/usr` only
/// removes the link.
fn resolve_parent(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => match parent.canonicalize() {
            Ok(parent) => parent.join(name),
            Err(_) => path.to_path_buf(),
        },
        _ => path.to_path_buf(),
    }
}

struct Protected {
    /// Never deleted and never emptied.
    critical: HashSet<PathBuf>,
    /// Shared temp roots: must stay in place, but may be emptied.
    keep_in_place: HashSet<PathBuf>,
}

impl Protected {
    fn new(home: Option<&Path>) -> Self {
        let mut critical = HashSet::new();
        let mut keep_in_place = HashSet::new();

        // Deleting any ancestor of a protected place would take it along, so
        // ancestors are protected too, for the path as written and as resolved.
        for dir in system_dirs().iter().map(PathBuf::as_path).chain(home) {
            for form in [Some(dir.to_path_buf()), dir.canonicalize().ok()] {
                for ancestor in form.iter().flat_map(|p| p.ancestors()) {
                    critical.insert(comparable(ancestor));
                }
            }
        }
        #[cfg(unix)]
        for dir in SHARED_TEMP_DIRS.iter().map(Path::new) {
            for form in [Some(dir.to_path_buf()), dir.canonicalize().ok()]
                .into_iter()
                .flatten()
            {
                for ancestor in form.ancestors().skip(1) {
                    critical.insert(comparable(ancestor));
                }
                keep_in_place.insert(comparable(&form));
            }
        }
        #[cfg(not(unix))]
        keep_in_place.insert(comparable(&std::env::temp_dir()));

        Self {
            critical,
            keep_in_place,
        }
    }

    fn is_critical(&self, path: &Path) -> bool {
        !path.is_absolute() || path.parent().is_none() || self.critical.contains(&comparable(path))
    }

    fn is_protected(&self, path: &Path) -> bool {
        self.is_critical(path) || self.keep_in_place.contains(&comparable(path))
    }
}

fn protected() -> &'static Protected {
    static PROTECTED: OnceLock<Protected> = OnceLock::new();
    PROTECTED.get_or_init(|| Protected::new(home_dir().as_deref()))
}

/// True for paths that would be catastrophic to delete: relative paths (a
/// sign the source env var was empty), filesystem roots, the home directory
/// and everything above it, and well-known system directories. Paths are
/// compared both as given and with symlinked parents resolved.
pub fn is_protected_path(path: &Path) -> bool {
    protected().is_protected(path) || protected().is_protected(&resolve_parent(path))
}

/// Same check without touching the disk, for paths whose parent is already
/// canonical (every row of a directory listing).
pub fn is_protected_canonical(path: &Path) -> bool {
    protected().is_protected(path)
}

/// Whether the contents of `path` may be removed while keeping `path` itself.
/// `std::env::temp_dir()` is used unvalidated below, so `$TMPDIR` pointing at
/// `/`, the home directory or a system directory has to be caught here.
pub fn may_empty(path: &Path) -> bool {
    !protected().is_critical(path) && !protected().is_critical(&resolve_parent(path))
}

fn retain_safe(v: &mut Vec<CacheEntry>) {
    v.retain(|c| {
        // Candidates may themselves be symlinks (e.g. /tmp on macOS).
        let real = c.path.canonicalize().unwrap_or_else(|_| c.path.clone());
        if c.contents_only {
            may_empty(&c.path) && may_empty(&real)
        } else {
            !is_protected_path(&c.path) && !is_protected_path(&real)
        }
    });
}

/// Caches produced by AI/ML tools: model hubs, local inference runtimes, and
/// AI-assisted editors/desktop apps. Best-effort locations gathered from each
/// tool's documented defaults; anything not present on disk is simply skipped.
pub fn ai_cache_candidates() -> Vec<CacheEntry> {
    let mut v = Vec::new();

    if let Some(home) = home_dir() {
        for (label, path) in [
            ("Hugging Face hub cache", ".cache/huggingface"),
            ("PyTorch hub cache", ".cache/torch"),
            ("Whisper model cache", ".cache/whisper"),
            ("Ollama models", ".ollama/models"),
            ("LM Studio model cache", ".cache/lm-studio"),
        ] {
            v.push(CacheEntry::whole(label, home.join(path)));
        }

        #[cfg(target_os = "macos")]
        for (label, path) in [
            (
                "Claude desktop cache",
                "Library/Application Support/Claude/Cache",
            ),
            (
                "ChatGPT desktop cache",
                "Library/Application Support/ChatGPT/Cache",
            ),
            (
                "Cursor editor cache",
                "Library/Application Support/Cursor/Cache",
            ),
            ("GitHub Copilot cache", "Library/Caches/GitHub Copilot"),
        ] {
            v.push(CacheEntry::whole(label, home.join(path)));
        }

        #[cfg(target_os = "linux")]
        for (label, path) in [
            ("Claude desktop cache", ".config/Claude/Cache"),
            ("Cursor editor cache", ".config/Cursor/Cache"),
        ] {
            v.push(CacheEntry::whole(label, home.join(path)));
        }
    }

    #[cfg(windows)]
    if let Some(local) = local_app_data() {
        for (label, path) in [
            ("Claude desktop cache", "Programs\\Claude\\Cache"),
            ("Cursor editor cache", "Programs\\cursor\\Cache"),
            ("Ollama cache", "Ollama"),
        ] {
            v.push(CacheEntry::whole(label, local.join(path)));
        }
    }

    retain_safe(&mut v);
    v
}

/// General OS/application cache and temp locations. All of them are shared
/// roots, so only their contents are ever removed.
pub fn system_cache_candidates() -> Vec<CacheEntry> {
    let mut v = vec![CacheEntry::contents(
        "System temp directory",
        std::env::temp_dir(),
    )];

    #[cfg(target_os = "macos")]
    if let Some(home) = home_dir() {
        v.push(CacheEntry::contents(
            "User cache library",
            home.join("Library/Caches"),
        ));
        v.push(CacheEntry::contents("User logs", home.join("Library/Logs")));
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(home) = home_dir() {
            v.push(CacheEntry::contents(
                "User cache directory",
                home.join(".cache"),
            ));
        }
        v.push(CacheEntry::contents(
            "System var/tmp",
            PathBuf::from("/var/tmp"),
        ));
    }

    #[cfg(windows)]
    if let Some(local) = local_app_data() {
        v.push(CacheEntry::contents(
            "Local app data temp",
            local.join("Temp"),
        ));
        v.push(CacheEntry::contents(
            "Windows internet cache",
            local.join("Microsoft\\Windows\\INetCache"),
        ));
    }

    retain_safe(&mut v);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_and_roots_are_protected() {
        assert!(is_protected_path(Path::new("")));
        assert!(is_protected_path(Path::new("some/dir")));
        #[cfg(unix)]
        assert!(is_protected_path(Path::new("/")));
        #[cfg(windows)]
        assert!(is_protected_path(Path::new("C:\\")));
    }

    #[test]
    fn home_and_its_ancestors_are_protected_but_its_contents_are_not() {
        let home = home_dir().expect("home directory");
        for dir in home.ancestors() {
            assert!(is_protected_path(dir), "{}", dir.display());
            assert!(!may_empty(dir), "{}", dir.display());
        }
        assert!(!is_protected_path(&home.join("lff-some-project")));
    }

    #[cfg(unix)]
    #[test]
    fn system_directories_are_protected() {
        for dir in [
            "/usr", "/usr/bin", "/usr/lib", "/etc", "/var", "/opt", "/tmp", "/var/tmp",
        ] {
            assert!(is_protected_path(Path::new(dir)), "{dir}");
        }
        #[cfg(target_os = "linux")]
        for dir in ["/home", "/var/lib", "/boot", "/proc"] {
            assert!(is_protected_path(Path::new(dir)), "{dir}");
        }
        #[cfg(target_os = "macos")]
        for dir in ["/Users", "/System", "/Library", "/Applications", "/private"] {
            assert!(is_protected_path(Path::new(dir)), "{dir}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn ordinary_content_stays_deletable() {
        for path in ["/tmp/lff-x", "/opt/lff-x", "/srv/lff-x/data"] {
            assert!(!is_protected_path(Path::new(path)), "{path}");
        }
        let p = Protected::new(Some(Path::new("/home/someone")));
        assert!(!p.is_protected(Path::new("/home/someone/x")));
        assert!(p.is_protected(Path::new("/home/someone")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_directories_are_protected() {
        for dir in [
            "C:\\Windows",
            "c:\\windows\\system32",
            "C:\\Users",
            "C:\\Program Files",
            r"\\?\C:\Program Files (x86)",
        ] {
            assert!(is_protected_path(Path::new(dir)), "{dir}");
        }
        assert!(!is_protected_path(Path::new("C:\\projects\\x")));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_home_is_protected_under_both_names() {
        let tmp = crate::tui::testutil::TempDir::new("home-link");
        let real = tmp.path().join("data/people/me");
        std::fs::create_dir_all(real.join("x")).unwrap();
        let link = tmp.path().join("home");
        std::os::unix::fs::symlink(tmp.path().join("data/people"), &link).unwrap();

        let p = Protected::new(Some(&link.join("me")));
        for path in [&link.join("me"), &link, &real, &tmp.path().join("data")] {
            assert!(p.is_protected(path), "{}", path.display());
        }
        assert!(!p.is_protected(&real.join("x")));
        assert!(p.is_protected(&resolve_parent(&link.join("me"))));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_system_directory_is_only_a_link() {
        let tmp = crate::tui::testutil::TempDir::new("usr-link");
        let link = tmp.path().join("usr");
        std::os::unix::fs::symlink("/usr", &link).unwrap();
        assert!(!is_protected_path(&link));
        // ...but going through it to reach a system directory is not a way out.
        assert!(is_protected_path(&link.join("bin")));
    }

    #[cfg(unix)]
    #[test]
    fn shared_temp_roots_may_be_emptied_but_system_ones_may_not() {
        assert!(may_empty(Path::new("/var/tmp")));
        for dir in ["/", "/usr", "/etc", "/var"] {
            assert!(!may_empty(Path::new(dir)), "{dir}");
        }
    }

    #[test]
    fn system_caches_keep_their_root_directory() {
        assert!(system_cache_candidates().iter().all(|c| c.contents_only));
    }
}
