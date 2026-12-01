# mdev

Rust CLI that finds everything eating a developer's disk — project build artifacts (Flutter, Android, iOS, Node, Rust, Go, Ruby/Rails, Python), stale git worktrees, temp dirs, logs, Xcode leftovers, Android AVDs and iOS simulators, package-manager caches, Docker — shows it all in one tree with sizes, and deletes what you keep selected in parallel.

## Why this?

**Corrupted build caches send you hunting across Stack Overflow** — a weird build failure and suddenly you need to remember the right incantation: `~/.gradle/caches`, `flutter clean && flutter pub cache repair`, `pod deintegrate`, `rm -rf ~/Library/Developer/Xcode/DerivedData`, `pod cache clean --all`, `rm -rf node_modules`, `cargo clean`, `go clean -modcache`, `find . -name __pycache__ -exec rm -rf {} +`… different path, different flag, same wasted afternoon. Forgotten emulators are worse: a single AVD or simulator easily holds 5–15 GB. `mdev purge` knows all of them, shows everything with sizes in one tree, and supports `--dry-run` so you can see what's about to go.

## Purge

`mdev purge [PATH...]` is the one command to keep a developer machine clean. It runs in four steps:

1. **Scan** — ten scanners run in parallel and collect candidates with their on-disk size. Project artifacts are looked for under `PATH...` (default: the current directory, recursing up to 6 levels so `~/projects/<group>/<repo>` layouts are found). Everything else is home-wide. While it runs you see what takes the time: a spinner with the directory count and current folder during project discovery, one live line per category showing the path or command it is on, then a bar while sizes are computed in parallel.
2. **Select** — a full-screen tree, Category → Group → Item, every row with its size, the header showing *selected of total*. Everything is pre-checked except the **◆ expensive-to-recreate** tier, which is listed but unchecked and not sized (shown as `?`) to keep the scan fast — except emulators, which are always sized so you can see which ones are worth deleting.
3. **Delete** — the selection is removed in parallel (a progress bar shows progress); command-backed items (`git worktree remove`, `go clean -modcache`, `xcrun simctl delete <udid>`, `docker … prune`) run one after another.
4. **Report** — per-category counts and bytes freed (docker prunes report what docker says it reclaimed), a total, and any failures. Exit code is 1 when something failed.

### Keys

| Key | Action |
|---|---|
| `↑` `↓` (`j` `k`) | move |
| `Space` | toggle the node **and everything below it** — toggle a whole category or group in one keystroke; parents show `[-]` when partially selected |
| `←` `→` (`h` `l`) | collapse / expand |
| `a` / `n` | select all / none |
| `/` | filter by name or path (`Enter` keeps the filter, `Esc` clears it) |
| `Enter` | delete the selection |
| `q` / `Esc` | abort — nothing is deleted |

### What is scanned

