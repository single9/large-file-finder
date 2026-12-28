//! Rendering. Everything is laid out by display width and must cope with any
//! terminal size, however small.

use std::path::Path;
use std::time::SystemTime;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Margin, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};

use super::app::{App, Mode};
use super::model::{
    CacheCategory, Entry, Kind, SelectedItem, Size, SortKey, Total, ViewKind, drop_nested,
};
use super::text;
use crate::scan::disk_size;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Terminal width from which the details sit beside the list.
const SIDE_PANEL_FROM: u16 = 100;
const SIDE_PANEL_WIDTH: u16 = 38;

type Hints = &'static [(&'static str, &'static str)];

const HELP: &[(&str, Hints)] = &[
    (
        "Navigate",
        &[
            ("↑/↓, j/k", "move"),
            ("PgUp/PgDn, ^U/^D", "move by a page / half a page"),
            ("Home, End/G", "first / last"),
            ("→, enter, l", "open directory / file details"),
            ("←, backspace, h", "go up"),
            ("g", "go to path (Tab completes)"),
            ("o", "open the containing folder"),
            ("D", "list drives (Windows)"),
            ("mouse", "wheel, click, double click"),
        ],
    ),
    (
        "Find",
        &[
            ("f", "largest files below this folder"),
            ("/", "filter by name"),
            ("m", "minimum size (empty clears)"),
            ("s / S", "next sort order / reverse it"),
            ("t", "directories first"),
        ],
    ),
    (
        "Select and delete",
        &[
            ("space", "select, kept across folders"),
            ("a", "select / deselect all shown"),
            ("u", "clear the selection"),
            ("v", "view and edit the selection"),
            ("d, delete", "review, then delete with y"),
            ("e", "errors of the last deletion"),
            ("c", "clean caches and temp files"),
        ],
    ),
    (
        "Other",
        &[
            ("i", "details of the current entry"),
            ("r", "rescan"),
            ("esc", "back out one step"),
            ("q, ^C", "quit"),
        ],
    ),
];

/// What fits into one row of the list, decided from its width.
struct Columns {
    name: usize,
    bar: usize,
    percent: bool,
    modified: bool,
    size: bool,
}

impl Columns {
    const LEAD: usize = 5;
    const SIZE: usize = 11;
    const PERCENT: usize = 6;
    const MODIFIED: usize = 10;

    fn for_width(width: usize) -> Self {
        let bar = match width {
            0..54 => 0,
            54..90 => 8,
            _ => 14,
        };
        let percent = width >= 38;
        let modified = width >= 70;
        let size = width >= 18;
        let used = Self::LEAD
            + if bar > 0 { bar + 1 } else { 0 }
            + if percent { Self::PERCENT } else { 0 }
            + if modified { Self::MODIFIED } else { 0 }
            + if size { Self::SIZE } else { 0 };
        Self {
            name: width.saturating_sub(used),
            bar,
            percent,
            modified,
            size,
        }
    }
}

fn glyph(kind: Kind) -> &'static str {
    match kind {
        Kind::Dir => "▸",
        Kind::Link => "~",
        Kind::File => " ",
        Kind::Other => "?",
    }
}

/// Share of the total in percent; `None` while there is nothing to compare to.
fn share(size: Size, total: u64) -> Option<f64> {
    let known = !matches!(size, Size::Denied | Size::Skipped | Size::Pending(0));
    (known && total > 0).then(|| size.bytes() as f64 * 100.0 / total as f64)
}

fn percent(share: f64) -> String {
    match share {
        s if s >= 99.95 => "100%".into(),
        s if s > 0.0 && s < 0.1 => "<0.1%".into(),
        s => format!("{s:.1}%"),
    }
}

