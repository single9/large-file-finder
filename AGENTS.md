# AGENTS.md

`lff` finds what uses disk space. One binary, two modes: the interactive explorer (default,
`src/tui/`) and printed reports (`--list` and every flag that implies it: `src/scan.rs` walks,
`src/report.rs` prints). `README.md` documents all flags and keys; update it with any change to them.

## Before committing

CI runs these on Linux and the tests also on macOS and Windows:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

- Put platform-specific code behind `cfg`, with a fallback for the other platforms.
- Check visual TUI changes in a real terminal too, e.g. `tmux` with `send-keys` and `capture-pane`.
- Work on real files only below a `TempDir` (`src/tui/testutil.rs`, or `tempfile` in `tests/cli.rs`).
- The version in `Cargo.toml` is bumped by the Release workflow.

## Deletion safety

Deletion is permanent, so these hold for every path that leads to it:

- **What is shown is what is deleted.** `d` snapshots the items into `App.pending_delete`; the review
  screen draws that snapshot and `start_delete` consumes it. `y` only counts once the review has been
  drawn (`review_seen`).
- **Protected paths** are decided in `src/cache_paths.rs` and checked twice: when the review opens and
  again right before deleting (`SelectedItem::is_refused`).
- **Shared roots** such as `/tmp` and `~/.cache` are `contents_only`: emptied, and kept in place.
- **Symlinks** are removed as links; their targets stay untouched.
- **The cursor follows the entry, not the row.** Re-sorting goes through `rearrange`, which finds the
  same path again. The exception is `pinned`: until the user moves, the cursor stays on the top row.

## Explorer

- The UI thread never walks a tree. `scanner`, `search` and `delete` work in the background and
  `App::poll` picks up their results.
- `Scanner::request` replaces the whole queue with what is wanted now, and stops other jobs. Each walk
  caches the total of every subdirectory it finishes. After anything on disk changes, call
  `Scanner::invalidate`, which also drops the ancestors' totals.
- `App.selection` is the source of truth across folders; `Entry.selected` only mirrors it for display.
- `App.view` decides where `entries` come from. Change it with `open_view` or `open_dir`, and reload
  with `reload`, which respects the active view.
- Entries that are unreadable, incomplete or skipped stay visible and are labelled as such. A minimum
  size only hides entries known to be smaller.
- All colours come from `theme.rs`. Glyphs are single-width, because emoji misalign in many terminals.
- Keep ratatui's default features off: they pull in unused terminal backends.

## Totals

The explorer and the reports must agree on sizes, so both use the helpers in `src/scan.rs`: hard links
count once, and `/proc`, `/sys`, `/dev` and `/run` are skipped unless they are the root
(`/proc/kcore` alone claims 140 TB).

## Reports

- stdout carries only results; warnings and progress go to stderr, and so does the footer when stdout
  is not a terminal.
- `--json` field names are a public interface: add fields, keep existing ones.
- Exit codes: 0 success (also for no matches or a closed pipe), 1 root unreadable, 2 invalid usage.
