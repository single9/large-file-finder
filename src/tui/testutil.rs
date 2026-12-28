//! Helpers for tests that need real files, always below a fresh directory of
//! their own in the system temp directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct TempDir {
    /// Removes the directory when dropped.
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl TempDir {
    pub fn new(name: &str) -> Self {
        let prefix = format!("lff-test-{name}-");
        let dir = tempfile::Builder::new().prefix(&prefix).tempdir().unwrap();
        // The app works with canonical paths; /tmp is a symlink on macOS.
        let path = dir.path().canonicalize().unwrap();
        Self { _dir: dir, path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Creates a file of `size` bytes and its parent directories.
    pub fn file(&self, name: &str, size: usize) -> PathBuf {
        let path = self.path.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![b'x'; size]).unwrap();
        path
    }
}

pub fn wait_until(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}
