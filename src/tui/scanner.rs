//! Directory sizes, computed off the UI thread.
//!
//! A fixed pool of workers takes jobs from a queue that always reflects what is
//! on screen: `request` replaces the queue and stops running jobs nobody waits
//! for any more. Every subdirectory finished along the way goes into a shared
//! cache, so descending is instant and an interrupted walk is not wasted — the
//! next walk over the same tree reuses the parts already done.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use walkdir::WalkDir;

use super::model::{Completeness, DirStat, Size, device};
use crate::scan::{disk_size, enters_pseudo_fs, repeatable_id};

const WORKERS: usize = 4;
const PUBLISH_INTERVAL: Duration = Duration::from_millis(100);

const RUN: u8 = 0;
/// Nobody is waiting for this job any more; finished subdirectories are kept.
const STOP: u8 = 1;
/// The tree changed underneath the job; nothing it saw can be trusted.
const DISCARD: u8 = 2;

#[derive(Clone, Copy)]
pub struct ScanOptions {
    pub follow_links: bool,
    pub one_file_system: bool,
}

struct Running {
    id: u64,
    path: PathBuf,
    signal: Arc<AtomicU8>,
    bytes: u64,
}

#[derive(Default)]
struct State {
    queue: VecDeque<PathBuf>,
    running: Vec<Running>,
    cache: HashMap<PathBuf, DirStat>,
    next_id: u64,
    /// Bumped whenever a size may have changed.
    version: u64,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Scanner {
    shared: Arc<Shared>,
}

impl Scanner {
    pub fn new(options: ScanOptions) -> Self {
        Self::with_workers(options, WORKERS)
    }

    fn with_workers(options: ScanOptions, workers: usize) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            wake: Condvar::new(),
        });
        for _ in 0..workers {
            let shared = shared.clone();
            thread::spawn(move || work(&shared, options));
        }
        Self { shared }
    }

    /// Makes `view` (what is on screen) the most urgent work, followed by
    /// `keep` (selected elsewhere, still wanted). Anything else queued is
    /// dropped and anything else running is stopped.
    pub fn request(&self, view: Vec<PathBuf>, keep: Vec<PathBuf>) {
        let mut state = self.shared.lock();
        let state = &mut *state;
        let on_screen: HashSet<&Path> = view.iter().map(PathBuf::as_path).collect();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for job in &state.running {
            if job.signal.load(Ordering::Relaxed) != RUN {
                continue;
            }
            if on_screen.contains(job.path.as_path()) {
                seen.insert(job.path.clone());
            } else {
                job.signal.store(STOP, Ordering::Relaxed);
            }
        }
        state.queue.clear();
        for path in view.into_iter().chain(keep) {
            if !state.cache.contains_key(&path) && seen.insert(path.clone()) {
                state.queue.push_back(path);
            }
        }
        self.shared.wake.notify_all();
    }

    pub fn version(&self) -> u64 {
        self.shared.lock().version
    }

    pub fn is_busy(&self) -> bool {
        let state = self.shared.lock();
        !state.queue.is_empty() || !state.running.is_empty()
    }

    pub fn stat(&self, path: &Path) -> Option<DirStat> {
        self.shared.lock().cache.get(path).copied()
    }

    /// Final size if known, otherwise the running total.
    pub fn size(&self, path: &Path) -> Size {
        let state = self.shared.lock();
        if let Some(stat) = state.cache.get(path) {
            return (*stat).into();
        }
        let running = state.running.iter().filter(|r| r.path == path);
        Size::Pending(running.map(|r| r.bytes).max().unwrap_or(0))
    }

    /// Forgets everything at or below `paths` plus the totals of all their
    /// ancestors, and throws away running walks that overlap.
    pub fn invalidate(&self, paths: &[PathBuf]) {
        let roots: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let above: HashSet<&Path> = paths.iter().flat_map(|p| p.ancestors()).collect();
        let affected = |p: &Path| above.contains(p) || p.ancestors().any(|a| roots.contains(a));

        let mut state = self.shared.lock();
        state.cache.retain(|p, _| !affected(p));
        for job in state.running.iter().filter(|r| affected(&r.path)) {
            job.signal.store(DISCARD, Ordering::Relaxed);
        }
        state.version += 1;
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.shutdown = true;
        state.queue.clear();
        for job in &state.running {
            job.signal.store(DISCARD, Ordering::Relaxed);
        }
        self.shared.wake.notify_all();
    }
}

