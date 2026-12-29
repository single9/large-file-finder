//! Behaviour of the whole app, driven through key events and rendered to a
//! test backend. Real files are only ever touched below a `TempDir`.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::TuiOptions;
use super::app::{App, Mode};
use super::model::{
    CacheCategory, Entry, Kind, SelectedItem, Size, SortKey, ViewKind, drop_nested,
};
use super::testutil::{TempDir, wait_until};
use super::theme::Theme;
use super::ui::total_phrase;

fn open(tmp: &TempDir) -> App {
    let mut app = App::new(TuiOptions {
        root: tmp.path().to_path_buf(),
        min_size: 0,
        follow_links: false,
        one_file_system: false,
    });
    settle(&mut app);
    app
}

/// Waits for all background work.
fn settle(app: &mut App) {
    wait_until(|| {
        let idle = !app.is_animating();
        app.poll();
        idle && !app.is_animating()
    });
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn ctrl(app: &mut App, c: char) {
    app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

fn keys(app: &mut App, text: &str) {
    text.chars().for_each(|c| press(app, KeyCode::Char(c)));
}

fn names(app: &App) -> Vec<&str> {
    app.filtered
        .iter()
        .map(|&i| app.entries[i].name.as_str())
        .collect()
}

fn current(app: &App) -> &str {
    &app.current().unwrap().name
}

fn put_cursor_on(app: &mut App, name: &str) {
    press(app, KeyCode::Home);
    for _ in 0..app.filtered.len() {
        if current(app) == name {
            return;
        }
        press(app, KeyCode::Down);
    }
    panic!("{name} is not listed");
}

fn render(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out += buffer[(x, y)].symbol();
        }
        out.push('\n');
    }
    out
}

fn entry(name: &str, size: Size) -> Entry {
    Entry {
        name: name.into(),
        path: PathBuf::from("/nowhere").join(name),
        kind: Kind::Dir,
        size,
        meta: None,
        protected: false,
        contents_only: false,
        selected: false,
    }
}

fn item(path: &str, kind: Kind, size: Size) -> SelectedItem {
    SelectedItem {
        path: path.into(),
        kind,
        size,
        contents_only: false,
    }
}

// ---- lists --------------------------------------------------------------

#[test]
fn files_and_directories_are_ranked_together_until_asked_otherwise() {
    let tmp = TempDir::new("rank");
    fs::create_dir(tmp.path().join("empty")).unwrap();
    tmp.file("big", 5000);
    tmp.file("dir/x", 100);
    let mut app = open(&tmp);
    assert_eq!(names(&app), ["big", "dir", "empty"]);
    keys(&mut app, "t");
    assert_eq!(names(&app), ["dir", "empty", "big"]);
    keys(&mut app, "tS");
    assert_eq!(names(&app), ["empty", "dir", "big"]);
    keys(&mut app, "s");
    assert_eq!(names(&app), ["big", "dir", "empty"]);
    keys(&mut app, "s");
    assert_eq!(app.sort_key, SortKey::Modified);
}

#[test]
fn min_size_never_hides_entries_of_unknown_size() {
    let tmp = TempDir::new("minsize");
    let mut app = open(&tmp);
    app.entries = vec![
        entry("small", Size::Known(1)),
        entry("large", Size::Known(1000)),
        entry("pending", Size::Pending(1)),
        entry("denied", Size::Denied),
        entry("partial", Size::Partial(1)),
        entry("skipped", Size::Skipped),
    ];
    app.min_size = 100;
    app.apply_filter();
    assert_eq!(
        names(&app),
        ["large", "pending", "denied", "partial", "skipped"]
    );
}

#[test]
fn cursor_follows_its_entry_when_sizes_arrive() {
    let tmp = TempDir::new("cursor");
    let mut app = open(&tmp);
    let resize = |app: &mut App, name: &str, size| {
        let e = app.entries.iter_mut().find(|e| e.name == name).unwrap();
        e.size = size;
        app.rearrange();
    };
    app.entries = ["a", "b", "c"]
        .map(|n| entry(n, Size::Pending(0)))
        .into_iter()
        .collect();
    app.rearrange();
    // Untouched, the cursor stays on the top row.
    resize(&mut app, "c", Size::Known(10));
    assert_eq!((current(&app), app.cursor), ("c", 0));
    // Once moved, it sticks to the entry.
    press(&mut app, KeyCode::Down);
    assert_eq!(current(&app), "a");
    resize(&mut app, "b", Size::Known(20));
    assert_eq!((current(&app), app.cursor), ("a", 2));
}

