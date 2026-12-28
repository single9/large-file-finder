//! Background search for the largest files below a directory.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use walkdir::WalkDir;

use super::scanner::ScanOptions;
use crate::scan::{SeenFiles, enters_pseudo_fs};

pub const MAX_RESULTS: usize = 200;
const PUBLISH_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Default)]
pub struct Progress {
    /// Not sorted.
    pub found: Vec<(PathBuf, Metadata)>,
    pub files: u64,
    pub bytes: u64,
    pub unreadable: u64,
    pub done: bool,
    pub version: u64,
}

pub struct Search {
    pub root: PathBuf,
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
}

struct Found {
    size: u64,
    path: PathBuf,
    meta: Metadata,
}

impl PartialEq for Found {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Found {}
impl PartialOrd for Found {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Found {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.size
            .cmp(&other.size)
            .then_with(|| other.path.cmp(&self.path))
    }
}

impl Search {
    /// Symlinks are never followed: results are offered for deletion, and the
    /// same file must not turn up under two names.
    pub fn start(root: PathBuf, options: ScanOptions) -> Self {
        let progress = Arc::new(Mutex::new(Progress::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let search = Self {
            root: root.clone(),
            progress: progress.clone(),
            cancel: cancel.clone(),
        };
        thread::spawn(move || run(&root, options, &progress, &cancel));
        search
    }

    pub fn progress(&self) -> MutexGuard<'_, Progress> {
        lock(&self.progress)
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn lock(progress: &Mutex<Progress>) -> MutexGuard<'_, Progress> {
    progress.lock().unwrap_or_else(|e| e.into_inner())
}

fn run(root: &Path, options: ScanOptions, progress: &Mutex<Progress>, cancel: &AtomicBool) {
    let mut heap: BinaryHeap<Reverse<Found>> = BinaryHeap::new();
    let (mut files, mut bytes, mut unreadable) = (0u64, 0u64, 0u64);
    let mut seen = SeenFiles::default();
    let mut heap_changed = false;
    let mut last = Instant::now();

    let publish = |heap: &BinaryHeap<Reverse<Found>>, changed: bool, stats, done| {
        let mut p = lock(progress);
        if changed {
            p.found = heap
                .iter()
                .map(|Reverse(f)| (f.path.clone(), f.meta.clone()))
                .collect();
        }
        (p.files, p.bytes, p.unreadable) = stats;
        p.done = done;
        p.version += 1;
    };

    let walker = WalkDir::new(root)
        .same_file_system(options.one_file_system)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !enters_pseudo_fs(root, e, false));
    for item in walker {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        match item {
            Ok(entry) if entry.file_type().is_file() => match entry.metadata() {
                Ok(meta) => {
                    if seen.first_visit(&meta, false) {
                        files += 1;
                        bytes += meta.len();
                    }
                    let size = meta.len();
                    if heap.len() < MAX_RESULTS
                        || heap.peek().is_some_and(|Reverse(f)| f.size < size)
                    {
                        heap.push(Reverse(Found {
                            size,
                            path: entry.into_path(),
                            meta,
                        }));
                        if heap.len() > MAX_RESULTS {
                            heap.pop();
                        }
                        heap_changed = true;
                    }
                }
                Err(_) => unreadable += 1,
            },
            Ok(_) => {}
            Err(_) => unreadable += 1,
        }
        if last.elapsed() >= PUBLISH_INTERVAL {
            publish(&heap, heap_changed, (files, bytes, unreadable), false);
            heap_changed = false;
            last = Instant::now();
        }
    }
    publish(&heap, heap_changed, (files, bytes, unreadable), true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::testutil::{TempDir, wait_until};

    #[test]
    fn keeps_the_largest_files_of_the_whole_tree() {
        let tmp = TempDir::new("search");
        for i in 0..MAX_RESULTS + 20 {
            tmp.file(&format!("d{}/f{i}", i % 7), i + 1);
        }
        let options = ScanOptions {
            follow_links: false,
            one_file_system: true,
        };
        let search = Search::start(tmp.path().to_path_buf(), options);
        wait_until(|| search.progress().done);
        let p = search.progress();
        assert_eq!(p.files as usize, MAX_RESULTS + 20);
        assert_eq!(p.found.len(), MAX_RESULTS);
        assert_eq!(p.found.iter().map(|(_, m)| m.len()).min(), Some(21));
    }
}
