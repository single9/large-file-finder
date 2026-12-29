# large-file-finder (`lff`)

A fast, cross-platform disk usage tool with an interactive terminal UI. Browse your
filesystem like a file explorer, sorted by size, and clean up large files, folders,
and AI/system caches — with a review-and-confirm step before anything is deleted.

## Install

**Linux and macOS** (x86_64 and ARM64)

```sh
curl -fsSL https://raw.githubusercontent.com/single9/large-file-finder/main/install.sh | sh
```

This installs the latest release to `~/.local/bin`; run it again to update. Two variables change that,
for example:

```sh
curl -fsSL https://raw.githubusercontent.com/single9/large-file-finder/main/install.sh |
  LFF_INSTALL_DIR=~/bin LFF_VERSION=0.2.1 sh
```

**Windows**

Download the `.zip` from the [latest release](https://github.com/single9/large-file-finder/releases/latest)
and put `lff.exe` in a folder on your `PATH`.

**From source** (any platform, requires the Rust toolchain)

```sh
cargo install --locked --git https://github.com/single9/large-file-finder
```

This installs to `~/.cargo/bin`. In a clone of the repository, use `cargo install --locked --path .`.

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
| `-x, --one-file-system` | | Do not cross into other file systems |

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

Files and folders are listed together, largest first, each with its share of the
current folder, its age and its size. Folder sizes are computed on background threads:
the folder on screen is scanned first and shows a running total, and going into a folder
that has already been scanned is instant.

Nothing is silently left out:

- `no access`: the entry can't be read.
- `12 GB+`: parts of the folder can't be read, so the size is a lower bound.
- `12 GB…`: still being scanned.
- `skipped`: `/proc`, `/sys`, `/dev` and `/run` on Linux, which hold no real disk usage,
  and other file systems with `-x`. You can still open them.

A file with several hard links counts once towards every total, as in the reports, so a
folder can be smaller than the sum of its entries.

A minimum size only hides entries whose size is known to be smaller.

The header shows the path, the total of the current folder, free disk space (Linux and
macOS) and the active sort order and filters. Colours are turned off when `NO_COLOR` is
set.

### Keyboard shortcuts

| Keys | Action |
| --- | --- |
| `↑/↓`, `j/k` | Move |
| `PgUp/PgDn`, `Ctrl-U/Ctrl-D` | Move by a page / half a page |
| `Home`, `End` or `G` | First / last entry |
| `→`, `enter`, `l` | Open directory (on a file: show details) |
| `←`, `backspace`, `h` | Go up |
| `g` | Go to path (`Tab` completes, `~` is your home directory) |
| `f` | List the 200 largest files anywhere below the current directory |
| `o` | Open the folder containing the current entry (from `f` or the cache cleaner) |
| `/` | Filter by name |
| `m` | Filter by minimum size (empty clears it) |
| `s` / `S` | Next sort order (size, name, modified) / reverse it |
| `t` | List directories first |
| `i` | Details: full path, size on disk, item count, modified time, permissions |
| `space` | Select and move down; the selection is kept across folders |
| `a` / `u` | Select or deselect everything shown / clear the selection |
| `v` | View the selection and remove items from it |
| `d`, `delete` | Review the selection (or the current entry), then delete it with `y` |
| `e` | Show what could not be deleted, and why |
| `c` | Clean caches & temp files |
| `D` | List drives (Windows) |
| `r` | Rescan |
| `?` | Show all shortcuts |
| `esc` | Back out one step: overlay, filter, then view |
| `q`, `Ctrl-C` | Quit (`q` asks first if something is selected) |

The mouse works too: wheel to move, click to put the cursor on an entry, double click to
open it. Most terminals still let you select text while holding `Shift`.

### Deleting

Deletion is permanent; nothing goes to a trash folder. `d` opens a scrollable list with
the full path and size of every item, and only `y` deletes them. Items inside a folder
that is also selected are listed and counted once, as part of that folder. Deletion runs
in the background, and symlinks are removed without touching what they point to.

The home directory, everything above it, and system directories such as `/usr`, `/etc`,
`/Library`, `C:\Windows` or `C:\Program Files` can't be deleted.

### Cleaning caches and temp files

Press `c` to open the cache cleaner, then pick a category:

- **AI caches**: model and tool caches such as Hugging Face hub, PyTorch hub, Ollama,
  Whisper, LM Studio, and known AI-assisted editor/desktop app caches.
- **System caches**: shared cache and temp directories (`~/Library/Caches` and
  `~/Library/Logs` on macOS, `~/.cache` and `/var/tmp` on Linux, `%TEMP%` and the Windows
  internet cache on Windows). These are emptied, but the directory itself is kept. Entries
  that can't be removed are skipped and listed under `e`.

Only locations that exist on disk are listed. Selecting, reviewing and confirming work
exactly like in the explorer.

## Platform support

CI runs the tests on Linux (x86_64 and ARM64), macOS and Windows. The Linux release binaries are
static and run on any distribution. The cache catalog covers the conventions of all three systems. Unsupported or missing paths are simply skipped rather than causing
errors.

## Development

```sh
cargo build   # build
cargo run     # run the TUI
cargo test    # run tests
cargo clippy  # lint
cargo fmt     # format
```

See `AGENTS.md` for the rules and architecture notes that contributors and coding agents follow.