#[test]
fn cursor_position_is_remembered_per_directory() {
    let tmp = TempDir::new("remember");
    for (n, size) in [("a", 30), ("b", 20), ("c", 10)] {
        tmp.file(&format!("{n}/one"), size);
        tmp.file(&format!("{n}/two"), size / 2);
    }
    let mut app = open(&tmp);
    put_cursor_on(&mut app, "b");
    press(&mut app, KeyCode::Enter);
    put_cursor_on(&mut app, "two");
    press(&mut app, KeyCode::Left);
    assert_eq!(current(&app), "b");
    press(&mut app, KeyCode::Enter);
    assert_eq!(current(&app), "two");
}

#[test]
fn descending_needs_no_second_scan() {
    let tmp = TempDir::new("instant");
    tmp.file("a/b/x", 42);
    let mut app = open(&tmp);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.current().unwrap().size, Size::Known(42));
    assert!(!app.is_animating());
}

#[test]
fn rescanning_with_a_filter_covers_hidden_entries_too() {
    let tmp = TempDir::new("filtered-scan");
    tmp.file("shown/x", 1);
    tmp.file("hidden/x", 2);
    let mut app = open(&tmp);
    keys(&mut app, "/show");
    press(&mut app, KeyCode::Enter);
    keys(&mut app, "r");
    settle(&mut app);
    press(&mut app, KeyCode::Esc);
    assert_eq!(names(&app), ["hidden", "shown"]);
    assert_eq!(app.view_total(), 3);
}

#[test]
fn paging_and_mouse() {
    let tmp = TempDir::new("paging");
    for i in 0..60 {
        tmp.file(&format!("d{i:02}/x"), 100 - i);
    }
    let mut app = open(&tmp);
    render(&mut app, 80, 24);
    let page = usize::from(app.rows_area.height);
    press(&mut app, KeyCode::PageDown);
    assert_eq!(app.cursor, page);
    ctrl(&mut app, 'u');
    assert_eq!(app.cursor, page - page / 2);
    ctrl(&mut app, 'd');
    assert_eq!(app.cursor, page);
    assert_eq!(app.mode, Mode::Normal, "^D must not start a delete");
    keys(&mut app, "G");
    assert_eq!(app.cursor, 59);
    press(&mut app, KeyCode::Home);
    assert_eq!(app.cursor, 0);

    render(&mut app, 80, 24);
    let mut mouse = |kind, row| {
        app.handle_mouse(MouseEvent {
            kind,
            column: 10,
            row,
            modifiers: KeyModifiers::NONE,
        });
        app.cursor
    };
    assert_eq!(mouse(MouseEventKind::ScrollDown, 5), 3);
    let click = MouseEventKind::Down(MouseButton::Left);
    assert_eq!(mouse(click, 5), 2); // two header lines and the border
    mouse(click, 5);
    assert_eq!(app.current_dir, tmp.path().join("d02"));
}

#[cfg(unix)]
#[test]
fn the_total_agrees_with_the_reports() {
    use crate::scan::{ReportKind, ScanOptions, SortKey, scan};
    let tmp = TempDir::new("agree");
    let file = tmp.file("a/file", 1000);
    tmp.file("b/own", 10);
    tmp.file("loose", 1);
    fs::hard_link(&file, tmp.path().join("b/link")).unwrap();
    std::os::unix::fs::symlink(&file, tmp.path().join("symlink")).unwrap();
    for follow_links in [false, true] {
        let report = scan(&ScanOptions {
            root: tmp.path().to_path_buf(),
            kind: ReportKind::Summary,
            min_size: 0,
            limit: 1,
            follow_links,
            one_file_system: false,
            extensions: Vec::new(),
            exclude: Default::default(),
            modified_before: None,
            modified_after: None,
            max_depth: None,
            sort: SortKey::Size,
            reverse: false,
        })
        .unwrap();
        let mut app = App::new(TuiOptions {
            root: tmp.path().to_path_buf(),
            min_size: 0,
            follow_links,
            one_file_system: false,
        });
        settle(&mut app);
        assert_eq!(app.view_total(), 1011);
        assert_eq!(app.view_total(), report.totals.size);
        keys(&mut app, "f");
        settle(&mut app);
        assert_eq!(app.view_total(), 1011);
    }
}