| Category | Items | Default |
|---|---|---|
| Projects | per detected project: Flutter `build/ .dart_tool/ ios/Pods android/build …`, Android `build/ app/build .gradle`, iOS `Pods/ build/`, Node `node_modules/ .next/ dist/ …`, Rust `target/`, Go `bin/` (only when git-ignored), Ruby `vendor/bundle .bundle` (+ Rails `tmp/cache`, `log/*.log`), Python `__pycache__ .pytest_cache .mypy_cache .ruff_cache .tox .coverage htmlcov` (+ Django `staticfiles`) | checked; `.venv/ venv/ env/` ◆ |
| Extras | per project: JVM heap dumps / crash logs, core dumps, `npm-debug.log*`, editor backups, `.DS_Store`, `Thumbs.db`, linter caches, `.nyc_output/` | checked |
| Git worktrees | linked worktrees from `git worktree list` (removed with `git worktree remove --force`) and orphaned checkouts (gitdir gone) in convention folders (`.worktree/`, `worktrees/*`, `.claude/worktrees/*`, `.agents/wt/*`); a folder holding a registered worktree is never listed | checked; locked or with uncommitted changes ◆ |
| Temp dirs | entries directly under `/tmp`, `/var/tmp`, `$TMPDIR` owned by you with nothing modified within 2 levels for `--tmp-age` days (default 3), plus zombie worktree checkouts anywhere below them (not when the repo's `/Volumes/*` disk is unmounted). Sockets, FIFOs, symlinks, `com.apple.*`, lock files and live worktrees are never listed | checked |
| Logs | each folder under `~/Library/Logs`, `~/.npm/_logs` | checked |
| Xcode (macOS) | `DerivedData/*`, `Archives/*`, `iOS/watchOS/tvOS DeviceSupport/*`, Xcode caches, `CoreSimulator/Caches` | checked; Archives, the 2 newest DeviceSupport versions and DerivedData while Xcode/xcodebuild runs ◆ |
| Android SDK | `~/.android/cache`, `~/.android/build-cache`, `~/.gradle/daemon`, stale `*.lock` files in AVDs (only when no emulator runs) | checked; `~/.gradle/daemon` while a Gradle daemon runs ◆ |
| Emulators | **Android emulators**: every AVD in `$ANDROID_AVD_HOME` (else `$ANDROID_EMULATOR_HOME/avd`, `$ANDROID_USER_HOME/avd`, `~/.android/avd`), labelled `name (target)`; deleting removes the `.avd` dir and its `.ini`; `.avd` dirs without an `.ini` are listed as orphaned. **iOS simulators**: every device under `~/Library/Developer/CoreSimulator/Devices`, labelled `name (runtime)` from its `device.plist`; deleted with `xcrun simctl delete <udid>` when `simctl` works (marked `unavailable` when its runtime is gone), else its directory is removed; unreadable devices are listed as orphaned. Running AVDs and booted simulators are never listed. Always sized | all ◆ |
| Package caches | `~/.npm`, `~/.pnpm-store`, Yarn, Bun, `~/.pub-cache`, Flutter SDK `bin/cache` (active, FVM and asdf versions), `~/.cargo/registry`, `~/.cargo/git/db`, `~/.gradle/caches`, `~/.gradle/wrapper/dists`, `~/.kotlin`, Go build cache + `go clean -modcache`, pip, poetry, uv, pipenv, bundler, gem, CocoaPods, Homebrew | all ◆ |
| Docker | `docker builder prune -f` (build cache), `docker container prune -f` (stopped containers) and `docker image prune -af` (all unused images), sized from `docker system df`; only when the daemon answers | build cache checked; containers, images ◆ |

Paths nested under another listed path are collapsed so one wipe covers the tree. Scan roots nested under another root are dropped; a git repo root that is itself a project (Cargo workspace, plugin + `example/`) is scanned along with its sub-projects. Scan-time tool calls (`git`, `xcrun`, `docker`, `go`…) give up after 10 s.

### Flags

```
mdev purge [PATH...] [-n|--dry-run] [-y|--yes] [--all] [--only <cats>] [--skip <cats>] [--tmp-age <days>] [-v]
```

- `-n` prints the whole tree with sizes and default marks, deletes nothing.
- `-y` skips the tree and deletes the default selection; add `--all` to include the ◆ tier (whole emulators included).
- `--only` / `--skip` take comma-separated categories: `projects, extras, worktrees, temp, logs, xcode, android, emulators, package-caches, docker`.
- When stdout is not a terminal and `-y` is absent, the tree is printed and nothing is deleted (exit 2).

### Safety

Before any removal every path must be absolute, exist, live under your home, a scan root or a temp root, and must not be the home, a scan root, a project root, a temp root, `/`, `/Users`, `/Volumes/<disk>` or another system location. Paths failing these rules (e.g. a Flutter SDK under Homebrew's Caskroom) are dropped at scan time instead of being listed and refused. Symlinks are never followed when sizing or deleting; hardlinked files count once and other mounted filesystems are not entered. A temp directory's modification time only changes when entries are added or removed, so an old directory may still contain recently written files — review the Temp group before confirming.

## Installation

### Homebrew

```sh
brew tap <user>/tap
brew install mdev
```

### From source

Requires Rust. Run `make setup` if you don't have it.

```sh
git clone https://github.com/<user>/mdev
cd mdev
make install
```

## Usage

```sh
mdev purge -n                              # dry run — full tree with sizes, nothing deleted
mdev purge                                 # interactive tree for projects under . + home-wide caches
mdev purge ~/projects                      # scan all projects under ~/projects
mdev purge --only emulators                # just pick which AVDs / simulators to delete
mdev purge --only projects,extras -y       # non-interactive: delete default selection of two categories
mdev purge --skip docker,xcode             # leave Docker and Xcode alone
mdev purge --tmp-age 7 --all               # temp entries older than 7 days, globals pre-selected
```

## Requirements

- macOS or Linux. Xcode and iOS simulator items are macOS only; `xcrun simctl` is used when available.
- Optional tools enrich the scan when present: `git`, `docker`, `go`, `pgrep`, `plutil`.

## License

MIT