fn work(shared: &Shared, options: ScanOptions) {
    loop {
        let (id, path, signal) = {
            let mut state = shared.lock();
            loop {
                if state.shutdown {
                    return;
                }
                if let Some(path) = state.queue.pop_front() {
                    state.version += 1;
                    if state.cache.contains_key(&path) {
                        continue;
                    }
                    let id = state.next_id;
                    state.next_id += 1;
                    let signal = Arc::new(AtomicU8::new(RUN));
                    state.running.push(Running {
                        id,
                        path: path.clone(),
                        signal: signal.clone(),
                        bytes: 0,
                    });
                    break (id, path, signal);
                }
                state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };

        let mut walk = Walk {
            shared,
            options,
            id,
            signal: &signal,
            finished: Vec::new(),
            bytes: 0,
            published: Instant::now(),
        };
        walk.run(&path);
        walk.publish();
        let mut state = shared.lock();
        state.running.retain(|r| r.id != id);
        state.version += 1;
    }
}

struct Frame {
    path: PathBuf,
    stat: DirStat,
    /// Size and on-disk size of files below that may turn up again under
    /// another name, so that each counts once.
    links: HashMap<(u64, u64), (u64, u64)>,
}

impl Frame {
    fn add_child(&mut self, child: DirStat) {
        self.stat.bytes += child.bytes;
        self.stat.disk += child.disk;
        self.stat.items += child.items + 1;
        self.stat.linked |= child.linked;
        if child.state != Completeness::Full {
            self.stat.state = Completeness::Partial;
        }
    }

    /// Takes over a child's links after its totals have been added. Returns
    /// the bytes that turned out to be counted twice, already corrected here.
    fn merge_links(&mut self, mut links: HashMap<(u64, u64), (u64, u64)>) -> u64 {
        if links.len() > self.links.len() {
            std::mem::swap(&mut links, &mut self.links);
        }
        let mut twice = 0;
        for (id, (bytes, disk)) in links {
            if self.links.insert(id, (bytes, disk)).is_some() {
                self.stat.bytes = self.stat.bytes.saturating_sub(bytes);
                self.stat.disk = self.stat.disk.saturating_sub(disk);
                twice += bytes;
            }
        }
        twice
    }
}

struct Walk<'a> {
    shared: &'a Shared,
    options: ScanOptions,
    id: u64,
    signal: &'a AtomicU8,
    finished: Vec<(PathBuf, DirStat)>,
    bytes: u64,
    published: Instant,
}