// ---- keys and modes -----------------------------------------------------

#[test]
fn ctrl_c_quits_in_every_mode_without_confirming_anything() {
    let tmp = TempDir::new("quit-modes");
    let file = tmp.file("x", 1);
    for open_mode in ["", "/", "m", "g", "c", "?", "d", " v", " q"] {
        let mut app = open(&tmp);
        keys(&mut app, open_mode);
        render(&mut app, 80, 24);
        let typed = app.input.text().to_string();
        ctrl(&mut app, 'c');
        assert!(app.quit, "after {open_mode:?}");
        assert!(app.deletion.is_none());
        assert_eq!(app.input.text(), typed);
    }
    assert!(file.exists());
}

#[test]
fn escape_backs_out_one_step_and_never_quits() {
    let tmp = TempDir::new("escape");
    tmp.file("x", 1);
    let mut app = open(&tmp);
    keys(&mut app, "f/x");
    press(&mut app, KeyCode::Enter);
    app.min_size = 1;
    keys(&mut app, "i");
    press(&mut app, KeyCode::Esc);
    assert!(!app.details);
    press(&mut app, KeyCode::Esc);
    assert_eq!((app.filter.as_str(), app.min_size), ("", 1));
    press(&mut app, KeyCode::Esc);
    assert_eq!((app.min_size, app.view), (0, ViewKind::Largest));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.view, ViewKind::Explorer);
    press(&mut app, KeyCode::Esc);
    assert!(!app.quit);
    keys(&mut app, "q");
    assert!(app.quit);
}

#[test]
fn quitting_with_a_selection_asks_once() {
    let tmp = TempDir::new("quit");
    tmp.file("x", 1);
    let mut app = open(&tmp);
    keys(&mut app, " q");
    assert!(!app.quit);
    keys(&mut app, "n");
    assert_eq!(app.mode, Mode::Normal);
    keys(&mut app, "qy");
    assert!(app.quit);
}

#[test]
fn empty_min_size_clears_it_and_bad_input_can_be_corrected() {
    let tmp = TempDir::new("min-input");
    let mut app = open(&tmp);
    keys(&mut app, "m10q");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.mode, Mode::MinSize);
    assert!(app.status.as_ref().unwrap().error);
    press(&mut app, KeyCode::Backspace);
    keys(&mut app, "k");
    press(&mut app, KeyCode::Enter);
    assert_eq!((app.min_size, app.mode), (10_000, Mode::Normal));
    keys(&mut app, "m");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.min_size, 0);
}

#[test]
fn go_to_path_leaves_other_views() {
    let tmp = TempDir::new("goto");
    tmp.file("sub/x", 1);
    let mut app = open(&tmp);
    keys(&mut app, "f");
    settle(&mut app);
    keys(&mut app, "g");
    app.input.set("su");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.view, ViewKind::Explorer);
    assert_eq!(app.current_dir, tmp.path().join("sub"));
    keys(&mut app, "r");
    settle(&mut app);
    assert_eq!(names(&app), ["x"]);
}

#[test]
fn messages_expire_but_errors_wait_for_a_key() {
    let tmp = TempDir::new("status");
    let mut app = open(&tmp);
    app.info("done");
    app.age_status(Duration::from_secs(6));
    app.poll();
    assert!(app.status.is_none());
    app.open_dir(tmp.path().join("missing"), None);
    app.age_status(Duration::from_secs(60));
    app.poll();
    assert!(app.status.is_some());
    press(&mut app, KeyCode::Down);
    assert!(app.status.is_none());
}

