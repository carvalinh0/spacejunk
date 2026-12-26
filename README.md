<p align="center"><img src="assets/logo-wordmark.svg" alt="spacejunk" width="560"></p>

# spacejunk

Find out what is eating your disk. A Rust TUI that scans a disk and shows a tree of folders
from **heaviest to lightest**, updated **live** while the scan runs.

<p align="center"><img src="assets/demo.gif" alt="spacejunk scanning a whole Linux disk (833k files) in 0.3 s, then opening folders in the tree" width="860"></p>

## Install

**Linux and macOS**

```sh
curl -fsSL https://raw.githubusercontent.com/carvalinh0/spacejunk/main/scripts/install.sh | sh
```

**Windows**: get it from the [Microsoft Store](https://apps.microsoft.com/detail/9NLB9QFQQRW3), or from a terminal:

```powershell
winget install 9NLB9QFQQRW3 --source msstore
```

The Store version is signed by Microsoft, so Windows 11 Smart App Control lets it run, and the Store
keeps it up to date. It adds the `spacejunk` command to every terminal and a Start Menu entry.

**Windows without the Store** (PowerShell)

```powershell
irm https://raw.githubusercontent.com/carvalinh0/spacejunk/main/scripts/install.ps1 | iex
```

The binary this script installs is not signed: Windows 11 blocks it when Smart App Control is on.

The scripts use `cargo install spacejunk` when Rust is installed. Without cargo, or if the build
fails, they download the latest release binary, verify its SHA-256 and install it to
`~/.local/bin` (Linux/macOS) or `%LOCALAPPDATA%\Programs\spacejunk` (Windows, added to your PATH).
Run the same command again to update.

They also add Spacejunk to your app menu, so you can start it without typing a command: it opens
in a terminal window on the disk list.

| System | Where |
|---|---|
| Linux | application menu (`~/.local/share/applications/spacejunk.desktop`) |
| macOS | Launchpad / Spotlight (`~/Applications/spacejunk.app`) |
| Windows | Start Menu |

With Rust, you can also run `cargo install spacejunk` directly (or `cargo install --path .` from a checkout);
that installs the command only, without the app menu entry.

### Uninstall

```sh
# Linux / macOS
rm -f ~/.local/bin/spacejunk                      # or: cargo uninstall spacejunk
rm -f ~/.local/share/applications/spacejunk.desktop ~/.local/share/icons/hicolor/scalable/apps/spacejunk.svg
rm -rf ~/Applications/spacejunk.app               # macOS
```

```powershell
# Windows
Remove-Item -Recurse "$env:LOCALAPPDATA\Programs\spacejunk"   # or: cargo uninstall spacejunk
Remove-Item "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\spacejunk.lnk"
```

On Windows, also remove `%LOCALAPPDATA%\Programs\spacejunk` from your user PATH (Settings > Environment variables).

Microsoft Store version: Settings > Apps > Installed apps > spacejunk > Uninstall, or
`winget uninstall 9NLB9QFQQRW3`.

### Update notice

On startup, spacejunk asks crates.io for the latest version in the background (through `curl`,
with a 5 s timeout). If there is a newer one, the title bar shows:

```
 spacejunk  ⬆ 0.2.0 available (you have 0.1.0): rerun the installer or `cargo install spacejunk`
```

Offline or without `curl`, nothing happens. The request only carries the program name, its version
and the repository URL (in the User-Agent, as crates.io asks). The Microsoft Store version skips the
check: the Store updates it.

## Usage

```sh
spacejunk              # pick a disk (or type a path) on the start screen
spacejunk ~/projects   # scan a path directly
spacejunk --slim /     # use less memory (see below)
spacejunk --scan / 20  # no TUI: print the 20 largest entries
spacejunk --scan / 20 --json   # the same as one line of JSON, for scripts
```

### `--slim`: less memory

`spacejunk --slim [PATH]` keeps only the folders (plus the few files the junk rules ask about) and
reads the files again from the disk when they are needed. The sizes and the screens are the same,
with these differences:

- opening a folder reads it again;
- the search (`/`) runs when you press `Enter`, not on every key;
- the search and the largest files list (`f`) go through the disk again, which takes longer on slow
  disks, and while a scan is running the list is only refreshed when it ends.

What you give up for the smaller footprint (770k files: 33 MiB instead of 91 MiB while browsing):

- the saving shrinks when the disk is read again: searching and then opening the largest files list
  peaked at 84 MiB;
- the files of a folder you opened stay in memory until you rescan, even after you close it;
- what you see in an opened folder is read at that moment, so a file changed since the scan may not
  add up to the folder's total;
- in a folder whose name is not valid UTF-8, the files are not shown.

These figures were measured on Linux (WSL2); memory use on Windows and macOS was not measured.

It also works with `--scan`. Without `--slim` nothing changes.

`--json` prints sizes in bytes:

```json
{"path":"/","size":77632053248,"files":776973,"dirs":138190,"errors":32,"seconds":1.721,
 "entries":[{"name":"home","size":72958562304,"dir":true}, ...]}
```

(one line in the real output). Names that are not valid UTF-8 show `�` in place of the invalid bytes.

The tree shows up immediately and re-sorts itself as sizes grow; folders not read yet show a
spinner. You can browse and open folders while the scan runs. The largest files list (`f`) is
live too. Key hints that do not fit a narrow terminal are left out of the bottom line; the table
below has them all.

On terminals with 24-bit color (any Windows console, or `COLORTERM=truecolor`), spacejunk draws
with its own colors, whatever the terminal's scheme: light or dark, following the system setting
when it starts (Windows, macOS, GNOME; dark when unknown). Others show their own colors.

| Key | Action |
|---|---|
| `p` or `/` (disk list) | type a path to scan (`~` works) |
| `↑` `↓` / `j` `k` | move |
| `→` / `l` | open folder (or step into it) |
| `←` / `h` | close folder (or jump to the parent) |
| `Enter` / `Space` | open/close |
| `o` | show the selected folder or file in the file manager (Explorer, Finder, or the desktop's default on Linux) |
| `/` | search: files and folders whose name contains what you type (any case), largest first, updated as you type (with `--slim`, on `Enter`). `Enter` browses the results (`o`, `x`, `d`, `D` work there), `/` edits the search, `Esc` cancels |
| `f` | largest files: the 1000 biggest files of the scan in one list (`o` shows one, `f`/`Esc` back to the tree) |
| `c` | junk: caches, build folders and temporary files that programs rebuild when needed, largest first (`x`, `d`, `D` work there, `c`/`Esc` back to the tree). Junk folders are also marked in the tree |
| `e` | folders that could not be read, with the reason (`o` shows one, `e`/`Esc` back to the tree) |
| `u` | duplicates: files of 1 MiB or more with the same content, the sets that free the most space first (up to 1000 files listed). Files are compared byte by byte, after the scan has finished; `u`/`Esc` back to the tree |
| `x` | mark or unmark the line (`[x]`) and move down; also by clicking the `[ ]` |
| `X` | unmark everything |
| `d` | move the marked entries, or the selected one if none is marked, to the Recycle Bin / Trash, after you confirm with `y` |
| `D` (`Shift`+`d`) | the same, but **delete permanently**: no trash, no undo |
| `PgUp` `PgDn` `g` `G` | scroll / top / bottom |
| `r` | rescan |
| `Esc` | back to the disk list (cancels a running scan) |
| `q` | quit |

The mouse works too: the selection follows the pointer and the wheel, and a click opens the line
under the pointer (like `Enter`). In terminals that do not report pointer moves, the first click
selects and the second opens. To select text in the terminal while spacejunk runs, hold
`Shift` while dragging (`Option` in macOS Terminal and iTerm2).

spacejunk **only reads**, except when you press `d` or `D` and confirm with `y`:

- `d` moves to the Recycle Bin (Windows) or the Trash (macOS, Linux), from where you can restore.
  The space is only freed when you empty the trash.
- `D` deletes for good and frees the space at once. It does not follow links, and refuses a folder
  with another filesystem mounted inside, which the scan does not show.

Both run in the background, with a progress bar in the bottom line. Until they finish you can move
around, but not rescan, leave the tree or quit with `q`; `Ctrl-C` quits at once and leaves the
deletion half done.

Both work once the scan has finished, and refuse the scanned folder itself, your home folder and the
folders that hold it, drive roots and the system's folders (`C:\Windows`, `Program Files`, `/usr`,
`/etc`...). Marks are dropped on a rescan. The confirmation warns when it would remove every copy of
a set of duplicates.

## What counts as junk

Only folders that the program that made them rebuilds on its own, so deleting them costs a
download or a rebuild, never data:

- any folder with a `CACHEDIR.TAG` file ([Cache Directory Tagging](https://bford.info/cachedir/):
  Cargo's `target/`, Gradle's caches...);
- `__pycache__`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox`, Xcode's `DerivedData`, `.cache`;
- `node_modules` next to a `package.json` and a lockfile, and `.next`, `.nuxt`, `.parcel-cache`,
  `.turbo` next to a `package.json` (an app's own `node_modules`, like VS Code's, is not junk);
- `.gradle` inside a Gradle project (not `~/.gradle`, which holds your `gradle.properties`);
- your temporary files (`AppData\Local\Temp`), `~/Library/Caches` on macOS, and `C:\Windows.old`.

## How sizes are counted

- Size = **real space used on disk** (allocated blocks, same as `du`), not the apparent size.
  On Windows, OneDrive files that live only in the cloud count as 0.
- Hard links are counted once (on Windows this keeps `WinSxS` from being counted twice); symlinks and junctions are not followed.
- Other filesystems mounted inside the target are not crossed (scanning `/` skips `/proc`, `/mnt/c`, ...).
- Folders you cannot read are counted under `errors`; `e` lists them with the reason. Run with `sudo`
  (or as Administrator) to see everything. On macOS, some folders (Mail, Messages...) also need
  Full Disk Access for your terminal app (System Settings > Privacy & Security).

## Performance

Parallel scan (rayon, 2 threads per core) with atomic counters flushed once per directory.
A home folder (779k files, 144k folders, 76.6 GiB, ext4 on WSL2, 16 cores), warm cache, without
crossing filesystems. Each interface was opened in a 140x24 terminal and timed until the whole tree
was ready to browse; memory is the peak of the process (`VmHWM`). Median of 5 runs:

| Interface | Command | Time | Peak memory |
|---|---|---|---|
| **spacejunk** | `spacejunk <dir>` | **0.31 s** | 91 MiB |
| **spacejunk `--slim`** | `spacejunk --slim <dir>` | **0.31 s** | **33 MiB** |
| [ncdu](https://dev.yorhel.nl/ncdu) 2.9.1, 32 threads | `ncdu -t 32 -x` | 0.36 s | 55 MiB |
| [gdu](https://github.com/dundee/gdu) 6.0.0 | `gdu -x` | 0.43 s | 234 MiB |
| ncdu 2.9.1, default (1 thread) | `ncdu -x` | 2.91 s | 54 MiB |
| [dua](https://github.com/Byron/dua-cli) 3.1.1 | `dua -x i` | 3.88 s | 96 MiB |

Searching that same tree for `config`, from the last key to the results (median of 5 runs):

| Search | Looks in | Time |
|---|---|---|
| **spacejunk** `/` (updates as you type) | the whole tree, names containing the text | **63 ms** |
| spacejunk `--slim` `/` (runs on `Enter`, reads the disk) | the whole tree | about 0.3 s |
| dua `/` (runs on `Enter`, glob `*config*`) | from the open folder down | 83 ms |

With `--slim`, searching and then opening the largest files list raised the peak to 84 MiB.

gdu's `/` filtered only the open folder in our test, and we found no search in ncdu's help.

Tools without an interface do less work (they print and exit), so they are listed apart:

| Tool | Command | Time | Peak memory |
|---|---|---|---|
| [diskus](https://github.com/sharkdp/diskus) 0.9.0 | `diskus` | 0.35 s | 68 MiB |
| [dust](https://github.com/bootandy/dust) 1.2.8 | `dust -x -P` | 0.56 s | 306 MiB |
| GNU `du` 9.7 | `du -s -x` | 2.21 s | 8 MiB |

The same applies to the non-interactive modes: for a total only, `dua -x aggregate` (0.20 s) is
faster than `spacejunk --scan <dir> 0` (0.25 s; 32 MiB of memory with `--slim`, 89 MiB without). These numbers are for this machine and this folder.

About 90% of the time is spent in kernel syscalls (`statx`/`getdents`), so parallelism is what pays off.
The extra memory is the whole tree, kept for browsing. The scanner fills that tree directly
(atomic sizes propagated up to the root) and sorting only happens for the folders open on screen,
which made the live scan faster than the previous version that built the tree only at the end.

On Windows, the whole `C:\` drive (~490k files, 285 GiB) takes ~1.9 s.

> In WSL, Windows drives (`/mnt/c`) go through the 9p protocol and are much slower: use the native
> `spacejunk.exe` for them (`C:\Program Files`: 9 s through WSL, 0.05 s native).

## Compared with other tools

Features, from each project's documentation, `--help` and release files (December 2026). `—` means
they were not found there, not that the tool cannot do it. Speed is under [Performance](#performance).

| | spacejunk | [ncdu](https://dev.yorhel.nl/ncdu/man) | [gdu](https://github.com/dundee/gdu) | [dua](https://github.com/Byron/dua-cli) | [dust](https://github.com/bootandy/dust) |
|---|---|---|---|---|---|
| Interactive interface | yes | yes | yes, also in a browser | yes (`dua i`) | — (prints a tree) |
| Largest files list | yes | — | `-t N`, without the interface | — | `-F` |
| Native Windows | yes | — (links third-party builds) | yes | yes | yes |
| Delete from the interface | permanent or trash | yes | permanent or trash | permanent or trash | — |
| JSON output | yes | yes, and import | yes, and import | — | yes |
| Junk / cache finder | yes | — | in the browser interface | yes (`dua clean`) | — |

## Development

```sh
cargo test --all-targets
cargo clippy --all-targets -- -D warnings   # clippy::pedantic is enabled in Cargo.toml
cargo build --profile profiling             # release with symbols, for perf/samply

# Windows from Linux/WSL (cargo install cargo-xwin; rustup target add x86_64-pc-windows-msvc)
cargo xwin clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings
cargo xwin build --release --target x86_64-pc-windows-msvc
```

CI runs fmt, clippy, and the tests on Linux, macOS and Windows.

### Benchmarks

One Docker image compares this checkout with the latest release, ncdu, gdu, dua, dust, diskus and
du on generated files, and prints the tables:

```sh
docker build -f bench/Dockerfile -t spacejunk-bench .
docker run --rm --tmpfs /tmp:size=4g spacejunk-bench            # --files N, --runs N
```

The files are generated in memory (`tmpfs`), so the figures are for comparing versions and tools
with each other, not with the tables under [Performance](#performance).

### Releases

Automated with [release-plz](https://release-plz.dev) (`.github/workflows/release.yml`).
Use [Conventional Commits](https://www.conventionalcommits.org/):
`fix:` makes a patch, `feat:` a minor, `feat!:` a major. Every push to `main` opens/updates a release
PR with the new version and the CHANGELOG; merging it creates the tag, publishes the crate to crates.io
and attaches the Linux (x86_64/arm64/armv7, static; armv7 is for 32-bit ARM NAS such as QNAP), macOS (Intel/Apple Silicon) and Windows (x64/arm64)
binaries to the GitHub Release, each with its `.sha256`. The same run builds the Microsoft Store
bundle (`packaging/msix/`) as a workflow artifact: upload its `.msixupload` in Partner Center.

Requires the `CARGO_REGISTRY_TOKEN` secret in the repository.

## License

MIT
