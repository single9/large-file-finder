//! Application state and event handling.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::DefaultTerminal;
use ratatui::layout::{Position, Rect};

use super::TuiOptions;
use super::delete::{DeleteMsg, Deletion, Failure, Report};
use super::input::{self, TextInput};
use super::model::{
    CacheCategory, Entry, Kind, SelectedItem, Size, SortKey, ViewKind, device, disk_space, drives,
    drop_nested,
};
use super::scanner::{ScanOptions, Scanner};
use super::search::Search;
use super::text;
use super::theme::Theme;
use crate::cache_paths::{home_dir, is_protected_canonical};
use crate::scan::{is_pseudo_fs_outside, repeatable_id};

const STATUS_LIFETIME: Duration = Duration::from_secs(5);
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
const WHEEL_STEP: isize = 3;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Normal,
    Filter,
    MinSize,
    GotoPath,
    ConfirmDelete,
    ConfirmQuit,
    CleanMenu,
    Selection,
    Failures,
    Help,
}

pub struct Status {
    pub text: String,
    /// Errors stay until the next key press, the rest expires.
    pub error: bool,
    since: Instant,
}

pub struct App {
    pub(super) theme: Theme,
    pub(super) current_dir: PathBuf,
    pub(super) view: ViewKind,
    pub(super) mode: Mode,
    pub(super) quit: bool,

    pub(super) entries: Vec<Entry>,
    /// Indices into `entries` that pass the filters, in display order.
    pub(super) filtered: Vec<usize>,
    pub(super) cursor: usize,
    /// First visible row; maintained by the renderer.
    pub(super) offset: usize,
    /// The cursor stays on the top row, whatever sorts there, until the user
    /// moves; without it, sizes arriving would drag the cursor down the list.
    pinned: bool,
    /// Entry under the cursor when a directory was last left.
    remembered: HashMap<PathBuf, PathBuf>,

    pub(super) filter: String,
    filter_before_edit: String,
    pub(super) min_size: u64,
    pub(super) sort_key: SortKey,
    pub(super) reversed: bool,
    pub(super) dirs_first: bool,
    pub(super) input: TextInput,
    pub(super) completions: Vec<String>,

    pub(super) status: Option<Status>,
    pub(super) tick: usize,
    pub(super) details: bool,
    /// Free and total bytes of the disk holding `current_dir`.
    pub(super) disk: Option<(u64, u64)>,
    pub(super) menu_cursor: usize,
    /// First visible line of the open overlay; clamped by the renderer, which
    /// also records how many lines fit in `page`.
    pub(super) scroll: usize,
    pub(super) page: usize,

    /// Set when entries share hard-linked files, which makes the total of the
    /// directory smaller than their sum: it is then scanned as a whole.
    needs_own_total: bool,

    options: ScanOptions,
    pub(super) scanner: Scanner,
    scan_version: u64,
    pub(super) search: Option<Search>,
    search_version: u64,

    /// Cross-folder selection; survives navigation until deleted or removed.
    pub(super) selection: Vec<SelectedItem>,
    pub(super) selection_cursor: usize,
    /// Snapshot taken when entering `Mode::ConfirmDelete`. The review screen
    /// shows it and the deletion consumes it, so the two can't differ.
    pub(super) pending_delete: Vec<SelectedItem>,
    /// Whether the review has actually been on screen, so that a `y` already
    /// in the input queue can't confirm something nobody has seen.
    pub(super) review_seen: bool,
    pub(super) deletion: Option<Deletion>,
    pub(super) failures: Vec<Failure>,

    /// Where the rows were last drawn, for mouse clicks.
    pub(super) rows_area: Rect,
    last_click: Option<(Instant, PathBuf)>,
    home: Option<PathBuf>,
}

impl App {
    pub fn new(opts: TuiOptions) -> Self {
        let options = ScanOptions {
            follow_links: opts.follow_links,
            one_file_system: opts.one_file_system,
        };
        let mut app = Self {
            theme: Theme::from_env(),
            current_dir: opts.root.canonicalize().unwrap_or(opts.root),
            view: ViewKind::Explorer,
            mode: Mode::Normal,
            quit: false,
            entries: Vec::new(),
            filtered: Vec::new(),
            cursor: 0,
            offset: 0,
            pinned: true,
            remembered: HashMap::new(),
            filter: String::new(),
            filter_before_edit: String::new(),
            min_size: opts.min_size,
            sort_key: SortKey::Size,
            reversed: false,
            dirs_first: false,
            input: TextInput::default(),
            completions: Vec::new(),
            status: None,
            tick: 0,
            details: false,
            disk: None,
            menu_cursor: 0,
            scroll: 0,
            page: 0,
            needs_own_total: false,
            options,
            scanner: Scanner::new(options),
            scan_version: 0,
            search: None,
            search_version: 0,
            selection: Vec::new(),
            selection_cursor: 0,
            pending_delete: Vec::new(),
            review_seen: false,
            deletion: None,
            failures: Vec::new(),
            rows_area: Rect::default(),
            last_click: None,
            home: home_dir(),
        };
        app.populate();
        app
    }