#[test]
fn largest_files_view_lists_and_locates_files() {
    let tmp = TempDir::new("largest");
    tmp.file("a/b/huge", 900);
    tmp.file("c/mid", 90);
    tmp.file("tiny", 9);
    let mut app = open(&tmp);
    keys(&mut app, "f");
    settle(&mut app);
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(
        names(&app),
        [
            format!("a{sep}b{sep}huge"),
            format!("c{sep}mid"),
            "tiny".into()
        ]
    );
    keys(&mut app, "o");
    assert_eq!(app.current_dir, tmp.path().join("a").join("b"));
    assert_eq!((app.view, current(&app)), (ViewKind::Explorer, "huge"));
}

#[test]
fn deleting_from_the_largest_files_view_removes_the_row() {
    let tmp = TempDir::new("largest-del");
    let huge = tmp.file("a/huge", 900);
    tmp.file("mid", 90);
    let mut app = open(&tmp);
    keys(&mut app, "f");
    settle(&mut app);
    keys(&mut app, "d");
    render(&mut app, 80, 24);
    keys(&mut app, "y");
    settle(&mut app);
    assert!(!huge.exists());
    assert_eq!(names(&app), ["mid"]);
}

// ---- selection and deletion ---------------------------------------------

#[test]
fn space_selects_and_moves_on_and_a_toggles_what_is_shown() {
    let tmp = TempDir::new("select");
    for (n, size) in [("one", 3), ("two", 2), ("three", 1)] {
        tmp.file(n, size);
    }
    let mut app = open(&tmp);
    keys(&mut app, " ");
    assert_eq!((app.selection.len(), app.cursor), (1, 1));
    keys(&mut app, "/t");
    press(&mut app, KeyCode::Enter);
    keys(&mut app, "a");
    assert_eq!(app.selection.len(), 3);
    keys(&mut app, "a");
    assert_eq!(app.selection.len(), 1);
    keys(&mut app, "av");
    assert_eq!(app.mode, Mode::Selection);
    keys(&mut app, "x");
    assert_eq!(app.selection.len(), 2);
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "u");
    assert!(app.selection.is_empty() && app.entries.iter().all(|e| !e.selected));
}

#[test]
fn items_inside_a_selected_directory_are_dropped() {
    let kept = drop_nested(&[
        item("/a/b/c", Kind::File, Size::Known(1)),
        item("/a/b", Kind::Dir, Size::Known(10)),
        item("/a/bc", Kind::File, Size::Known(5)),
        item("/link", Kind::Link, Size::Known(0)),
        item("/a/b/d/e", Kind::Dir, Size::Known(2)),
    ]);
    let paths: Vec<_> = kept.iter().map(|i| i.path.to_str().unwrap()).collect();
    assert_eq!(paths, ["/a/b", "/a/bc", "/link"]);
}

#[test]
fn totals_say_how_much_is_known() {
    let known = item("/a", Kind::Dir, Size::Known(2000));
    let with = |size| total_phrase(&[known.clone(), item("/b", Kind::Dir, size)]);
    assert_eq!(with(Size::Known(1000)), "3 kB");
    assert_eq!(with(Size::Partial(1000)), "at least 3 kB");
    assert_eq!(with(Size::Denied), "at least 2 kB");
    assert_eq!(with(Size::Pending(0)), "at least 2 kB, calculating…");
    let unknown = item("/b", Kind::Dir, Size::Pending(0));
    assert_eq!(total_phrase(&[unknown]), "calculating…");
}

#[test]
fn sizes_arriving_during_the_review_are_picked_up() {
    let tmp = TempDir::new("late");
    tmp.file("dir/x", 1234);
    let mut app = open(&tmp);
    keys(&mut app, " d");
    app.pending_delete[0].size = Size::Pending(0);
    app.selection[0].size = Size::Pending(0);
    app.scanner.invalidate(&[]); // anything that bumps the version
    app.poll();
    assert_eq!(app.pending_delete[0].size, Size::Known(1234));
    assert_eq!(app.selection[0].size, Size::Known(1234));
}

