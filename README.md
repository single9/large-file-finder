# large-file-finder (`lff`)

A fast, cross-platform disk usage tool with an interactive terminal UI. Browse your
filesystem like a file explorer, sorted by size, and clean up large files, folders,
and AI/system caches — with a review-and-confirm step before anything is deleted.

## Install

Requires the Rust toolchain (`cargo`).

```sh
cargo install --path .
```

This installs the `lff` binary to `~/.cargo/bin`.

## Usage

```sh
lff [PATH]              # launch the interactive explorer (default)
lff --list [PATH]       # print the largest files instead
```

`PATH` defaults to the current directory. Flags marked "report" print to stdout and imply `--list`;
the others also apply to the interactive explorer, except `--limit`, which has no effect there.

**Report**

| Flag | Report | Description |
| --- | --- | --- |
| `--list` | yes | Print the largest files |
| `--dirs` | yes | Rank directories by their recursive total (the root itself is left out) |
| `--all` | yes | Rank files and directories together |
| `--types` | yes | Break the total down by file extension (case-insensitive) |
| `--summary` | yes | Print only the totals, the largest file and the elapsed time |

`--dirs`, `--all`, `--types` and `--summary` cannot be combined.

**Filters**

| Flag | Report | Description |
| --- | --- | --- |
| `-s, --min-size <SIZE>` | | Only show entries at least this big; with `--types` and `--summary`, only count such files |
| `-e, --ext <EXT,...>` | yes | Only count files with these extensions (leading dot optional) |
| `--exclude <GLOB>` | yes | Ignore entries whose name matches, including everything below them (repeatable) |
| `--older-than <DUR>` | yes | Only count files last modified longer ago than this |
| `--newer-than <DUR>` | yes | Only count files modified more recently than this |
| `-d, --max-depth <N>` | yes | Only show entries at most `N` levels down; totals still include everything below |

Sizes accept `k`, `m`, `g`, `t` or `kB`, `MB`, ... (decimal) and `KiB`, `MiB`, `GiB`, `TiB` (binary), in
any case. Durations are a whole number and `h`, `d`, `w`, `m` (months of 30 days) or `y` (365 days).

**Output**

| Flag | Report | Description |
| --- | --- | --- |
| `-n, --limit <N>` | | Number of results to show (default 20) |
| `--sort <KEY>` | yes | `size` (default), `disk`, `name` or `modified` (newest first) |
| `--reverse` | yes | Reverse the order before applying `--limit`, e.g. to get the smallest or oldest entries |
| `-l, --long` | yes | Also show on-disk size, modification time (local) and type |
| `--bytes` | yes | Print sizes as plain byte counts |
| `--json` | yes | Print one JSON document |
| `--color <WHEN>` | yes | `auto` (default), `always` or `never`; `auto` respects `NO_COLOR` |

**Scanning**

| Flag | Report | Description |
| --- | --- | --- |
| `--follow-links` | | Follow symlinks |
| `-x, --one-file-system` | yes | Do not cross into other file systems |

### Examples

```sh
lff --list -n 50 -s 100M ~             # the 50 largest files of at least 100 MB
lff --dirs -d 2 /var                   # largest directories, at most two levels down
lff --types ~/Pictures                 # which file types use the space
lff -l -e mp4,mkv --older-than 1y ~    # videos not modified for a year, with details
lff --all --exclude node_modules .     # files and directories, ignoring node_modules
lff --sort modified --reverse -n 10 .  # the ten oldest files
lff --summary -x /                     # totals for the root file system
lff --dirs --json . | jq -r '.entries[] | select(.size > 1e9) | .path'
```

### Report details

- Warnings and progress go to stderr. If stdout is not a terminal, the footer with the totals does too, and
  colors and bars are left out, so stdout holds only the table.
- JSON sizes are bytes and times are RFC 3339 in UTC. `entries` (or `types` with `--types`) holds the
  results and `summary` the totals, including the number of `errors`.
- On Unix, a file with several hard links counts once towards totals, in the directory where it is found
  first. On-disk size is the allocated space on Unix and equals the apparent size elsewhere.
- On Linux, `/proc`, `/sys`, `/dev` and `/run` are skipped unless they are given as `PATH`. This includes
  removable media mounted below `/run/media`.
- Entries that cannot be read are reported as warnings and skipped. The exit code is 0 on success, 1 if
  `PATH` itself cannot be read, and 2 for invalid usage or if the explorer is started without a terminal.

## Interactive explorer

Directory sizes are computed on background threads so the UI never blocks, even on
huge directory trees — a spinner in the header shows when scanning is still in
progress. Entries you can't read (permission denied) are shown, not hidden, marked
"no access"; directories with some unreadable descendants show a lower-bound size
with a `+` suffix.

### Keyboard shortcuts

| Keys | Action |
| --- | --- |
| `↑/↓`, `j/k` | Move |
| `→`, `enter`, `l` | Open directory |
| `←`, `backspace`, `h` | Go up / back |
| `g` | Go to path |
| `/` | Filter by name |
| `m` | Filter by minimum size |
| `space` | Select — persists as you navigate, so you can pick items across multiple folders |
| `d`, `delete` | Review everything selected (across all folders) in one screen, then delete on confirmation |
| `s` | Cycle sort (size ↓, size ↑, name) |
| `r` | Refresh |
| `c` | Clean caches & temp files |
| `?` | Toggle the full shortcut help |
| `q`, `esc` | Quit / back |

### Cleaning caches and temp files

Press `c` to open the cache cleaner, then pick a category:

- **AI Caches** — model/tool caches such as Hugging Face hub, PyTorch hub, Ollama,
  Whisper, LM Studio, and known AI-assisted editor/desktop app caches.
- **System Caches** — OS-level caches and temp directories (e.g. `~/Library/Caches`
  and `~/Library/Logs` on macOS, `~/.cache` and `/var/tmp` on Linux, `%TEMP%` and
  the Windows internet cache on Windows).

Only locations that actually exist on disk are listed. Selection, review, and
delete-with-confirmation work exactly like browsing normal files — nothing is
removed without an explicit `y` confirmation. Deletion runs in the background with
a live progress indicator, so removing a large folder doesn't freeze the UI.

## Platform support

Tested on macOS; the cache catalog and path handling also cover Linux and Windows
conventions. Unsupported or missing paths are simply skipped rather than causing
errors.

## Development

```sh
cargo build   # build
cargo run     # run the TUI
cargo test    # run tests
cargo clippy  # lint
cargo fmt     # format
```

See `CLAUDE.md` for architecture notes.