    // ---- event loop -----------------------------------------------------

    pub fn run(mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        let mut dirty = true;
        while !self.quit {
            if super::PANICKED.load(Ordering::Relaxed) {
                return Err(io::Error::other("a background task failed"));
            }
            dirty |= self.poll();
            let animating = self.is_animating();
            if dirty || animating {
                self.tick = self.tick.wrapping_add(1);
                terminal.draw(|f| self.draw(f))?;
                dirty = false;
            }

            let mut timeout = match (animating, &self.status) {
                (true, _) => Duration::from_millis(100),
                (false, Some(_)) => Duration::from_millis(250),
                (false, None) => Duration::from_secs(1),
            };
            // Everything already queued is handled before the next redraw, so
            // a burst of key repeats or wheel events can't lag behind.
            while !self.quit && event::poll(timeout)? {
                dirty |= self.handle_event(event::read()?);
                timeout = Duration::ZERO;
            }
        }
        Ok(())
    }

    /// Returns whether the event may have changed what is on screen.
    fn handle_event(&mut self, event: Event) -> bool {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
            Event::Mouse(mouse) => return self.handle_mouse(mouse),
            Event::Resize(..) => {}
            _ => return false,
        }
        true
    }

    pub(super) fn is_animating(&self) -> bool {
        self.deletion.is_some() || self.is_searching() || self.scanner.is_busy()
    }

    pub(super) fn is_searching(&self) -> bool {
        self.search.as_ref().is_some_and(|s| !s.progress().done)
    }

    /// Picks up results of background work. Returns whether anything changed.
    pub(super) fn poll(&mut self) -> bool {
        let mut changed = self.poll_sizes();
        changed |= self.poll_search();
        changed |= self.poll_delete();
        if let Some(status) = &self.status
            && !status.error
            && status.since.elapsed() >= STATUS_LIFETIME
        {
            self.status = None;
            changed = true;
        }
        changed
    }

    pub(super) fn info(&mut self, text: impl Into<String>) {
        self.set_status(text.into(), false);
    }

    fn error(&mut self, text: impl Into<String>) {
        self.set_status(text.into(), true);
    }

    fn set_status(&mut self, text: String, error: bool) {
        self.status = Some(Status {
            text,
            error,
            since: Instant::now(),
        });
    }

    #[cfg(test)]
    pub(super) fn age_status(&mut self, by: Duration) {
        if let Some(status) = &mut self.status {
            status.since = status.since.checked_sub(by).unwrap();
        }
    }

    // ---- loading views --------------------------------------------------

    /// Fills `entries` for the current view and queues missing sizes.
    fn populate(&mut self) {
        self.entries = match self.view {
            ViewKind::Explorer => self.read_current_dir(),
            ViewKind::Clean(category) => self.cache_entries(category),
            ViewKind::Largest => self.found_entries(),
            ViewKind::Drives => drives()
                .into_iter()
                .map(|path| self.dir_entry(path.to_string_lossy().into_owned(), path))
                .collect(),
        };
        self.disk = disk_space(&self.current_dir);
        self.needs_own_total = false;
        self.hydrate_selection();
        self.sort_entries();
        self.apply_filter();
        self.request_sizes();
        self.check_links();
    }

    fn read_current_dir(&mut self) -> Vec<Entry> {
        let read = loop {
            match fs::read_dir(&self.current_dir) {
                Ok(read) => break read,
                Err(err) => {
                    self.error(format!(
                        "cannot read {}: {err}",
                        text::show_path(&self.current_dir)
                    ));
                    // It may just have been deleted; carry on from above.
                    if !self.current_dir.pop() {
                        return Vec::new();
                    }
                }
            }
        };
        let current_device = self
            .options
            .one_file_system
            .then(|| fs::metadata(&self.current_dir).ok())
            .flatten()
            .and_then(|m| device(&m));

        let mut entries = Vec::new();
        for item in read.flatten() {
            let path = item.path();
            let meta = item.metadata().ok();
            let kind = match (&meta, item.file_type()) {
                (Some(meta), _) => Kind::of(meta.file_type()),
                (None, Ok(file_type)) => Kind::of(file_type),
                (None, Err(_)) => Kind::Other,
            };
            let followed = (kind == Kind::Link && self.options.follow_links)
                .then(|| fs::metadata(&path).ok())
                .flatten();
            let shown = followed.as_ref().or(meta.as_ref());
            let size = match shown {
                None => Size::Denied,
                Some(m) if m.is_dir() => {
                    let elsewhere = current_device.is_some() && device(m) != current_device;
                    let target = match followed {
                        Some(_) => path.canonicalize().unwrap_or_else(|_| path.clone()),
                        None => path.clone(),
                    };
                    if elsewhere || is_pseudo_fs_outside(&self.current_dir, &target) {
                        Size::Skipped
                    } else {
                        self.scanner.size(&path)
                    }
                }
                Some(m) => Size::Known(m.len()),
            };
            entries.push(Entry {
                name: text::clean(&item.file_name().to_string_lossy()),
                protected: is_protected_canonical(&path),
                path,
                kind,
                size,
                meta,
                contents_only: false,
                selected: false,
            });
        }
        entries
    }

    fn dir_entry(&self, name: String, path: PathBuf) -> Entry {
        Entry {
            name,
            kind: Kind::Dir,
            size: self.scanner.size(&path),
            meta: fs::symlink_metadata(&path).ok(),
            protected: is_protected_canonical(&path),
            path,
            contents_only: false,
            selected: false,
        }
    }

    fn cache_entries(&self, category: CacheCategory) -> Vec<Entry> {
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for candidate in category.candidates() {
            let Ok(path) = candidate.path.canonicalize() else {
                continue; // not present on this machine
            };
            if !path.is_dir() || !seen.insert(path.clone()) {
                continue;
            }
            let name = format!("{}  ({})", candidate.label, text::show_path(&path));
            let mut entry = self.dir_entry(name, path);
            entry.contents_only = candidate.contents_only;
            // Emptying it is what this view is for, and that is allowed.
            entry.protected &= !candidate.contents_only;
            entries.push(entry);
        }
        entries
    }

    fn found_entries(&mut self) -> Vec<Entry> {
        let Some(search) = &self.search else {
            return Vec::new();
        };
        let progress = search.progress();
        self.search_version = progress.version;
        progress
            .found
            .iter()
            .map(|(path, meta)| Entry {
                name: text::clean(
                    &path
                        .strip_prefix(&search.root)
                        .unwrap_or(path)
                        .to_string_lossy(),
                ),
                path: path.clone(),
                kind: Kind::File,
                size: Size::Known(meta.len()),
                meta: Some(meta.clone()),
                protected: is_protected_canonical(path),
                contents_only: false,
                selected: false,
            })
            .collect()
    }

    /// Marks freshly loaded entries that are part of the persistent selection.
    fn hydrate_selection(&mut self) {
        let selected: HashSet<&Path> = self.selection.iter().map(|s| s.path.as_path()).collect();
        for entry in &mut self.entries {
            entry.selected = selected.contains(entry.path.as_path());
        }
    }

    /// Tells the scanner what is wanted now: first what is on screen, then
    /// what is selected or under review elsewhere.
    fn request_sizes(&self) {
        // Filtered-out entries come last, but still count towards the total.
        let shown = self.filtered.iter().map(|&i| &self.entries[i]);
        let view = shown
            .chain(&self.entries)
            .filter(|e| e.size.is_pending())
            .map(|e| e.path.clone())
            .collect();
        let keep = self
            .selection
            .iter()
            .chain(&self.pending_delete)
            .filter(|i| i.size.is_pending())
            .map(|i| i.path.clone())
            .chain(self.needs_own_total.then(|| self.current_dir.clone()))
            .collect();
        self.scanner.request(view, keep);
    }

    /// Once all entries are known, finds out whether their sizes add up.
    fn check_links(&mut self) {
        if self.needs_own_total
            || self.view != ViewKind::Explorer
            || self.entries.iter().any(|e| e.size.is_pending())
        {
            return;
        }
        let linked = |e: &Entry| match (e.kind, &e.meta) {
            (Kind::File, Some(meta)) => repeatable_id(meta, self.options.follow_links).is_some(),
            _ => self.scanner.stat(&e.path).is_some_and(|s| s.linked),
        };
        if self.entries.iter().any(linked) {
            self.needs_own_total = true;
            self.request_sizes();
        }
    }

    /// Reloads the current view, keeping the cursor where it was.
    fn reload(&mut self) {
        let target = self.cursor_target();
        self.populate();
        self.restore_cursor(target);
    }

    fn open_view(&mut self, view: ViewKind) {
        self.remember_cursor();
        self.view = view;
        self.mode = Mode::Normal;
        self.filter.clear();
        self.cursor = 0;
        self.offset = 0;
        self.pinned = true;
        self.search = (view == ViewKind::Largest)
            .then(|| Search::start(self.current_dir.clone(), self.options));
        self.populate();
    }

    /// Shows a directory in the explorer, whichever view was active before.
    /// The cursor goes to `focus`, or to where it was on the last visit.
    pub(super) fn open_dir(&mut self, dir: PathBuf, focus: Option<PathBuf>) {
        if let Err(err) = fs::read_dir(&dir) {
            self.error(format!("cannot open {}: {err}", text::show_path(&dir)));
            return;
        }
        self.remember_cursor();
        self.current_dir = dir;
        let focus = focus.or_else(|| self.remembered.get(&self.current_dir).cloned());
        self.open_view(ViewKind::Explorer);
        if focus.is_some() {
            self.pinned = false;
            self.restore_cursor(focus);
        }
    }

    fn leave_view(&mut self) {
        let dir = self.current_dir.clone();
        if fs::read_dir(&dir).is_ok() {
            self.open_dir(dir, None);
        } else {
            self.open_view(ViewKind::Explorer);
        }
    }

    fn remember_cursor(&mut self) {
        if self.view == ViewKind::Explorer
            && !self.pinned
            && let Some(target) = self.cursor_target()
            && target.parent() == Some(self.current_dir.as_path())
        {
            self.remembered.insert(self.current_dir.clone(), target);
        }
    }

    // ---- sorting, filtering, cursor -------------------------------------

    fn sort_entries(&mut self) {
        match self.sort_key {
            SortKey::Size => self.entries.sort_by(|a, b| {
                let by_size = b.size.bytes().cmp(&a.size.bytes());
                by_size.then_with(|| a.name.cmp(&b.name))
            }),
            SortKey::Name => self
                .entries
                .sort_by_cached_key(|e| (e.name.to_lowercase(), e.name.clone())),
            SortKey::Modified => self
                .entries
                .sort_by_cached_key(|e| (std::cmp::Reverse(e.modified()), e.name.clone())),
        }
        if self.reversed {
            self.entries.reverse();
        }
        if self.dirs_first {
            self.entries.sort_by_key(|e| e.kind != Kind::Dir);
        }
    }

    pub(super) fn apply_filter(&mut self) {
        let filter = self.filter.to_lowercase();
        let big_enough = |size: Size| match size {
            Size::Known(bytes) => bytes >= self.min_size,
            // Not known to be too small, so it must not silently disappear.
            Size::Pending(_) | Size::Partial(_) | Size::Denied | Size::Skipped => true,
        };
        self.filtered = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| filter.is_empty() || e.name.to_lowercase().contains(&filter))
            .filter(|(_, e)| big_enough(e.size))
            .map(|(i, _)| i)
            .collect();
        self.cursor = self.cursor.min(self.filtered.len().saturating_sub(1));
    }

    /// Re-sorts and re-filters without moving the cursor to another entry.
    pub(super) fn rearrange(&mut self) {
        let target = self.cursor_target();
        self.sort_entries();
        self.apply_filter();
        self.restore_cursor(target);
    }

    pub(super) fn current(&self) -> Option<&Entry> {
        self.filtered.get(self.cursor).map(|&i| &self.entries[i])
    }

    /// Path under the cursor, captured before a re-sort so it can be found
    /// again afterwards — `cursor` is a bare index and would otherwise end up
    /// on a different entry, which is dangerous right before a delete.
    fn cursor_target(&self) -> Option<PathBuf> {
        self.current().map(|e| e.path.clone())
    }

    fn restore_cursor(&mut self, target: Option<PathBuf>) {
        if self.pinned {
            self.cursor = 0;
        } else if let Some(target) = target
            && let Some(pos) = self
                .filtered
                .iter()
                .position(|&i| self.entries[i].path == target)
        {
            self.cursor = pos;
        }
    }

    fn move_by(&mut self, delta: isize) {
        self.pinned = false;
        let last = self.filtered.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    /// Sum over the whole view, the base for the share column.
    pub(super) fn view_total(&self) -> u64 {
        match (&self.search, self.view) {
            (Some(search), ViewKind::Largest) => search.progress().bytes,
            _ => {
                let own = self
                    .needs_own_total
                    .then(|| self.scanner.stat(&self.current_dir));
                own.flatten()
                    .map_or_else(|| self.sum_of_entries(), |s| s.bytes)
            }
        }
    }

    fn sum_of_entries(&self) -> u64 {
        // The few bytes of a symlink itself are not file content.
        let counted = |e: &&Entry| e.kind != Kind::Link || self.options.follow_links;
        let sizes = self.entries.iter().filter(counted).map(|e| e.size.bytes());
        sizes.sum()
    }

    // ---- background results ---------------------------------------------

    fn poll_sizes(&mut self) -> bool {
        let version = self.scanner.version();
        if version == self.scan_version {
            return false;
        }
        self.scan_version = version;

        let scanner = &self.scanner;
        let update = |path: &Path, size: &mut Size| {
            if !size.is_pending() {
                return false;
            }
            let new = scanner.size(path);
            std::mem::replace(size, new) != new
        };
        let mut resort = false;
        for e in &mut self.entries {
            resort |= update(&e.path, &mut e.size);
        }
        for item in self.selection.iter_mut().chain(&mut self.pending_delete) {
            update(&item.path, &mut item.size);
        }
        if resort {
            self.rearrange();
        }
        self.check_links();
        true
    }

    fn poll_search(&mut self) -> bool {
        let Some(search) = &self.search else {
            return false;
        };
        let version = search.progress().version;
        if version == self.search_version {
            return false;
        }
        self.reload();
        true
    }

    fn poll_delete(&mut self) -> bool {
        let Some(deletion) = &mut self.deletion else {
            return false;
        };
        let report = loop {
            match deletion.rx.try_recv() {
                Ok(DeleteMsg::Progress { done, path }) => {
                    deletion.done = done;
                    deletion.current = path;
                }
                Ok(DeleteMsg::Finished(report)) => break report,
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => {
                    break Report {
                        deleted: 0,
                        failures: vec![Failure {
                            path: deletion.current.clone(),
                            reason: "deletion stopped unexpectedly".into(),
                        }],
                    };
                }
            }
        };
        if let Some(deletion) = self.deletion.take() {
            self.finish_delete(deletion.paths, report);
        }
        true
    }

    fn finish_delete(&mut self, mut paths: Vec<PathBuf>, report: Report) {
        if self.options.follow_links {
            // The same files may have been counted through links anywhere.
            let roots: HashSet<PathBuf> = paths
                .iter()
                .filter_map(|p| p.ancestors().last().map(Path::to_path_buf))
                .collect();
            paths.extend(roots);
        }
        self.scanner.invalidate(&paths);

        if let Some(search) = &self.search {
            if search.progress().done {
                let exists = |path: &Path| fs::symlink_metadata(path).is_ok();
                search.progress().found.retain(|(path, _)| exists(path));
            } else {
                // It may already have recorded files that no longer exist.
                self.search = Some(Search::start(search.root.clone(), self.options));
            }
        }
        self.reload();

        let deleted = text::plural(report.deleted, "item");
        let failed = report.failures.len();
        self.failures = report.failures;
        if failed == 0 {
            self.info(format!("deleted {deleted}"));
        } else {
            self.error(format!(
                "deleted {deleted}, {failed} failed — press e to see why"
            ));
        }
    }

    // ---- selection and deletion -----------------------------------------

    fn toggle_select(&mut self) {
        let Some(&i) = self.filtered.get(self.cursor) else {
            return;
        };
        let entry = &mut self.entries[i];
        if entry.selected {
            entry.selected = false;
            let path = entry.path.clone();
            self.selection.retain(|s| s.path != path);
        } else if entry.protected {
            let name = entry.name.clone();
            self.error(format!("\"{name}\" is protected and cannot be removed"));
            return;
        } else {
            entry.selected = true;
            self.selection.push(SelectedItem::from_entry(entry));
        }
        self.move_by(1);
    }

    /// Selects everything visible, or deselects it if it all is already.
    fn toggle_all(&mut self) {
        let selectable: Vec<usize> = self
            .filtered
            .iter()
            .copied()
            .filter(|&i| !self.entries[i].protected)
            .collect();
        if selectable.iter().all(|&i| self.entries[i].selected) {
            let visible: HashSet<&Path> = selectable
                .iter()
                .map(|&i| self.entries[i].path.as_path())
                .collect();
            self.selection
                .retain(|s| !visible.contains(s.path.as_path()));
        } else {
            for &i in &selectable {
                if !self.entries[i].selected {
                    self.selection
                        .push(SelectedItem::from_entry(&self.entries[i]));
                }
            }
        }
        self.hydrate_selection();
    }

    fn start_review(&mut self) {
        if self.deletion.is_some() {
            self.error("a deletion is still running");
            return;
        }
        let items: Vec<SelectedItem> = if self.selection.is_empty() {
            let current = self.current().map(SelectedItem::from_entry);
            current.into_iter().collect()
        } else {
            drop_nested(&self.selection)
        };
        if let Some(item) = items.iter().find(|i| i.is_refused()) {
            self.error(format!(
                "refused: {} is protected and cannot be removed",
                text::show_path(&item.path)
            ));
        } else if !items.is_empty() {
            self.pending_delete = items;
            self.review_seen = false;
            self.open_overlay(Mode::ConfirmDelete);
        }
    }

    fn start_delete(&mut self) {
        let items = std::mem::take(&mut self.pending_delete);
        // The batch is resolved by confirming it, whatever comes of it.
        self.selection.clear();
        self.hydrate_selection();
        self.failures.clear();
        self.deletion = Some(Deletion::start(items));
    }

    // ---- keys -----------------------------------------------------------

    fn open_overlay(&mut self, mode: Mode) {
        self.mode = mode;
        self.scroll = 0;
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }
        if self.status.as_ref().is_some_and(|s| s.error) {
            self.status = None;
        }
        match self.mode {
            Mode::Normal => self.handle_normal_key(key),
            Mode::Filter | Mode::MinSize | Mode::GotoPath => self.handle_input_key(key),
            Mode::ConfirmDelete => self.handle_review_key(key),
            Mode::ConfirmQuit => match key.code {
                KeyCode::Char('y' | 'Y' | 'q') => self.quit = true,
                _ => self.mode = Mode::Normal,
            },
            Mode::CleanMenu => self.handle_clean_menu_key(key.code),
            Mode::Selection => self.handle_selection_key(key),
            Mode::Failures | Mode::Help => {
                if !self.scroll_key(key)
                    && matches!(key.code, KeyCode::Esc | KeyCode::Char('?' | 'q' | 'e'))
                {
                    self.mode = Mode::Normal;
                }
            }
        }
    }

    /// Distance a movement key covers in a list `page` rows high.
    fn movement(key: KeyEvent, page: usize) -> Option<isize> {
        let page = page.max(1) as isize;
        let half = (page / 2).max(1);
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('u') => Some(-half),
                KeyCode::Char('d') => Some(half),
                _ => None,
            };
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => Some(-1),
            KeyCode::Down | KeyCode::Char('j') => Some(1),
            KeyCode::PageUp => Some(-page),
            KeyCode::PageDown => Some(page),
            KeyCode::Home => Some(isize::MIN),
            KeyCode::End | KeyCode::Char('G') => Some(isize::MAX),
            _ => None,
        }
    }

    fn scroll_key(&mut self, key: KeyEvent) -> bool {
        let Some(delta) = Self::movement(key, self.page) else {
            return false;
        };
        self.scroll = self.scroll.saturating_add_signed(delta);
        true
    }

    fn handle_normal_key(&mut self, key: KeyEvent) {
        let page = usize::from(self.rows_area.height);
        if let Some(delta) = Self::movement(key, page) {
            self.move_by(delta);
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return;
        }
        self.pinned = false;
        match key.code {
            KeyCode::Char('q') => {
                if self.selection.is_empty() && self.deletion.is_none() {
                    self.quit = true;
                } else {
                    self.mode = Mode::ConfirmQuit;
                }
            }
            KeyCode::Esc => self.back_out(),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.enter_current(),
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => self.go_parent(),
            KeyCode::Char(' ') => self.toggle_select(),
            KeyCode::Char('a') => self.toggle_all(),
            KeyCode::Char('u') => {
                self.selection.clear();
                self.hydrate_selection();
            }
            KeyCode::Char('v') => {
                if self.selection.is_empty() {
                    self.info("nothing selected — press space to select");
                } else {
                    self.selection_cursor = 0;
                    self.open_overlay(Mode::Selection);
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => self.start_review(),
            KeyCode::Char('e') => {
                if self.failures.is_empty() {
                    self.info("no delete errors");
                } else {
                    self.open_overlay(Mode::Failures);
                }
            }
            KeyCode::Char('/') => {
                self.mode = Mode::Filter;
                self.filter_before_edit = self.filter.clone();
                self.input.set(self.filter.clone());
            }
            KeyCode::Char('m') => {
                self.mode = Mode::MinSize;
                self.input.set("");
            }
            KeyCode::Char('g') => {
                self.mode = Mode::GotoPath;
                self.completions.clear();
                let mut path = text::show_path(&self.current_dir);
                if !path.ends_with(std::path::is_separator) {
                    path.push(std::path::MAIN_SEPARATOR);
                }
                self.input.set(path);
            }
            KeyCode::Char('f') => self.open_view(ViewKind::Largest),
            KeyCode::Char('o') => self.open_containing(),
            KeyCode::Char('i') => self.details = !self.details,
            KeyCode::Char('D') if cfg!(windows) => self.open_view(ViewKind::Drives),
            KeyCode::Char('?') => self.open_overlay(Mode::Help),
            KeyCode::Char('c') => {
                self.menu_cursor = 0;
                self.open_overlay(Mode::CleanMenu);
            }
            KeyCode::Char('s') => {
                self.sort_key = self.sort_key.next();
                self.reversed = false;
                self.rearrange();
            }
            KeyCode::Char('S') => {
                self.reversed = !self.reversed;
                self.rearrange();
            }
            KeyCode::Char('t') => {
                self.dirs_first = !self.dirs_first;
                self.rearrange();
            }
            KeyCode::Char('r') => self.refresh(),
            _ => {}
        }
    }

    /// `Esc` undoes one thing at a time and never quits.
    fn back_out(&mut self) {
        if self.details {
            self.details = false;
        } else if !self.filter.is_empty() {
            self.set_filter(String::new());
        } else if self.min_size > 0 {
            self.min_size = 0;
            self.rearrange();
        } else if self.view != ViewKind::Explorer {
            self.leave_view();
        } else {
            self.info("press q to quit");
        }
    }

    fn refresh(&mut self) {
        match self.view {
            ViewKind::Explorer => self
                .scanner
                .invalidate(std::slice::from_ref(&self.current_dir)),
            ViewKind::Clean(_) | ViewKind::Drives => {
                let paths: Vec<_> = self.entries.iter().map(|e| e.path.clone()).collect();
                self.scanner.invalidate(&paths);
            }
            ViewKind::Largest => {
                self.search = Some(Search::start(self.current_dir.clone(), self.options));
            }
        }
        self.reload();
    }

    fn enter_current(&mut self) {
        let Some(entry) = self.current() else {
            return;
        };
        let path = entry.path.clone();
        match entry.kind {
            Kind::Dir => self.open_dir(path, None),
            // Resolved, so that every path in the app names the real location.
            Kind::Link if path.is_dir() => match path.canonicalize() {
                Ok(target) => self.open_dir(target, None),
                Err(err) => self.error(format!("cannot open {}: {err}", text::show_path(&path))),
            },
            _ if self.view == ViewKind::Explorer => self.details = true,
            _ => self.open_containing(),
        }
    }

    fn open_containing(&mut self) {
        if self.view == ViewKind::Explorer {
            self.info("already in the containing folder");
        } else if let Some(path) = self.cursor_target()
            && let Some(parent) = path.parent()
        {
            self.open_dir(parent.to_path_buf(), Some(path));
        }
    }

    fn go_parent(&mut self) {
        match self.view {
            ViewKind::Clean(_) | ViewKind::Largest => self.leave_view(),
            ViewKind::Drives => {}
            ViewKind::Explorer => {
                if let Some(parent) = self.current_dir.parent() {
                    let child = self.current_dir.clone();
                    self.open_dir(parent.to_path_buf(), Some(child));
                } else if cfg!(windows) {
                    // Drive roots have no parent; offer the other drives.
                    self.open_view(ViewKind::Drives);
                }
            }
        }
    }

    fn handle_clean_menu_key(&mut self, code: KeyCode) {
        let last = CacheCategory::ALL.len() - 1;
        match code {
            KeyCode::Esc | KeyCode::Char('q') => self.mode = Mode::Normal,
            KeyCode::Up | KeyCode::Char('k') => {
                self.menu_cursor = self.menu_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.menu_cursor = (self.menu_cursor + 1).min(last);
            }
            KeyCode::Char('1') => self.open_view(ViewKind::Clean(CacheCategory::Ai)),
            KeyCode::Char('2') => self.open_view(ViewKind::Clean(CacheCategory::System)),
            KeyCode::Enter => {
                self.open_view(ViewKind::Clean(CacheCategory::ALL[self.menu_cursor]));
            }
            _ => {}
        }
    }

    fn handle_selection_key(&mut self, key: KeyEvent) {
        if let Some(delta) = Self::movement(key, self.page) {
            self.move_selection_cursor(delta);
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('v' | 'q') => self.mode = Mode::Normal,
            KeyCode::Char(' ' | 'x') | KeyCode::Backspace | KeyCode::Delete => {
                if self.selection_cursor < self.selection.len() {
                    self.selection.remove(self.selection_cursor);
                }
                self.move_selection_cursor(0);
                self.hydrate_selection();
                if self.selection.is_empty() {
                    self.mode = Mode::Normal;
                }
            }
            KeyCode::Char('u') => {
                self.selection.clear();
                self.hydrate_selection();
                self.mode = Mode::Normal;
            }
            KeyCode::Char('d') => {
                self.mode = Mode::Normal;
                self.start_review();
            }
            _ => {}
        }
    }

    fn move_selection_cursor(&mut self, delta: isize) {
        let last = self.selection.len().saturating_sub(1);
        self.selection_cursor = self.selection_cursor.saturating_add_signed(delta).min(last);
    }

    fn handle_review_key(&mut self, key: KeyEvent) {
        if self.scroll_key(key) {
            return;
        }
        match key.code {
            KeyCode::Char('y' | 'Y') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.review_seen {
                    self.start_delete();
                    self.mode = Mode::Normal;
                } else {
                    self.error("nothing deleted: the list has not been shown yet");
                }
            }
            KeyCode::Esc | KeyCode::Char('n' | 'N' | 'q') => {
                self.pending_delete.clear();
                self.mode = Mode::Normal;
            }
            _ => {}
        }
    }

    fn handle_input_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                if self.mode == Mode::Filter {
                    self.set_filter(self.filter_before_edit.clone());
                }
                self.mode = Mode::Normal;
            }
            KeyCode::Enter => self.commit_input(),
            KeyCode::Tab if self.mode == Mode::GotoPath => {
                let (completed, choices) =
                    input::complete(self.input.text(), &self.current_dir, self.home.as_deref());
                self.input.set(completed);
                self.completions = choices;
            }
            _ => {
                if self.input.handle(key) {
                    self.completions.clear();
                    if self.mode == Mode::Filter {
                        self.set_filter(self.input.text().to_string());
                    }
                }
            }
        }
    }

    fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.rearrange();
    }

    /// On an error the input stays open so it can be corrected.
    fn commit_input(&mut self) {
        match self.mode {
            Mode::MinSize => {
                self.min_size = match self.input.text().trim() {
                    "" => 0,
                    typed => match crate::parse_size(typed) {
                        Ok(size) => size,
                        Err(err) => return self.error(err),
                    },
                };
                self.rearrange();
            }
            Mode::GotoPath => {
                let path =
                    input::resolve(self.input.text(), &self.current_dir, self.home.as_deref());
                let path = match path.canonicalize() {
                    Ok(path) => path,
                    Err(err) => {
                        return self.error(format!("{}: {err}", text::show_path(&path)));
                    }
                };
                match path.parent() {
                    Some(parent) if !path.is_dir() => {
                        self.open_dir(parent.to_path_buf(), Some(path));
                    }
                    _ => self.open_dir(path, None),
                }
            }
            _ => {}
        }
        self.mode = Mode::Normal;
    }

    // ---- mouse ----------------------------------------------------------

    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        let delta = match mouse.kind {
            MouseEventKind::ScrollUp => -WHEEL_STEP,
            MouseEventKind::ScrollDown => WHEEL_STEP,
            MouseEventKind::Down(MouseButton::Left) if self.mode == Mode::Normal => {
                return self.click(Position::new(mouse.column, mouse.row));
            }
            _ => return false,
        };
        match self.mode {
            Mode::Normal => self.move_by(delta),
            Mode::Selection => self.move_selection_cursor(delta),
            Mode::ConfirmDelete | Mode::Failures | Mode::Help => {
                self.scroll = self.scroll.saturating_add_signed(delta);
            }
            _ => return false,
        }
        true
    }

    fn click(&mut self, at: Position) -> bool {
        if !self.rows_area.contains(at) {
            return false;
        }
        let row = self.offset + usize::from(at.y - self.rows_area.y);
        if row >= self.filtered.len() {
            return false;
        }
        self.pinned = false;
        self.cursor = row;
        let path = self.cursor_target();
        let again = self
            .last_click
            .take()
            .is_some_and(|(when, last)| when.elapsed() < DOUBLE_CLICK && Some(last) == path);
        if again {
            self.enter_current();
        } else {
            self.last_click = path.map(|p| (Instant::now(), p));
        }
        true
    }
}