#[test]
fn deletes_exactly_what_was_reviewed_and_updates_all_sizes() {
    let tmp = TempDir::new("delete");
    tmp.file("top/keep", 100);
    tmp.file("top/gone/deep/x", 50);
    tmp.file("top/file", 7);
    let mut app = open(&tmp);
    assert_eq!(app.current().unwrap().size, Size::Known(157));
    press(&mut app, KeyCode::Enter);
    put_cursor_on(&mut app, "gone");
    keys(&mut app, " ");
    put_cursor_on(&mut app, "file");
    keys(&mut app, " d");
    let screen = render(&mut app, 200, 30);
    let top = tmp.path().join("top");
    assert!(
        screen.contains("1–2 of 2") && screen.contains("57 B"),
        "{screen}"
    );
    #[cfg(unix)]
    {
        // Long paths wrap (macOS has a long temp directory), so join them again.
        let review: String = screen
            .lines()
            .filter_map(|line| line.split('│').nth(2))
            .filter_map(|line| line.trim_start_matches([' ', '▸']).split("  ").next())
            .collect();
        for name in ["gone", "file"] {
            let path = top.join(name);
            assert!(review.contains(path.to_str().unwrap()), "{screen}");
        }
    }
    keys(&mut app, "y");
    settle(&mut app);

    assert_eq!(names(&app), ["keep"]);
    assert!(top.join("keep").exists() && !top.join("gone").exists());
    assert!(app.selection.is_empty() && app.failures.is_empty());
    assert!(app.scanner.stat(&top.join("gone").join("deep")).is_none());
    press(&mut app, KeyCode::Left);
    settle(&mut app);
    assert_eq!(app.current().unwrap().size, Size::Known(100));
}

#[test]
fn a_queued_y_cannot_confirm_an_unseen_review() {
    let tmp = TempDir::new("unseen");
    let file = tmp.file("x", 1);
    let mut app = open(&tmp);
    keys(&mut app, "dy");
    assert!(app.deletion.is_none() && app.mode == Mode::ConfirmDelete);
    // Nor one that is too small to read.
    render(&mut app, 10, 3);
    keys(&mut app, "y");
    assert!(app.deletion.is_none());
    render(&mut app, 80, 24);
    keys(&mut app, "x");
    assert_eq!(app.mode, Mode::ConfirmDelete);
    keys(&mut app, "n");
    assert!(app.pending_delete.is_empty() && file.exists());
}

#[test]
fn long_reviews_scroll_to_the_last_item() {
    let tmp = TempDir::new("scroll");
    for i in 0..50 {
        tmp.file(&format!("item-{i:02}"), 100 - i);
    }
    let mut app = open(&tmp);
    keys(&mut app, "ad");
    let screen = render(&mut app, 120, 20);
    assert!(screen.contains("item-00") && !screen.contains("item-49"));
    assert!(screen.contains("of 50"));
    press(&mut app, KeyCode::End);
    let screen = render(&mut app, 120, 20);
    assert!(screen.contains("item-49") && screen.contains("–50 of 50"));
}

#[test]
fn failures_keep_path_and_reason() {
    let tmp = TempDir::new("failures");
    let file = tmp.file("vanishes", 1);
    let mut app = open(&tmp);
    keys(&mut app, "d");
    render(&mut app, 80, 24);
    fs::remove_file(&file).unwrap();
    keys(&mut app, "y");
    settle(&mut app);
    assert_eq!(app.failures.len(), 1);
    assert!(app.status.as_ref().unwrap().error);
    keys(&mut app, "e");
    let screen = render(&mut app, 120, 30);
    assert!(screen.contains("vanishes") && screen.contains(&app.failures[0].reason[..10]));
}

#[cfg(unix)]
#[test]
fn protected_directories_cannot_be_selected_or_reviewed() {
    let mut app = App::new(TuiOptions {
        root: "/".into(),
        min_size: 0,
        follow_links: false,
        one_file_system: true,
    });
    put_cursor_on(&mut app, "usr");
    keys(&mut app, " ");
    assert!(app.selection.is_empty());
    keys(&mut app, "d");
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.status.as_ref().unwrap().text.contains("protected"));
}

// ---- rendering ----------------------------------------------------------

const SIZES: [(u16, u16); 4] = [(120, 30), (80, 24), (60, 15), (10, 3)];