impl App {
    pub fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let header = match area.height {
            0..4 => 0,
            4..6 => 1,
            _ => 2,
        };
        let footer = u16::from(area.height >= 3);
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(header),
            Constraint::Min(0),
            Constraint::Length(footer),
        ])
        .areas(area);

        self.draw_header(f, head);
        if self.details && body.width >= SIDE_PANEL_FROM {
            let [list, side] =
                Layout::horizontal([Constraint::Min(0), Constraint::Length(SIDE_PANEL_WIDTH)])
                    .areas(body);
            self.draw_list(f, list);
            let block = self.block(" Details ", self.theme.border());
            let inner = block.inner(side);
            f.render_widget(block, side);
            f.render_widget(Paragraph::new(self.detail_lines(inner.width)), inner);
        } else {
            self.draw_list(f, body);
        }

        let above_footer = Rect {
            height: area.height - footer,
            ..area
        };
        match self.mode {
            Mode::ConfirmDelete => self.draw_review(f, above_footer),
            Mode::ConfirmQuit => self.draw_quit(f, above_footer),
            Mode::CleanMenu => self.draw_clean_menu(f, above_footer),
            Mode::Selection => self.draw_selection(f, above_footer),
            Mode::Failures => self.draw_failures(f, above_footer),
            Mode::Help => self.draw_help(f, above_footer),
            Mode::GotoPath => self.draw_goto(f, above_footer),
            Mode::Normal if self.details && body.width < SIDE_PANEL_FROM => {
                let lines = self.detail_lines(area.width.min(64).saturating_sub(2));
                let height = lines.len() as u16;
                let inner = self.modal(f, above_footer, 62, height, " Details ", false);
                f.render_widget(Paragraph::new(lines), inner);
            }
            Mode::Normal | Mode::Filter | Mode::MinSize => {}
        }
        self.draw_footer(f, foot);
    }

    fn block(&self, title: impl Into<String>, border: Style) -> Block<'static> {
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(border)
            .title(Span::styled(title.into(), self.theme.title()))
    }

    fn spinner(&self) -> &'static str {
        SPINNER[self.tick % SPINNER.len()]
    }

    // ---- header ---------------------------------------------------------

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let row = |y: u16| Rect {
            y: area.y + y,
            height: 1,
            ..area
        };
        let width = usize::from(area.width);
        if area.height >= 1 {
            let pending = self.entries.iter().filter(|e| e.size.is_pending()).count();
            let mut activity = if self.is_searching() {
                format!("{} searching ", self.spinner())
            } else if pending > 0 {
                format!("{} scanning {pending} ", self.spinner())
            } else if self.scanner.is_busy() {
                format!("{} scanning ", self.spinner())
            } else {
                String::new()
            };
            if width < text::width(&activity) + 16 {
                activity.clear();
            }
            let room = width.saturating_sub(text::width(&activity) + 6);
            let mut spans = vec![Span::styled(" lff  ", self.theme.title())];
            spans.extend(self.breadcrumb(room));
            f.render_widget(Line::from(spans), row(0));
            f.render_widget(
                Line::styled(activity, self.theme.ok()).alignment(Alignment::Right),
                row(0),
            );
        }
        if area.height >= 2 {
            let chips = self.chips(width.saturating_sub(1));
            let room = width.saturating_sub(chips.width() + 3);
            let mut info = String::new();
            for part in self.summary() {
                let sep = if info.is_empty() { "" } else { "  ·  " };
                if text::width(&info) + text::width(sep) + text::width(&part) > room {
                    break;
                }
                info += sep;
                info += &part;
            }
            f.render_widget(Line::styled(format!(" {info}"), self.theme.muted()), row(1));
            f.render_widget(chips.alignment(Alignment::Right), row(1));
        }
    }

    /// Path as `/ › home › me`, dropping components from the left to fit.
    fn breadcrumb(&self, room: usize) -> Vec<Span<'static>> {
        let shown = text::show_path(&self.current_dir);
        let mut parts: Vec<String> = Path::new(&shown)
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if cfg!(windows) {
            parts.retain(|p| p != "\\"); // `C:`, `\` → `C:`
        }
        let last = text::truncate_middle(&parts.pop().unwrap_or_default(), room);
        let mut used = text::width(&last);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let mut spans = vec![Span::styled(last, bold)];
        while let Some(mut part) = parts.pop() {
            // Keep room for an ellipsis unless this is the final one.
            let reserve = if parts.is_empty() { 0 } else { 4 };
            if used + text::width(&part) + 3 + reserve > room {
                parts.clear();
                part = "…".into();
            }
            used += text::width(&part) + 3;
            if used > room {
                break;
            }
            spans.push(Span::styled(" › ", self.theme.muted()));
            spans.push(Span::styled(part, self.theme.muted()));
        }
        spans.reverse();
        spans
    }

    fn summary(&self) -> Vec<String> {
        let mut parts = Vec::new();
        if let (ViewKind::Largest, Some(search)) = (self.view, &self.search) {
            let p = search.progress();
            parts.push(format!(
                "{} in {}",
                text::bytes(p.bytes),
                text::plural(p.files as usize, "file")
            ));
            if p.unreadable > 0 {
                parts.push(format!("{} unreadable", text::count(p.unreadable)));
            }
        } else {
            let exact = self
                .entries
                .iter()
                .all(|e| matches!(e.size, Size::Known(_)));
            parts.push(format!(
                "{}{} in {}",
                if exact { "" } else { "at least " },
                text::bytes(self.view_total()),
                text::plural(self.entries.len(), "item")
            ));
        }
        if let Some((free, total)) = self.disk {
            parts.push(format!(
                "{} free of {}",
                text::bytes(free),
                text::bytes(total)
            ));
        }
        parts
    }

    /// Active sort and filters, always on screen.
    fn chips(&self, room: usize) -> Line<'static> {
        let descending = (self.sort_key != SortKey::Name) != self.reversed;
        let arrow = if descending { "↓" } else { "↑" };
        let mut chips = vec![(
            format!("{} {arrow}", self.sort_key.label()),
            self.theme.accent(),
        )];
        if self.dirs_first {
            chips.push(("dirs first".into(), self.theme.accent()));
        }
        if self.min_size > 0 {
            let min = format!("min {}", text::bytes(self.min_size));
            chips.push((min, self.theme.warn()));
        }
        if !self.filter.is_empty() {
            let used: usize = chips.iter().map(|(c, _)| text::width(c) + 2).sum();
            let name = text::truncate_end(
                &text::clean(&self.filter),
                room.saturating_sub(used + 5).clamp(4, 24),
            );
            chips.push((format!("/{name}"), self.theme.warn()));
        }
        let mut spans = Vec::new();
        for (chip, style) in chips {
            if !spans.is_empty() {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(chip, style.add_modifier(Modifier::BOLD)));
        }
        spans.push(Span::raw(" "));
        Line::from(spans)
    }

    // ---- list -----------------------------------------------------------

    fn list_title(&self) -> String {
        let (all, shown) = (self.entries.len(), self.filtered.len());
        let counted = if shown == all {
            text::plural(all, "item")
        } else {
            format!("{shown} of {} shown", text::plural(all, "item"))
        };
        match self.view {
            ViewKind::Explorer => format!(" {counted} "),
            ViewKind::Clean(category) => format!(" {} · {counted} ", category.label()),
            ViewKind::Largest => format!(" Largest files below here · {counted} "),
            ViewKind::Drives => " Drives ".into(),
        }
    }

    fn list_block(&self) -> Block<'static> {
        let mut block = self.block(self.list_title(), self.theme.border());
        if !self.selection.is_empty() {
            let total = Total::of(&drop_nested(&self.selection));
            let text = format!(
                " ● {} selected · {}{} ",
                self.selection.len(),
                if total.lower_bound { "at least " } else { "" },
                text::bytes(total.bytes)
            );
            block = block.title_bottom(Span::styled(text, self.theme.title()));
        }
        if !self.filtered.is_empty() {
            let position = format!(" {}/{} ", self.cursor + 1, self.filtered.len());
            block = block.title_bottom(Line::styled(position, self.theme.muted()).right_aligned());
        }
        block
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect) {
        let mut rows = area;
        if area.height >= 3 && area.width >= 4 {
            let block = self.list_block();
            rows = block.inner(area);
            f.render_widget(block, area);
        }
        self.rows_area = rows;
        let height = usize::from(rows.height);
        if height == 0 || rows.width == 0 {
            return;
        }
        if self.filtered.is_empty() {
            self.draw_empty(f, rows);
            return;
        }

        self.offset = keep_visible(self.offset, self.cursor, self.filtered.len(), height);
        let columns = Columns::for_width(usize::from(rows.width));
        let total = self.view_total();
        let now = SystemTime::now();
        for (y, &i) in self.filtered[self.offset..].iter().take(height).enumerate() {
            let row = Rect {
                y: rows.y + y as u16,
                height: 1,
                ..rows
            };
            let current = self.offset + y == self.cursor;
            let line = self.row(&self.entries[i], &columns, total, now, current);
            f.render_widget(line, row);
            if current {
                f.buffer_mut().set_style(row, self.theme.cursor());
            }
        }
        self.scrollbar(f, area, self.offset, self.filtered.len(), height);
    }

    fn row(
        &self,
        e: &Entry,
        c: &Columns,
        total: u64,
        now: SystemTime,
        current: bool,
    ) -> Line<'static> {
        let t = &self.theme;
        let name_style = if e.protected {
            t.locked()
        } else if e.size == Size::Denied {
            t.danger()
        } else if e.kind == Kind::Dir {
            t.dir()
        } else {
            Style::new()
        };
        let mut name = e.name.clone();
        if e.protected && c.name > text::width(&name) + 12 {
            name += "  protected";
        }
        let name = text::truncate_middle(&name, c.name);

        let mut spans = vec![
            Span::styled(if current { "▌" } else { " " }, t.accent()),
            Span::styled(if e.selected { "● " } else { "  " }, t.warn()),
            Span::styled(format!("{} ", glyph(e.kind)), name_style),
            Span::styled(text::pad_right(&name, c.name), name_style),
        ];
        let share = share(e.size, total);
        if c.bar > 0 {
            let filled = share.map_or(0, |s| (s / 100.0 * c.bar as f64).round() as usize);
            let filled = filled.min(c.bar);
            spans.push(Span::styled(format!(" {}", "━".repeat(filled)), t.accent()));
            spans.push(Span::styled(
                "·".repeat(c.bar - filled),
                t.muted().add_modifier(Modifier::DIM),
            ));
        }
        if c.percent {
            let share = share.map(percent).unwrap_or_default();
            let share = text::pad_left(&share, Columns::PERCENT);
            spans.push(Span::styled(share, t.muted()));
        }
        if c.modified {
            let ago = e.modified().map(|m| text::ago(m, now)).unwrap_or_default();
            let ago = text::pad_left(&ago, Columns::MODIFIED);
            spans.push(Span::styled(ago, t.muted()));
        }
        if c.size {
            let style = match e.size {
                Size::Known(n) => t.size(n),
                Size::Partial(_) => t.warn(),
                Size::Pending(_) | Size::Skipped => t.muted(),
                Size::Denied => t.danger(),
            };
            let size = text::pad_left(&text::size_cell(e.size), Columns::SIZE);
            spans.push(Span::styled(size, style));
        }
        Line::from(spans)
    }

    fn draw_empty(&self, f: &mut Frame, area: Rect) {
        let message = if !self.entries.is_empty() {
            let filter = text::clean(&self.filter);
            let what = match (self.filter.is_empty(), self.min_size) {
                (false, 0) => format!("\"{filter}\""),
                (true, n) => format!("min size {}", text::bytes(n)),
                (false, n) => format!("\"{filter}\" with min size {}", text::bytes(n)),
            };
            format!("No matches for {what}, Esc to clear")
        } else {
            match self.view {
                ViewKind::Explorer => "This folder is empty, ← to go up".into(),
                ViewKind::Clean(_) => "Nothing to clean here, Esc to go back".into(),
                ViewKind::Largest if self.is_searching() => "Searching…".into(),
                ViewKind::Largest => "No files below this folder, Esc to go back".into(),
                ViewKind::Drives => "No drives found".into(),
            }
        };
        let row = Rect {
            y: area.y + area.height / 2,
            height: 1,
            ..area
        };
        let message = text::truncate_end(&message, usize::from(area.width));
        f.render_widget(
            Line::styled(message, self.theme.muted()).alignment(Alignment::Center),
            row,
        );
    }

    /// On the right border of `area`, if not everything fits.
    fn scrollbar(&self, f: &mut Frame, area: Rect, offset: usize, len: usize, page: usize) {
        if len <= page || area.height < 5 {
            return;
        }
        let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(None)
            .thumb_symbol("┃")
            .thumb_style(self.theme.accent());
        let mut state = ScrollbarState::new(len - page + 1)
            .position(offset)
            .viewport_content_length(page);
        f.render_stateful_widget(bar, area.inner(Margin::new(0, 1)), &mut state);
    }

    // ---- details --------------------------------------------------------

    fn detail_lines(&self, width: u16) -> Vec<Line<'static>> {
        let width = usize::from(width);
        let Some(e) = self.current() else {
            return vec![Line::styled(" nothing here", self.theme.muted())];
        };
        let stat = self.scanner.stat(&e.path);
        let mut fields: Vec<(&str, String)> = vec![
            ("Path", text::show_path(&e.path)),
            ("Type", e.kind.label().into()),
            ("Size", text::size_phrase(e.size)),
        ];
        // Only Unix reports allocated blocks.
        let on_disk = match (e.kind, &e.meta) {
            _ if !cfg!(unix) => None,
            (Kind::Dir, _) => stat.map(|s| s.disk),
            (_, meta) => meta.as_ref().map(disk_size),
        };
        if let Some(bytes) = on_disk {
            fields.push(("On disk", text::bytes(bytes)));
        }
        if let Some(stat) = stat {
            fields.push(("Items", text::count(stat.items)));
        }
        if let Some(share) = share(e.size, self.view_total()) {
            fields.push(("Share", percent(share)));
        }
        if let Some(time) = e.modified() {
            let ago = text::ago(time, SystemTime::now());
            fields.push(("Modified", format!("{} ({ago})", text::timestamp(time))));
        }
        if let Some(meta) = &e.meta {
            fields.push(("Access", permissions(meta)));
        }
        if e.kind == Kind::Link
            && let Ok(target) = std::fs::read_link(&e.path)
        {
            fields.push(("Target", text::show_path(&target)));
        }
        if e.protected {
            fields.push(("Note", "protected, cannot be removed".into()));
        }

        let mut lines = Vec::new();
        for (label, value) in fields {
            let parts = text::wrap(&value, width.saturating_sub(11));
            for (i, part) in parts.into_iter().enumerate() {
                let label = if i == 0 { label } else { "" };
                lines.push(Line::from(vec![
                    Span::styled(format!(" {label:<9}"), self.theme.muted()),
                    Span::raw(part),
                ]));
            }
        }
        lines
    }

    // ---- overlays -------------------------------------------------------

    /// Dims what is on screen and opens a centred box with room for the given
    /// content. Returns the inside of the box.
    fn modal(
        &self,
        f: &mut Frame,
        area: Rect,
        width: u16,
        height: u16,
        title: &str,
        danger: bool,
    ) -> Rect {
        let screen = f.area();
        f.buffer_mut().set_style(screen, self.theme.backdrop());
        let width = width.saturating_add(2).min(area.width);
        let height = height.saturating_add(2).min(area.height);
        let area = Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 2,
            width,
            height,
        };
        let style = if danger {
            self.theme.danger()
        } else {
            self.theme.accent()
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(style)
            .title(Span::styled(
                title.to_string(),
                style.add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        // A wide character cut in half by the left edge would push the rest of
        // the line out of place.
        if area.x > 0 {
            for y in area.rows().map(|r| r.y) {
                let cell = &mut f.buffer_mut()[(area.x - 1, y)];
                if text::width(cell.symbol()) > 1 {
                    cell.set_symbol(" ");
                }
            }
        }
        f.render_widget(Clear, area);
        f.render_widget(block, area);
        inner
    }

    /// Shows `lines` from `self.scroll` on, clamping it to what makes sense.
    fn scrolled(&mut self, f: &mut Frame, area: Rect, lines: &[Line<'static>]) {
        let height = usize::from(area.height);
        self.page = height;
        self.scroll = self.scroll.min(lines.len().saturating_sub(height));
        let end = (self.scroll + height).min(lines.len());
        f.render_widget(Paragraph::new(lines[self.scroll..end].to_vec()), area);
        let outer = area.outer(Margin::new(1, 1)).intersection(f.area());
        self.scrollbar(f, outer, self.scroll, lines.len(), height);
    }

    /// The final list of everything about to be deleted. Full paths, wrapped
    /// rather than shortened: this is the last chance to notice a mistake.
    fn draw_review(&mut self, f: &mut Frame, area: Rect) {
        const SIZE: usize = 19;
        let box_width = area.width.saturating_sub(4).clamp(1, 110);
        let width = usize::from(box_width);
        let beside = width >= 56;
        let path_width = width.saturating_sub(if beside { SIZE + 4 } else { 4 });

        let mut lines = Vec::new();
        // For every line, the number of the item it belongs to.
        let mut owner = Vec::new();
        for (n, item) in self.pending_delete.iter().enumerate() {
            let size = text::size_phrase(item.size);
            let style = match item.size {
                Size::Known(bytes) => self.theme.size(bytes),
                _ => self.theme.warn(),
            };
            let parts = text::wrap(&text::show_path(&item.path), path_width);
            for (i, part) in parts.into_iter().enumerate() {
                let mark = if i == 0 { glyph(item.kind) } else { " " };
                let mut spans = vec![
                    Span::raw(format!(" {mark} ")),
                    Span::raw(text::pad_right(&part, path_width)),
                ];
                if beside && i == 0 {
                    spans.push(Span::styled(text::pad_left(&size, SIZE), style));
                }
                lines.push(Line::from(spans));
            }
            if !beside {
                lines.push(Line::styled(format!("   {size}"), style));
            }
            if item.contents_only {
                let note = "contents only — the folder itself is kept";
                let note = text::truncate_end(note, width.saturating_sub(3));
                lines.push(Line::styled(format!("   {note}"), self.theme.warn()));
            }
            owner.resize(lines.len(), n + 1);
        }

        let height = u16::try_from(lines.len() + 3).unwrap_or(u16::MAX);
        let inner = self.modal(f, area, box_width, height, " Delete permanently? ", true);
        let extra = inner.height.saturating_sub(1).min(3);
        let [list, bottom] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(extra)]).areas(inner);
        self.scrolled(f, list, &lines);
        // Too small to read anything means it has not been reviewed.
        self.review_seen = list.height > 0 && list.width >= 16 && extra >= 2;

        let end = (self.scroll + usize::from(list.height)).min(lines.len());
        let range = match (owner.get(self.scroll), owner.get(end.saturating_sub(1))) {
            (Some(a), Some(b)) => format!("{a}–{b} of {}", self.pending_delete.len()),
            _ => String::new(),
        };
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let mut summary = vec![
            Line::from(vec![
                Span::styled(format!(" {range}"), self.theme.muted()),
                Span::styled(
                    format!("  ·  total {}", total_phrase(&self.pending_delete)),
                    bold,
                ),
            ]),
            Line::from(vec![
                Span::styled(" y", self.theme.danger()),
                Span::raw(" delete for good   "),
                Span::styled("n", self.theme.title()),
                Span::raw(" cancel"),
            ]),
        ];
        if extra >= 3 {
            summary.insert(0, Line::raw(""));
        }
        f.render_widget(Paragraph::new(summary), bottom);
    }

    fn draw_quit(&self, f: &mut Frame, area: Rect) {
        let why = if self.deletion.is_some() {
            " A deletion is running and would stop halfway.".to_string()
        } else {
            let n = text::plural(self.selection.len(), "item");
            format!(" {n} selected. Quitting deletes nothing.")
        };
        let lines = vec![
            Line::raw(why),
            Line::raw(""),
            Line::from(vec![
                Span::styled(" y", self.theme.title()),
                Span::raw(" quit   "),
                Span::styled("n", self.theme.title()),
                Span::raw(" stay"),
            ]),
        ];
        let inner = self.modal(f, area, 50, 3, " Quit? ", false);
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_clean_menu(&self, f: &mut Frame, area: Rect) {
        let title = " Clean caches and temp files ";
        let rows = CacheCategory::ALL.len() as u16;
        let inner = self.modal(f, area, 62, rows, title, false);
        for (row, (i, category)) in inner.rows().zip(CacheCategory::ALL.iter().enumerate()) {
            let current = i == self.menu_cursor;
            f.render_widget(
                Line::from(vec![
                    Span::styled(if current { "▌" } else { " " }, self.theme.accent()),
                    Span::raw(format!(" {}  {:<15}", i + 1, category.label())),
                    Span::styled(category.hint(), self.theme.muted()),
                ]),
                row,
            );
            if current {
                f.buffer_mut().set_style(row, self.theme.cursor());
            }
        }
    }

    fn draw_selection(&mut self, f: &mut Frame, area: Rect) {
        let width = area.width.saturating_sub(4).clamp(1, 110);
        let len = self.selection.len();
        let title = format!(
            " Selection · {} · {} ",
            text::plural(len, "item"),
            total_phrase(&drop_nested(&self.selection))
        );
        let height = u16::try_from(len).unwrap_or(u16::MAX);
        let inner = self.modal(f, area, width, height, &title, false);
        self.page = usize::from(inner.height);
        self.scroll = keep_visible(self.scroll, self.selection_cursor, len, self.page);

        let size_width = if inner.width >= 40 { 12 } else { 0 };
        let path_width = usize::from(inner.width).saturating_sub(size_width + 4);
        let visible = self.selection.iter().enumerate().skip(self.scroll);
        for (row, (i, item)) in inner.rows().zip(visible) {
            let current = i == self.selection_cursor;
            let path = text::truncate_middle(&text::show_path(&item.path), path_width);
            let mut spans = vec![
                Span::styled(if current { "▌" } else { " " }, self.theme.accent()),
                Span::raw(format!("{} ", glyph(item.kind))),
                Span::raw(text::pad_right(&path, path_width)),
            ];
            if size_width > 0 {
                let size = text::size_cell(item.size);
                spans.push(Span::raw(text::pad_left(&size, size_width)));
            }
            f.render_widget(Line::from(spans), row);
            if current {
                f.buffer_mut().set_style(row, self.theme.cursor());
            }
        }
        let outer = inner.outer(Margin::new(1, 1)).intersection(f.area());
        self.scrollbar(f, outer, self.scroll, len, self.page);
    }

    fn draw_failures(&mut self, f: &mut Frame, area: Rect) {
        let box_width = area.width.saturating_sub(4).clamp(1, 110);
        let width = usize::from(box_width).saturating_sub(3);
        let mut lines = Vec::new();
        for failure in &self.failures {
            for part in text::wrap(&text::show_path(&failure.path), width) {
                lines.push(Line::raw(format!(" {part}")));
            }
            for part in text::wrap(&text::clean(&failure.reason), width) {
                lines.push(Line::styled(format!("   {part}"), self.theme.danger()));
            }
        }
        let title = format!(" {} not deleted ", self.failures.len());
        let height = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        let inner = self.modal(f, area, box_width, height, &title, true);
        self.scrolled(f, inner, &lines);
    }

    fn draw_help(&mut self, f: &mut Frame, area: Rect) {
        const COLUMN: usize = 54;
        // Every line of a group, padded so that two columns line up.
        let group = |(title, keys): &(&'static str, Hints)| -> Vec<Vec<Span<'static>>> {
            let title = text::pad_right(&format!(" {title}"), COLUMN);
            let mut lines = vec![vec![Span::styled(title, self.theme.title())]];
            for (key, what) in *keys {
                let key = format!("   {}", text::pad_right(key, 17));
                let what = text::pad_right(what, COLUMN - 20);
                lines.push(vec![Span::styled(key, self.theme.dir()), Span::raw(what)]);
            }
            lines.push(vec![Span::raw(" ".repeat(COLUMN))]);
            lines
        };
        let two_columns = usize::from(area.width) >= 2 * COLUMN + 2;
        let split = if two_columns { 2 } else { HELP.len() };
        let mut left: Vec<_> = HELP[..split].iter().flat_map(group).collect();
        let mut right: Vec<_> = HELP[split..].iter().flat_map(group).collect();
        left.pop();
        right.pop();
        while left.len() < right.len() {
            left.push(vec![Span::raw(" ".repeat(COLUMN))]);
        }
        right.resize(left.len(), Vec::new());
        let lines: Vec<Line> = left
            .into_iter()
            .zip(right)
            .map(|(l, r)| Line::from([l, r].concat()))
            .collect();

        let width = if two_columns { 2 * COLUMN } else { COLUMN } as u16;
        let title = " Keyboard shortcuts ";
        let inner = self.modal(f, area, width, lines.len() as u16, title, false);
        self.scrolled(f, inner, &lines);
    }

    fn draw_goto(&self, f: &mut Frame, area: Rect) {
        let width = area.width.saturating_sub(4).clamp(1, 80);
        let choices = self.completions.len().min(8);
        let more = self.completions.len() - choices;
        let mut lines: Vec<Line> = self.completions[..choices]
            .iter()
            .map(|name| Line::styled(format!("   {}", text::clean(name)), self.theme.dir()))
            .collect();
        if more > 0 {
            let more = format!("   … {more} more");
            lines.push(Line::styled(more, self.theme.muted()));
        }
        let height = 1 + lines.len() as u16;
        let inner = self.modal(f, area, width, height, " Go to path ", false);
        self.draw_input(f, inner, " ");
        let below = Rect {
            y: inner.y + inner.height.min(1),
            height: inner.height.saturating_sub(1),
            ..inner
        };
        f.render_widget(Paragraph::new(lines), below);
    }

    // ---- footer ---------------------------------------------------------

    /// One-line text field, scrolled so that the cursor is always visible.
    fn draw_input(&self, f: &mut Frame, area: Rect, label: &str) {
        let area = Rect {
            height: area.height.min(1),
            ..area
        };
        let room = usize::from(area.width).saturating_sub(text::width(label) + 1);
        if area.height == 0 || room == 0 {
            return;
        }
        let (before, after) = self.input.split();
        let (before, after) = (text::clean(before), text::clean(after));
        let before = text::tail(&before, room);
        let after = text::head(&after, room.saturating_sub(text::width(before)));
        let x = text::width(label) + text::width(before);
        f.render_widget(
            Line::from(vec![
                Span::styled(label.to_string(), self.theme.title()),
                Span::raw(before.to_string()),
                Span::raw(after.to_string()),
            ]),
            area,
        );
        f.set_cursor_position(Position::new(area.x + x as u16, area.y));
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        if area.height == 0 {
            return;
        }
        let width = usize::from(area.width);
        if let Some(status) = &self.status {
            let style = if status.error {
                self.theme.danger()
            } else {
                self.theme.ok()
            };
            let message = text::truncate_middle(&text::clean(&status.text), width.max(1) - 1);
            f.render_widget(Line::styled(format!(" {message}"), style), area);
            return;
        }
        match self.mode {
            Mode::Filter => return self.draw_input(f, area, " filter › "),
            Mode::MinSize => return self.draw_input(f, area, " min size (10M, 1G) › "),
            _ => {}
        }
        if let Some(deletion) = &self.deletion {
            let lead = format!(
                " {} deleting {}/{}  ",
                self.spinner(),
                deletion.done + 1,
                deletion.paths.len()
            );
            let room = width.saturating_sub(text::width(&lead));
            let path = text::truncate_middle(&text::show_path(&deletion.current), room);
            let line = Line::styled(format!("{lead}{path}"), self.theme.danger());
            f.render_widget(line, area);
            return;
        }

        let mut spans = Vec::new();
        let mut used = 0;
        for (key, what) in self.hints() {
            let needed = text::width(key) + text::width(what) + 2;
            if used + needed > width {
                break;
            }
            used += needed + 2;
            spans.push(Span::styled(format!(" {key}"), self.theme.title()));
            spans.push(Span::styled(format!(" {what}  "), self.theme.muted()));
        }
        f.render_widget(Line::from(spans), area);
    }

    fn hints(&self) -> Hints {
        match self.mode {
            Mode::ConfirmDelete => &[("y", "delete"), ("n", "cancel"), ("↑↓", "scroll")],
            Mode::ConfirmQuit => &[("y", "quit"), ("n", "stay")],
            Mode::CleanMenu => &[("enter", "open"), ("↑↓", "move"), ("esc", "cancel")],
            Mode::Selection => &[
                ("space", "remove from selection"),
                ("d", "review and delete"),
                ("u", "clear"),
                ("esc", "close"),
            ],
            Mode::Failures | Mode::Help => &[("esc", "close"), ("↑↓", "scroll")],
            Mode::GotoPath => &[("enter", "go"), ("tab", "complete"), ("esc", "cancel")],
            Mode::Filter | Mode::MinSize => &[],
            Mode::Normal if !self.selection.is_empty() => &[
                ("d", "delete selected"),
                ("v", "view selection"),
                ("space", "select"),
                ("u", "clear"),
                ("a", "all"),
                ("?", "help"),
            ],
            Mode::Normal if !self.filter.is_empty() => &[
                ("esc", "clear filter"),
                ("/", "edit filter"),
                ("space", "select"),
                ("d", "delete"),
                ("?", "help"),
            ],
            Mode::Normal => match self.view {
                ViewKind::Explorer => &[
                    ("enter", "open"),
                    ("space", "select"),
                    ("d", "delete"),
                    ("?", "help"),
                    ("f", "largest files"),
                    ("/", "filter"),
                    ("s", "sort"),
                    ("i", "details"),
                    ("c", "clean caches"),
                    ("q", "quit"),
                ],
                ViewKind::Largest | ViewKind::Clean(_) => &[
                    ("space", "select"),
                    ("d", "delete"),
                    ("o", "open folder"),
                    ("esc", "back"),
                    ("?", "help"),
                    ("i", "details"),
                    ("/", "filter"),
                    ("r", "rescan"),
                ],
                ViewKind::Drives => &[("enter", "open"), ("esc", "back"), ("?", "help")],
            },
        }
    }
}

/// Smallest change to `offset` that puts row `cursor` on a page of `height`.
fn keep_visible(offset: usize, cursor: usize, len: usize, height: usize) -> usize {
    offset
        .min(cursor)
        .max((cursor + 1).saturating_sub(height))
        .min(len.saturating_sub(height))
}

pub(super) fn total_phrase(items: &[SelectedItem]) -> String {
    let total = Total::of(items);
    let bytes = text::bytes(total.bytes);
    match (total.pending, total.lower_bound) {
        (true, _) if total.bytes == 0 => "calculating…".into(),
        (true, _) => format!("at least {bytes}, calculating…"),
        (false, true) => format!("at least {bytes}"),
        (false, false) => bytes,
    }
}

fn permissions(meta: &std::fs::Metadata) -> String {
    #[cfg(unix)]
    {
        let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o7777;
        let mut out = String::new();
        for shift in [6, 3, 0] {
            for (bit, c) in [(4, 'r'), (2, 'w'), (1, 'x')] {
                out.push(if (mode >> shift) & bit != 0 { c } else { '-' });
            }
        }
        format!("{out} ({mode:04o})")
    }
    #[cfg(not(unix))]
    {
        let writable = !meta.permissions().readonly();
        if writable {
            "read and write"
        } else {
            "read-only"
        }
        .into()
    }
}