impl Walk<'_> {
    fn run(&mut self, root: &Path) {
        // Cached subtrees are skipped by popping walkdir's current directory,
        // which is only right if walkdir descended into it. Without a device
        // id we can't tell when it refused to, so don't reuse in that case.
        let reuse = cfg!(unix) || !self.options.one_file_system;
        let root_device = self
            .options
            .one_file_system
            .then(|| std::fs::metadata(root).ok().and_then(|m| device(&m)))
            .flatten();

        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());

        let mut stack: Vec<Frame> = Vec::new();
        let mut walker = WalkDir::new(root)
            .follow_links(self.options.follow_links)
            .same_file_system(self.options.one_file_system)
            .into_iter();

        while let Some(item) = walker.next() {
            if self.signal.load(Ordering::Relaxed) != RUN {
                return;
            }
            if self.published.elapsed() >= PUBLISH_INTERVAL {
                self.publish();
            }
            match item {
                Ok(entry) => {
                    self.unwind(&mut stack, entry.depth());
                    if entry.depth() > 0 && entry.file_type().is_dir() {
                        // Not descended into by walkdir, so just move on.
                        if let Some(root_device) = root_device
                            && entry.metadata().ok().and_then(|m| device(&m)) != Some(root_device)
                        {
                            continue;
                        }
                    }
                    if entry.depth() > 0
                        && enters_pseudo_fs(&canonical_root, &entry, self.options.follow_links)
                    {
                        if entry.file_type().is_dir() {
                            walker.skip_current_dir();
                        }
                        continue;
                    }
                    if entry.depth() > 0 && entry.file_type().is_dir() {
                        let known = reuse
                            .then(|| self.shared.lock().cache.get(entry.path()).copied())
                            .flatten();
                        // Which files are linked isn't cached, so those trees
                        // have to be walked again to count each file once.
                        if let Some(stat) = known.filter(|s| !s.linked) {
                            walker.skip_current_dir();
                            self.bytes += stat.bytes;
                            if let Some(parent) = stack.last_mut() {
                                parent.add_child(stat);
                            }
                            continue;
                        }
                    }
                    if entry.depth() == 0 || entry.file_type().is_dir() {
                        stack.push(Frame {
                            path: entry.into_path(),
                            stat: DirStat::EMPTY,
                            links: HashMap::new(),
                        });
                        continue;
                    }
                    let Some(dir) = stack.last_mut() else {
                        continue;
                    };
                    dir.stat.items += 1;
                    if entry.file_type().is_file() {
                        match entry.metadata() {
                            Ok(meta) => {
                                let size = (meta.len(), disk_size(&meta));
                                if let Some(id) = repeatable_id(&meta, self.options.follow_links) {
                                    dir.stat.linked = true;
                                    if dir.links.insert(id, size).is_some() {
                                        continue;
                                    }
                                }
                                dir.stat.bytes += size.0;
                                dir.stat.disk += size.1;
                                self.bytes += size.0;
                            }
                            Err(_) => dir.stat.state = Completeness::Partial,
                        }
                    }
                }
                // A link back to a parent: its content is already counted.
                Err(err) if err.loop_ancestor().is_some() => {}
                Err(err) => {
                    let unreadable = stack
                        .last()
                        .is_some_and(|f| f.stat.items == 0 && err.path() == Some(f.path.as_path()));
                    if !unreadable {
                        self.unwind(&mut stack, err.depth().max(1));
                    }
                    match stack.last_mut() {
                        Some(dir) if unreadable => dir.stat.state = Completeness::Denied,
                        Some(dir) => dir.stat.state = Completeness::Partial,
                        None => {
                            let stat = DirStat {
                                state: Completeness::Denied,
                                ..DirStat::EMPTY
                            };
                            self.finished.push((root.to_path_buf(), stat));
                        }
                    }
                }
            }
        }
        self.unwind(&mut stack, 0);
    }

    /// Closes directories until `depth` of them are left open.
    fn unwind(&mut self, stack: &mut Vec<Frame>, depth: usize) {
        while stack.len() > depth {
            let Some(done) = stack.pop() else { return };
            if let Some(parent) = stack.last_mut() {
                parent.add_child(done.stat);
                self.bytes -= parent.merge_links(done.links);
            }
            self.finished.push((done.path, done.stat));
        }
    }

    fn publish(&mut self) {
        self.published = Instant::now();
        let mut state = self.shared.lock();
        // Checked under the lock, so an invalidation can't slip in between.
        if self.signal.load(Ordering::Relaxed) == DISCARD {
            self.finished.clear();
            return;
        }
        state.cache.extend(self.finished.drain(..));
        if let Some(job) = state.running.iter_mut().find(|r| r.id == self.id) {
            job.bytes = self.bytes;
        }
        state.version += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::testutil::{TempDir, wait_until};

    const PLAIN: ScanOptions = ScanOptions {
        follow_links: false,
        one_file_system: false,
    };

    fn idle(s: &Scanner) {
        wait_until(|| !s.is_busy());
    }

    #[test]
    fn one_walk_records_every_subdirectory() {
        let tmp = TempDir::new("scan-sub");
        tmp.file("a/x", 100);
        tmp.file("a/b/y", 20);
        tmp.file("a/b/c/z", 3);
        let s = Scanner::new(PLAIN);
        s.request(vec![tmp.path().join("a")], vec![]);
        idle(&s);
        for (dir, bytes, items) in [("a", 123, 5), ("a/b", 23, 3), ("a/b/c", 3, 1)] {
            let stat = s.stat(&tmp.path().join(dir)).unwrap();
            assert_eq!((stat.bytes, stat.items), (bytes, items), "{dir}");
            assert_eq!(stat.state, Completeness::Full);
        }
    }

    #[test]
    fn a_new_view_replaces_the_queue_without_duplicates() {
        // No workers: only the queue is of interest.
        let s = Scanner::with_workers(PLAIN, 0);
        let p = |n: &str| PathBuf::from(n);
        s.request(vec![p("/old1"), p("/old2")], vec![]);
        s.request(
            vec![p("/new"), p("/new"), p("/both")],
            vec![p("/both"), p("/old2")],
        );
        let queue: Vec<_> = s.shared.lock().queue.iter().cloned().collect();
        assert_eq!(queue, [p("/new"), p("/both"), p("/old2")]);
    }

    #[test]
    fn a_new_view_stops_stale_jobs() {
        let s = Scanner::with_workers(PLAIN, 0);
        let signals: Vec<_> = ["/stale", "/wanted"]
            .iter()
            .enumerate()
            .map(|(id, path)| {
                let signal = Arc::new(AtomicU8::new(RUN));
                s.shared.lock().running.push(Running {
                    id: id as u64,
                    path: PathBuf::from(path),
                    signal: signal.clone(),
                    bytes: 0,
                });
                signal
            })
            .collect();
        s.request(vec![PathBuf::from("/wanted")], vec![]);
        assert_eq!(signals[0].load(Ordering::Relaxed), STOP);
        assert_eq!(signals[1].load(Ordering::Relaxed), RUN);
        assert!(s.shared.lock().queue.is_empty());
    }

    #[test]
    fn invalidate_drops_ancestors_and_subtree_only() {
        let tmp = TempDir::new("scan-inv");
        tmp.file("a/b/c/z", 3);
        tmp.file("a/other/y", 5);
        let s = Scanner::new(PLAIN);
        s.request(vec![tmp.path().to_path_buf()], vec![]);
        idle(&s);
        s.invalidate(&[tmp.path().join("a/b")]);
        for gone in ["", "a", "a/b", "a/b/c"] {
            assert!(s.stat(&tmp.path().join(gone)).is_none(), "{gone}");
        }
        assert_eq!(s.stat(&tmp.path().join("a/other")).unwrap().bytes, 5);

        // The rescan reuses what is left and gets the same answer.
        s.request(vec![tmp.path().to_path_buf()], vec![]);
        idle(&s);
        let stat = s.stat(tmp.path()).unwrap();
        assert_eq!((stat.bytes, stat.items), (8, 6));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_directories_are_denied_and_make_parents_partial() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("scan-denied");
        tmp.file("a/ok", 7);
        tmp.file("a/locked/x", 9);
        tmp.file("a/zz/after", 1);
        let locked = tmp.path().join("a/locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable_anyway = std::fs::read_dir(&locked).is_ok(); // running as root
        let s = Scanner::new(PLAIN);
        s.request(vec![tmp.path().join("a")], vec![]);
        idle(&s);
        let (inner, outer) = (s.stat(&locked), s.stat(&tmp.path().join("a")));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !readable_anyway {
            assert_eq!(inner.unwrap().state, Completeness::Denied);
            assert_eq!(outer.unwrap().state, Completeness::Partial);
            assert_eq!(outer.unwrap().bytes, 8);
        }
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_count_once_in_every_directory() {
        let tmp = TempDir::new("scan-links");
        let file = tmp.file("top/a/file", 100);
        tmp.file("top/b/own", 1);
        std::fs::hard_link(&file, tmp.path().join("top/a/again")).unwrap();
        std::fs::hard_link(&file, tmp.path().join("top/b/link")).unwrap();
        let s = Scanner::new(PLAIN);
        let check = |s: &Scanner| {
            for (dir, bytes) in [("top", 101), ("top/a", 100), ("top/b", 101)] {
                assert_eq!(s.stat(&tmp.path().join(dir)).unwrap().bytes, bytes, "{dir}");
            }
        };
        // Children first, so that the parent meets them in the cache...
        let children = vec![tmp.path().join("top/a"), tmp.path().join("top/b")];
        s.request(children, vec![]);
        idle(&s);
        s.request(vec![tmp.path().join("top")], vec![]);
        idle(&s);
        check(&s);
        // ...and all in one walk.
        s.invalidate(&[tmp.path().to_path_buf()]);
        s.request(vec![tmp.path().join("top")], vec![]);
        idle(&s);
        check(&s);
    }
}