fn sample(name: &str) -> (TempDir, App) {
    let tmp = TempDir::new(name);
    tmp.file("documents/report.pdf", 700_000);
    tmp.file(
        "專案資料夾名稱很長很長很長很長很長很長很長很長很長/x",
        200_000,
    );
    let long = "a-very-long-file-name-".repeat(5) + "end.tar.gz";
    tmp.file(&long, 100_000);
    let app = open(&tmp);
    (tmp, app)
}

#[test]
fn the_list_shows_its_columns_where_they_fit() {
    let (_tmp, mut app) = sample("render");
    keys(&mut app, "m1k");
    press(&mut app, KeyCode::Enter);
    keys(&mut app, " ");
    for (width, height) in &SIZES[..3] {
        let screen = render(&mut app, *width, *height);
        for part in [
            "documents",
            "700 kB",
            "70.0%",
            "size ↓",
            "min 1 kB",
            "● 1 selected",
        ] {
            assert!(screen.contains(part), "{part} at {width}:\n{screen}");
        }
        assert!(screen.contains(".tar.gz"), "middle truncation:\n{screen}");
        assert_eq!(screen.contains("just now"), *width >= 80);
        assert!(screen.contains('╭') && screen.contains('╯'));
        // Every row still ends with the border, so nothing is misaligned.
        let mut rows = screen.lines().skip(3).take(3);
        assert!(rows.all(|l| l.ends_with('│')), "{screen}");
    }
}

#[test]
fn no_mode_panics_at_any_size() {
    let (_tmp, mut app) = sample("sizes");
    keys(&mut app, " ");
    app.failures.push(super::delete::Failure {
        path: "/some/path".into(),
        reason: "because".into(),
    });
    let modes = [
        Mode::Normal,
        Mode::Filter,
        Mode::MinSize,
        Mode::GotoPath,
        Mode::ConfirmDelete,
        Mode::ConfirmQuit,
        Mode::CleanMenu,
        Mode::Selection,
        Mode::Failures,
        Mode::Help,
    ];
    app.pending_delete = app.selection.clone();
    app.completions = (0..20).map(|i| format!("dir-{i}")).collect();
    app.input.set("/a/路徑/with/many/parts");
    let small = (1..14).flat_map(|w| (1..9).map(move |h| (w, h)));
    for (width, height) in SIZES.into_iter().chain(small) {
        for details in [false, true] {
            for mode in modes {
                app.details = details;
                app.mode = mode;
                render(&mut app, width, height);
            }
        }
    }
}

#[test]
fn details_sit_beside_the_list_or_on_top_of_it() {
    let (_tmp, mut app) = sample("details");
    keys(&mut app, "i");
    let wide = render(&mut app, 120, 30);
    assert!(wide.contains("Details") && wide.contains("1/3"));
    let narrow = render(&mut app, 80, 24);
    for part in ["Details", "Items", "Modified", "Share", "directory"] {
        assert!(narrow.contains(part), "{part}:\n{narrow}");
    }
}

#[test]
fn empty_results_explain_themselves() {
    let (_tmp, mut app) = sample("empty");
    keys(&mut app, "/zzz");
    press(&mut app, KeyCode::Enter);
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("No matches for \"zzz\", Esc to clear"));
}

#[test]
fn emptying_a_folder_is_announced_in_the_review() {
    let (_tmp, mut app) = sample("announce");
    app.view = ViewKind::Clean(CacheCategory::System);
    app.pending_delete = vec![SelectedItem {
        contents_only: true,
        ..item("/tmp/somewhere", Kind::Dir, Size::Known(1))
    }];
    app.mode = Mode::ConfirmDelete;
    assert!(render(&mut app, 80, 24).contains("the folder itself is kept"));
}

#[test]
fn no_color_uses_no_colours() {
    let (_tmp, mut app) = sample("nocolor");
    app.theme = Theme::new(false);
    keys(&mut app, " d");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let plain = |c: ratatui::style::Color| c == ratatui::style::Color::Reset;
    let cells = &terminal.backend().buffer().content;
    assert!(cells.iter().all(|c| plain(c.fg) && plain(c.bg)));
}
