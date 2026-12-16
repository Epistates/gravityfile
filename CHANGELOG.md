# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.6.0] - 2026-12-15

### Added

- 18 themes: the Catppuccin flavours, Tokyo Night, Gruvbox, Rosé Pine,
  Kanagawa, Everforest, Solarized, One Dark, Nord and Dracula, with light
  variants, plus `ansi`. `t` opens a picker that previews each theme as you
  move through it, and the choice is saved. Every built-in theme passes WCAG
  contrast checks for its text.
- The default theme, `auto`, asks the terminal for its background colour and
  picks a dark or light theme to suit it.
- Your own themes, as `themes/NAME.toml` in the config directory, starting from
  any theme and replacing the colours you name.
- Full mouse support: click to select, double-click to open, Ctrl-click or
  Alt-click to mark, a context menu on right-click, the wheel scrolls whatever
  is under the pointer, scrollbars you can drag, and clickable view tabs,
  directory tabs (middle-click closes one), path segments and key hints.
- `c` copies the selected path, its directory, its name with or without the
  extension, or its path relative to the scan, for every marked item at once.
  It uses the system clipboard, or OSC 52 through the terminal over SSH.
- `!` runs a shell command in the directory you are looking at, with `%s`,
  `%f` and `%d` for the selection, the file and the directory (also in
  `GRAV_SELECTION`, `GRAV_FILE` and `GRAV_DIR`), then rescans it. An empty
  command opens an interactive shell. Commands are remembered across sessions.
- `O` opens the selection in its default app, and the context menu can reveal
  it in Finder or Explorer.
- `Ctrl-a` marks everything in the directory, `*` inverts the marks, and `.`
  shows or hides dotfiles (saved like the other settings).
- The title bar shows where you are as a clickable breadcrumb, with the free
  space on that disk.
- The command palette suggests the commands matching what you type, with what
  each does, and `Tab` completes them. `Tab` completes directory names in the
  go-to prompt and after `:cd`.

### Changed

- A new layout: a title bar with the path and totals, a row of view tabs, and a
  status bar with the mode, messages and the keys that apply, in place of the
  old header and footer. Panels have rounded borders, and the focused one is
  highlighted.
- `t` opens the theme picker instead of cycling through the themes, and
  `:theme` on its own opens it too.
- New installs start on the `auto` theme instead of `gestalt`. A theme you
  chose before is kept.
- Right-click opens a context menu for the row instead of marking it. Ctrl-click
  or Alt-click marks.
- Miller columns are titled with the directory each one lists, or the file
  being previewed, instead of Parent, Current and Preview. The details panel
  shows beside them only on terminals 180 columns or wider.
- The mouse wheel scrolls the panel under the pointer, and does nothing over the
  title, tab and status bars.

### Fixed

- The age view scrolls to keep the selected directory on screen.
- Directory names in Miller columns line up with file names.

## [0.5.1] - 2026-12-15

### Fixed

- `cargo install gravityfile` no longer sits for minutes on the final `grav`
  step. The release profile now uses thin LTO with parallel codegen, so that
  step takes seconds instead of minutes (about 10 s instead of 6 min on an
  M4 Max). The prebuilt binaries
  from the GitHub release and the shell and PowerShell installers still build
  with fat LTO and one codegen unit, as before.

## [0.5.0] - 2026-12-14

A hardening release: an end-to-end audit of correctness, safety and
performance, with a regression test for every fix. Read **Changed** for the
behaviour changes before upgrading.

### Security

- `serde_json` is updated to 1.0.157, past RUSTSEC-2026-0650 (stack overflow
  when parsing untrusted input), RUSTSEC-2026-0649 and RUSTSEC-2026-0659.
- Archive extraction can no longer chmod, create directories or write outside
  the destination through chained or retargeted symlinks. Symlinks that climb
  above the extraction root are rejected, and so are archives that list the
  same entry twice.
- TAR extraction watches the decompressed stream for its ratio, total size and
  the free space left, and the zstd decoder window is capped at 128 MiB.
- Snapshot imports are bounded: 50 million entries by default, a cap on the
  decompressed size, and entry names that are empty, contain `/` or NUL, or are
  `.` or `..` are rejected as damaged.
- A plugin that fails, times out or is gone during `on_delete_start` now blocks
  the delete, and says why. Before, the delete went ahead.
- Plugin sandboxing is stricter: Lua deadlines also stop `pcall` and coroutine
  loops, plugin return values are bounded, `print` can no longer corrupt the
  worker's pipe, and a worker exits when the explorer dies.
- Permanent delete refuses to cross into a mounted volume.

### Fixed

- On Windows the scan history was written with no lock. Its lock file was
  opened for append alone, which Windows refuses to lock, so a trim could
  lose a record appended meanwhile. The lock file is now opened for reading
  too, and a test holds the lock.
- Switching between disk usage and apparent sizes (`b`) while a directory listing or
  cached-scan copy was loading could show that directory in the old measure.
  The listing is now brought to the current measure when it arrives.
- The shell wrapper from `grav init` broke every subcommand (`grav scan --top
  2 DIR` exited 2). It now passes the directory file in the
  `GRAVITYFILE_CWD_FILE` environment variable. Rerun `eval "$(command grav init
  ...)"` or restart the shell to pick up the new function; `--cwd-file` still
  works on the binary.
- A file dated before 1970 no longer makes JSON reports, `export` and snapshots
  fail. Such times are written as signed seconds; ordinary times and old files
  are unchanged.
- Snapshots stay read-only from Visual mode (`V`, `d`, `x`) and from every
  other file-changing entry point. Before, Visual `d` in a snapshot could trash
  local files that exist at the snapshot's paths.
- Moving or copying with Overwrite no longer destroys the source when it sits
  inside the item being replaced, and a replaced item is kept until its
  replacement is in place.
- A cross-filesystem move keeps its source if any entry or extended attribute
  fails to copy, and reports a partial move as failed instead of undoable.
  macOS now carries ACLs, resource forks, hidden and nodump flags and the
  creation time.
- TAR creation writes exactly the declared length of each file and fails if a
  file changes while it is archived; special files inside a tree are skipped in
  both TAR and ZIP. Staging directories holding read-only folders are removed
  on failure.
- Trash undo works for batches that take longer than two seconds.
- Treemap: the selection always lands on a drawn tile, items that do not fit go
  in a "+N more" tile, unmeasured and empty items show in a strip instead of
  vanishing, tiles leave no gaps, and wide and combining characters render
  correctly.
- The cursor and a Visual selection stay on the same entry when a scan
  finishes, a refresh lands, a rename happens or the sort changes, and lists
  are clamped after rows are deleted.
- Going to a directory outside the scanned tree (a typed path, a bookmark,
  going up past the scan root, or switching to a tab there) no longer freezes
  the interface on a slow or hung mount. The path is resolved and the directory
  listed in the background, the header shows "opening ..." and Esc cancels it,
  and a newer navigation replaces an older one still waiting.
- Switching to a tab that is outside the scanned tree no longer cancels the
  scan running for another tab. It carries on in the background, its result is
  kept and shown when you go back, and going back while it still runs picks it
  up again.
- Saving or deleting a bookmark no longer writes the settings file on the UI
  thread. Writes are queued in order, so a quick second change cannot be
  overwritten by an older one, a failure shows as an error, and quitting waits
  briefly for them. Showing a directory above the scan root also copies the
  finished scans of its subdirectories off the UI thread now.
- Saving the settings (`s` in the settings modal) goes through the same
  ordered write queue, so it no longer waits on the disk and a bookmark made at
  the same moment cannot overwrite it with older settings; the last write holds
  the latest state. A failed save shows "Failed to save settings" and the edits
  stay applied for the session (the modal no longer stays open to retry; the
  next successful write saves them).
- Entering a directory whose finished scan is kept copies that scan in off the
  UI thread, as it already did for a listing: the directory shows "(loading...)"
  for a moment. A result that arrives after the tree moved on, or after a newer
  scan filled the directory in, is dropped.
- A scan that finishes in the background after you switched away is now added
  to the scan history, as one that finishes on screen is. The growth shown for
  the displayed tree is unaffected.
- Esc and `q` cancel a running delete, and Ctrl-C quits from every mode after
  stopping the work. A panic, SIGTERM or SIGHUP no longer leaves the shell in
  raw mode with mouse reporting on.
- Large scans no longer redraw on every progress report, and mouse movement no
  longer redraws. Refreshes no longer count or sort the whole tree.
- The Duplicates and Age views are analysed again after a file operation.
- Mouse clicks only act inside the drawn list rows.
- Image previews re-encode after a resize, honour EXIF orientation and are
  refused cleanly when they have too many pixels. Text files that are not UTF-8
  preview instead of failing, and the archive preview can scroll to its last
  entry. Syntax highlighting no longer bleeds a comment onto the lines after it.
- Plugins: calls to one plugin queue in order instead of failing with "plugin
  already has an active request"; a Lua error no longer kills the plugin, and a
  timed-out worker restarts on the next call; plugins load in the background;
  `fs.read` accepts a small `limit` on large files and no longer hangs on a
  FIFO.
- Trees scanned with a depth limit keep their sizes and counts through size
  mode toggles, recounts and snapshot reads.
- Scans that follow symlinks no longer loop on links back to an ancestor, and
  remeasure to the same totals as the scan. Scanning an unreadable root is an
  error, and a root named like an ignore pattern is no longer dropped.
- A snapshot of a truncated or oversized zstd stream fails cleanly. The version
  and kind checks run before the data is parsed.
- ncdu export and import keep symlinks and executable bits in a round trip.
- `grav age` reports files with no recorded modification time (an ncdu dump
  made without `-e`) as "Unknown age" instead of calling them brand new, and
  never reports a directory holding one as stale.
- Duplicate detection works through symlinks on trees scanned with `-L`, skips
  files outside the size range before reading them, and honours excluded
  directories.
- `parse_size` and `format_size` round correctly at unit boundaries,
  concurrent history appends no longer corrupt the file, and diffs and
  serialization of very deep trees no longer overflow the stack.
- On macOS, git status matches decomposed Unicode file names, and it can be
  cancelled promptly.
- `grav completions | head` no longer aborts; `init`, `completions` and `man`
  exit 0 when the reader closes the pipe.
- `grav` without a terminal exits 1 with a message instead of writing escape
  codes into the pipe.
- `gravityfile-ops` no longer lists `serde_json` as a normal dependency. Only
  its tests use it.
- Git status is loaded only for entries the scan keeps. Before, the status
  query ignored `--no-hidden`, ignore patterns and `max_depth`, so it did work
  and held memory for entries the tree never contained. The tree is unchanged.
- Scanning with ignore patterns allocates less: each directory builds the
  paths it matches in one buffer instead of one allocation per entry (about
  27% fewer allocations on a large tree with a pattern set). Results are the
  same.
- `grav scan`, `diff` and `history` no longer panic on a snapshot whose time is
  outside the calendar range (a hostile or corrupt file); they show
  "an unknown time".

### Changed

- On Windows, `gravityfile-ops` uses `windows-sys` 0.101 (was 0.61). On Unix the
  no-replace rename goes through `rustix` and the macOS metadata copy through
  `libc`'s own `copyfile`, instead of hand-written system calls and
  declarations. Behaviour is unchanged.
- Building gravityfile from source, or depending on its crates, now needs
  Rust 1.99 or newer (previously 1.90). Run `rustup update` if your
  toolchain is older. Prebuilt binaries are unaffected.
- Copies preserve file, directory and symlink times through the standard
  library, and `gravityfile-ops` no longer depends on `filetime`.
- `chrono`, which is unmaintained (RUSTSEC-2026-0543), is replaced by `jiff`.
  Local dates print as before; no file format changes. The advisory exception
  for it is gone from `deny.toml`. The exception for `bincode` (RUSTSEC-2025-0141,
  reached through `syntect`) stays: syntect 5.3.0 is its latest release and
  every parsing feature of it needs bincode.
- Every dependency is updated to its latest release, including `zip` 9.9,
  `mlua` 0.12.3, `clap` 4.6.9 and `ratatui-image` 12.
- Search: smart case now applies to glob and regex (regex was always
  case-sensitive, glob always insensitive); a glob `*` no longer crosses `/`,
  a glob without a `/` matches file names only, and `**` crosses directories;
  `t:` and `e:` are not facets in regex mode; `age>` and `age<` are strict while
  `>=` and `<=` are inclusive; repeated size or age bounds intersect;
  `ext:tar.gz` works; and fuzzy search treats `/` as a word boundary.
- Bookmarks bound to `d`, `j`, `k` or `q` now jump to the bookmark; remove one
  with Delete or Ctrl-D. Settings save with `s` or Ctrl-S, and Esc with unsaved
  edits asks first. A cancelled or failed move leaves its remaining items cut.
  Enter on a program, installer or shortcut (`.command`, `.app`, `.dmg` and
  similar) asks for a second Enter. `$EDITOR` and `$VISUAL` may carry arguments
  such as `code -w`.
- Going to a directory whose finished scan was kept, because you left it by
  going up past the scan root or by switching tab, shows that scan at once
  instead of listing the directory again and rescanning it. Press `R` to
  rescan.
- Snapshots no longer preview local files, and `x` and `:cut` are refused in
  one.
- `grav duplicates SNAPSHOT` warns that it compares the live files at the
  snapshot's paths; its JSON `parameters` gain `input` and, for snapshots,
  `contents`. `grav export -o FILE` keeps the permissions of the file it
  replaces. `--cwd-file` shows its environment variable in `--help`, and the
  exit status help says 128 plus the signal number.
- Plugins: manifest `permissions`, `hooks`, `min_version` and `dependencies`
  are now enforced (`filesystem = "none"` removes `fs`; an omitted key still
  means read access to the scan directory), a plugin may be a single `.lua`
  file, plugins that fail to load are listed, plugins no longer share globals,
  a hook with no `value` returns `None`, and the in-process deadline error is
  `Timeout`. The worker protocol is version 3. The `[plugins]` settings table
  can disable plugins or set their timeout and memory.
- The age report gains `undated_files` and `undated_size` (0 when absent). ncdu
  dumps written by grav carry `grav_target`, `grav_broken` and `mode`; other
  readers ignore them. Dumps also carry `nlink` on hard-linked files, and grav
  reads it back (see Added). A theme's `muted` colour is adjusted in Latte,
  Nord and Dracula for contrast, and text on filled cells picks the better-reading ink.
- The release workflow runs with a read-only token except where it publishes,
  and only builds tags that are plain version strings on `main` with a passing
  CI run. Release archives include `THIRD-PARTY-NOTICES.html`, and every crate
  ships its licence files.

### Added

- Hard-link counts: a multiply linked file now keeps its link count in the
  tree (`FileNode::nlink`, 0 when it has a single link or the count was not
  recorded). `grav export -f ncdu` writes it as `nlink`, as ncdu 1.16 and later
  do, and imports of ncdu and grav dumps restore it. JSON snapshots carry an
  `nlink` field on hard-linked files only, so exports of trees without hard
  links are byte for byte what they were, and older snapshots still load.
  `FileNode` gains a public field, so code that builds one with a struct
  literal needs `nlink: 0`.
- `GitStatusCache::initialize_filtered`, which loads git status only for what
  a scan with a given `ScanConfig` keeps.
- A fuzz target for key notation and `keymap.toml`.
- Public API: `gravityfile_core::time_serde`, `Timestamps::unknown` and
  `known_modified`, `FileNode::is_truncated`, `FileTree::{remove_all,
  is_truncated}`, `NodeBudget`, `FileTree::deserialize_with_budget`;
  `DeleteComplete::started_at` and `UndoLog::record_trash_at` in
  `gravityfile-ops`; `GuardVerdict`, `Discovery`, `LoadFailure`,
  `LoadedPlugin`, `PluginSettings`, `Hook::can_veto` and
  `PluginManager::{discover, load_plugin_async, reload_plugin, load_failures}`
  in `gravityfile-plugin`. No existing signature changed.
- Fuzz targets for the history reader, glob compilation, JSON tree output and
  plugin manifests, and CI jobs for `cargo publish --dry-run`, the fuzz crate,
  the notices generator and `cargo deny` on `fuzz/`.

## [0.4.2] - 2026-11-18

A dependency and security release. There are no changes to `grav`'s
behavior or to the public API.

### Security

- `libz-sys` is updated to 1.1.33, past RUSTSEC-2026-0544 (a heap buffer
  overflow) and RUSTSEC-2026-0418 (the build script leaked environment
  variables into the build directory). It reaches grav through `git2`.
- `zstd` is updated to 0.14.4, with `zstd-safe` 8.3.0 and `zstd-sys` 2.1.3,
  past the memory-safety advisories RUSTSEC-2026-0391 and RUSTSEC-2026-0395
  to -0406 (use-after-free, double free, out-of-bounds reads, uninitialized
  memory and a heap overflow) and RUSTSEC-2026-0410.
- `zip` is updated to 9.7, `rustix` to 1.1.6, and every other compatible
  dependency to its latest version.

### Changed

- The workspace uses Cargo's resolver 3, which keeps dependency updates
  within the minimum supported Rust version (1.90).
- `deny.toml` ignores RUSTSEC-2026-0543 (`chrono` is unmaintained), with the
  reason recorded. `chrono` is used directly and a move to `jiff` or `time`
  has not been qualified.
- `filetime` stays at 0.2.29: 0.2.30 deprecates its API on Rust 1.99 and
  later, and CI builds with warnings denied.

## [0.4.1] - 2026-10-20

The release binaries for 0.4.0, which were never published because the
static Linux build failed. What changed in 0.4.0, a rewrite of the scanner,
explorer and command line, is in the
[0.4.0 notes](https://github.com/epistates/gravityfile/blob/main/CHANGELOG.md#040---2026-10-20).

### Fixed

- The static (musl) Linux build links. The no-overwrite rename now makes the
  `renameat2` system call itself, since musl has no wrapper for it, and CI
  builds and tests for musl.

## [0.4.0] - 2026-10-20

A rewrite of the scanner, the explorer's internals and the command line,
with release binaries for macOS, Linux and Windows. It is the first release
on crates.io since 0.2.4: 0.3.0 was released on GitHub only, and 0.3.1 was
never released, so its changes are listed here. Upgrading from 0.2.4, see
also the [0.3.0 notes](https://github.com/epistates/gravityfile/releases/tag/v0.3.0).
Several changes are breaking: the `gravityfile` executable is
gone (use `grav`), report options and JSON changed (`schema_version` 2),
plugins are Lua only, and settings moved on macOS.

### Security

- Plugins cannot read past their read-size limit, even when they ask for a
  larger one, and cannot read special files such as FIFOs, which could block.
- An archive cannot be created inside the directory being archived, and an
  interrupted archive leaves nothing behind.
- `zip` is updated to 9.0, past RUSTSEC-2026-0367, -0368 and -0369. Those
  affect zip's own extraction helpers, which grav never used: its
  extraction already drops setuid and setgid bits and keeps symlinks inside
  the destination. Opening a ZIP still reads only its directory, not the
  whole archive, which zip 9 would otherwise scan.
- Dependencies are updated past the vulnerable `crossbeam-epoch` 0.9.18 and
  the unsound `git2` 0.20 line; BLAKE3's unused memory-mapping feature, and
  with it `memmap2`, is gone.

### Added

- **`grav diff OLD [NEW]`** shows what grew, shrank, appeared or went between
  two scans, largest changes first per directory. Each side is a snapshot or
  a directory; with one snapshot it is compared with the same place today,
  scanned with the snapshot's scope. Text or JSON.
- **Plugins that work as documented.** Hooks run in the background, so a
  slow plugin no longer freezes navigation; only `on_delete_start` (which
  can refuse the delete) and `on_shutdown` are awaited. `gf.notify` now
  shows its message in the status line, plugin failures are reported
  instead of only logged, and hooks receive the context (directory, theme,
  selected entry) as a third argument. Scan start and error, delete, copy,
  move and rename completion, and analysis hooks now fire. Hooks the
  explorer never fired and the unrendered `ui` namespace are removed, and
  the plugin guide and example are rewritten to match.
- `grav scan --top N` lists the largest files anywhere below the root, and
  `grav scan --by-type` totals the space by file extension.
- **Scan history.** Each full scan in the explorer, and `grav scan --record`,
  adds a summary to `history.jsonl` in the data directory. `grav history
  [PATH]` shows a directory's size over time and what changed most;
  `--all` lists every recorded directory. The explorer's header shows the
  change since the last scan of the same place. `record_history = false`
  turns it off.
- **Browse snapshots in the explorer.** `grav root.json.zst` opens a saved
  scan or ncdu dump read-only, without touching the filesystem: navigation,
  search, the treemap, size toggling and age analysis work; file operations,
  rescans and duplicate detection are refused with an explanation.
- **Themes.** `gestalt`, `latte`, `nord`, `dracula` and `ansi`, shared with
  carwash, replace the fixed dark and light themes. They keep the
  terminal's background, fall back to `ansi` without 24-bit colour, and can
  be chosen in `settings.toml`, the settings screen or with `:theme nord`.
- **Search filters.** Explorer search takes `size>100mb`, `age>30d`,
  `type:f`, and `ext:log,tmp` alongside the search text; filters alone list
  the largest matches. Malformed filters are treated as text.
- **Configurable keys.** `keymap.toml` in the config directory rebinds or
  unbinds explorer keys using names like `<C-u>` and actions like
  `move_down`; the README lists them. The help overlay and footer hints are
  generated from the bindings in effect, so they always match, and the help
  now scrolls instead of cutting off what did not fit. Uppercase bindings
  work whether or not the terminal reports Shift.
- **Snapshots.** `grav export` saves a complete scan as JSON or, with
  `-f ncdu`, as an ncdu dump; a `.zst` output is compressed. `scan`, `age`,
  `duplicates` and `export` accept a snapshot in place of a directory, including
  dumps from `ncdu -o`, and `-A`/`-l` re-measure it without rescanning.
- `grav init bash|zsh|fish` prints the shell function that follows the
  explorer's directory on exit, `grav completions <shell>` prints completions,
  and `grav man` prints a manual page.
- Scan options on every report command: `-A/--apparent-size`,
  `-l/--count-links`, `-L/--follow-symlinks`, `--cross-fs`, `--no-hidden`,
  `-e/--exclude`, `-j/--threads` and `--git`.
- `--color auto|always|never` (honouring `NO_COLOR` and `CLICOLOR_FORCE`), a
  progress spinner while scanning, and `--binary` for KiB/MiB units.
- Copies use reflinks where the filesystem supports them and `copy_file_range`
  on Linux, and preserve sparse files, hard links and extended attributes.
- Archive extraction limits total size, entry count and compression ratio, and
  supports `.tar.zst`.
- Prebuilt binaries for macOS (Apple silicon and Intel), Linux (arm64 and
  x86_64, plus a static x86_64 musl build) and Windows, with shell and
  PowerShell installers and build provenance you can check with
  `gh attestation verify`.

### Changed

- **Sizes now match `du`.** Directories include their own allocation, hard
  links count once in apparent-size mode too (`-l` counts every link), and
  `max_depth` limits only what is listed, not what is counted. FIFOs, sockets
  and devices are listed instead of silently skipped.
- **The scanner is about 2.5× faster and uses less than half the memory.**
  Metadata is read in parallel and the tree is built in a single pass.
- **Sizes display in decimal units** (`kB`, `MB`, like Finder). Size arguments
  accept both: `MB` is 10^6 bytes and `MiB` is 2^20.
- **One binary, `grav`.** The `gravityfile` executable is gone; the package is
  still `gravityfile`.
- **Report commands:** `-f/--format text|json` replaces `--format`/`--envelope`;
  JSON always uses the versioned envelope, now `schema_version` 2. `grav scan`
  lists the largest entries with `-d/--depth` (default 1) and `-n/--limit`
  (default 20) in place of `--max-depth`/`--top`, and its JSON is a flat list of
  entries. `duplicates` and `age` take `-n/--limit`. Ages need a unit, and a
  bare `m` is rejected as ambiguous: use `min` or `mo`.
- **Exit status:** 3 for incomplete results with `--strict`, 130/143 when
  interrupted (was 1 for both).
- **Settings and plugins moved to `~/.config/gravityfile` on macOS**, matching
  Linux, from `~/Library/Application Support/gravityfile`; the old directory is
  moved automatically on first run. `GRAVITYFILE_HOME` puts all of
  gravityfile's files under one directory.
- Git status is computed only when asked for (`--git`; always in the explorer).
- Overwriting a file on paste moves the old one to the Trash. Copies, moves,
  renames and archive extraction are staged and published with a single
  no-clobber rename.
- Plugins are Lua only.
- Logging is off unless `--log-file` or `RUST_LOG` is given.
- Building needs Rust 1.90 or newer.

### Removed

- `grav recover` and the recovery journals: operations are staged and
  published atomically instead, and replaced files go to the Trash.
- Rhai plugins.
- Report JSON node ids, content hashes, and access and creation times, and the
  scanner's content-hashing option.

### Fixed

- Ages in a snapshot or ncdu dump are measured from when it was taken, not
  from today. Ages print in the units `--stale` reads them in, so the
  default reads "untouched for over 1 year" rather than "11 months", and
  counts of one are singular.
- An ncdu dump with a time too large to represent is read, with that time
  unknown, instead of crashing.
- A snapshot's sizes and counts are worked out from its entries, as for an
  ncdu dump, rather than taken from the file, so an edited or damaged
  snapshot cannot show totals its entries do not add up to or slip past
  `--max-entries`. One whose files have entries inside them is reported as
  damaged.
- Unreadable directories are reported as warnings instead of silently
  producing a smaller total.
- Delete and marking can no longer target the scan root or the directory being
  viewed; declining a delete keeps the marks you made yourself; marking a
  duplicate group keeps one copy.
- Mouse clicks select the row under the pointer after scrolling.
- `grav scan`'s total is the full disk usage of the root, not just its files.
- **Deleting, copying, moving, renaming or creating anything in the explorer
  no longer throws away the scan.** Each operation used to rescan the directory
  being viewed and replace the whole tree with it, so a delete inside a
  subdirectory of a ten-minute scan of `~` left only that subdirectory. Now only
  the changed entries are scanned again and updated in place, with every
  parent's size recomputed. `R` likewise rescans just the directory being
  viewed.
- Starting a copy, move, delete or other operation cancelled a scan in
  progress. Operations now run alongside a scan; only duplicate and age
  analysis, which they would make stale, is cancelled.
- Explorer search found nothing when the query had a capital letter. It now
  uses smart case (a capital makes the query case-sensitive) and fzf syntax:
  space-separated terms, `^prefix`, `suffix$`, `!exclude`, `'exact`.
- The chosen sort order is kept after a rescan or when moving to a new
  directory; directory listings no longer briefly appear in name order.
- Going to an ancestor of the scanned directory (Ctrl-g) showed an empty pane.
  Go-to now behaves like jumping to a bookmark: Backspace returns, and marks and
  the clipboard are kept.
- Closing a directory tab returned to the closed tab's directory.
- Each directory tab keeps its own selection and back/forward history.
  Switching tabs used to reset the selection, and every tab shared one
  history, so Backspace could jump to a place visited in another tab. A tab
  whose directory was deleted from another tab opens on what remains.
- Going back selects the entry you left, even after re-sorting, a refresh or
  switching between the tree and Miller layouts; it used to restore a row
  number, which could land on a different entry. Backspace now goes back in
  the treemap too, and the Miller preview and parent column follow every way
  of moving (`:cd`, going to the root, create-and-enter), not just some.
- The `default_layout` setting was ignored at startup.
- Directory sizes in the tree were shifted out of their column.
- Double-click enters a directory, as the help says.
- **The explorer stays responsive on huge trees.** Marking files made every
  frame walk the whole tree once per mark (over two seconds per frame with 100
  marks in a million-file scan), and every frame rebuilt every visible row and
  every entry of each Miller column. A frame now builds only the rows on screen:
  under 3 ms at any scroll position, with or without marks.
- The Miller parent column scrolls to keep the current directory in view.
- The explorer can show apparent sizes: `grav -A`, or `b` to switch while
  browsing, which re-totals the tree instantly instead of rescanning.
- Opening a directory before the scan reached it, and the Miller parent
  column at the scan root, no longer freeze the explorer while the
  directory is read; it shows "(loading…)" until the entries arrive.
- The explorer's duplicates view keeps the 10,000 groups wasting most space,
  up from 100, and says when smaller groups were left out.
- Page Up and Page Down move by a screenful rather than ten rows.
- The file preview scrolls: `J`/`K`, or the mouse wheel over the preview.
  It used to show only the first screenful of a file, listing or archive.
- An invalid name in the rename or create prompt keeps the prompt open with
  the reason, instead of closing it and losing what was typed. Rename and
  create now apply the same name rules, so a backslash is accepted on Unix.
- The bulk rename confirmation scrolls with the selection. It used to show
  only the renames that fit, so the rest could not be reviewed before
  confirming.
- Copy and move report how much data they transferred.
- The treemap dims cut items and italicises copied ones, as the tree does.
- Text previews show how many lines the file has, so a truncated preview says
  so.
- Duplicates are grouped by file length, not by allocated size, which could
  differ between identical files.
- A directory cannot be copied or moved into itself.
- Undoing an overwrite no longer deletes the item that was there before.
- Bulk renames can swap names and rename in cycles, and roll back as a whole
  if any rename fails.
- Copies keep the timestamps of files, directories and symbolic links.
- Previews and archive listings no longer block the explorer while they load.
- The terminal is restored after an error or a failed external command, not
  only on a clean exit.
- Git status is found for paths reached through a symlink or other alias.
- Size and age arguments that are negative, not finite or too large are
  rejected instead of crashing.
- On Windows, scanned files no longer all share one made-up file identity.
- Windows fixes: the explorer builds and runs; Git status appears; paths
  show single backslashes, not doubled ones; copying or moving onto a
  different file of the same size no longer takes the two for one file; and
  items whose path is longer than 260 characters can be copied and moved.

## [0.3.0] - 2026-06-14

First release since 0.2.4; this entry consolidates all changes shipped since
that release.

### Security

- **Enforced plugin sandbox permissions** - (Correction: the manifest permissions were parsed but not applied until the release after 0.4.2.) Declared `PluginPermissions` are now bridged into an enforced `SandboxConfig` scoped to the scan root, so a plugin's filesystem/network/env/command grants are actually applied rather than advisory; filesystem access defaults to deny-all via the new `fs_read_roots` configuration
- **Hook dispatch timeouts** - Hook dispatch is bounded by a timeout so a slow plugin cannot stall the app (the Tower pipeline mentioned in the original note no longer exists)
- **WASM runtime removed** - Removed the Extism/WASM plugin runtime because the latest Extism release pins a vulnerable Wasmtime line; the Lua plugin runtime remains supported (Rhai has since been removed)

### Fixed

- **Data-loss-safe overwrites** - `Overwrite`/`OverwriteAll` copy and move operations now stage into a temporary sibling and atomically swap into place, so a mid-operation failure can never destroy the existing destination
- **Directory recursion guard** - Added a maximum directory recursion depth to prevent stack overflow on adversarially deep nesting during recursive copy/move
- **Lua value conversion drift** - Centralized Lua↔`Value` conversions in `lua/convert.rs` so the main runtime and the isolated context can no longer disagree on array-vs-object handling (the isolate previously flattened Lua arrays into objects)
- **Quit unresponsive during mouse activity** - Replaced sync `crossterm::event::poll`/`read` drain loop with async `EventStream::now_or_never()`, fixing key events (`q`, Ctrl-C) being dropped when mouse motion floods the event queue
- **Slow quit** - Skip event drain, navigation check, and suspend handling once quit is triggered; reduced runtime shutdown timeout from 100ms to 10ms
- **Terminal cleanup on quit** - Drain buffered events after disabling mouse capture before restoring terminal, preventing raw escape sequences from leaking to the shell
- **Crossterm backend alignment** - Updated Ratatui/Crossterm integration to use a single Crossterm 0.29 backend stack
- **Unused `treemd` dependency** - Removed the optional Rust `treemd` crate and feature while preserving external `treemd` command integration
- **Robustness coverage** - Added integration tests for copy/move/undo file workflows, symlink-preserving copies, duplicate hardlink handling, and age-analysis bucket/stale-directory reporting

### Changed

- **Ops internals deduplicated** - Extracted shared copy/symlink/remove helpers across the copy and move paths
- **TUI/scan/core refinements** - Rendering, scanning, tree, and configuration cleanups
- **Dependencies updated** - Bumped direct workspace dependencies to current releases, including `zip` 8, `bzip2` 0.6, `rayon` 1.12, `compact_str` 0.9, `which` 8, and `crossterm` 0.29
- **Latest dependency refresh** - Updated direct dependencies to latest available releases, including `mlua` 0.12.0-rc.1 and the direct Unix `libc` dependency to 1.0.0-alpha.3
- **Lockfile refreshed** - Pruned stale transitive dependencies after removing the unsafe WASM runtime path and unused optional dependencies
- **Clippy cleanups** - Kept the workspace warning-free under `cargo clippy --workspace --all-features -- -D warnings`

## [0.2.4] - 2026-03-11

### Added

- **WASM Plugin Runtime** - Full WebAssembly plugin support via Extism:
  - Load `.wasm` plugins alongside Lua and Rhai scripts
  - Hook dispatch, method invocation, and isolated execution contexts
  - Automatic hook discovery by inspecting WASM exports
- **Plugin System Integration** - TUI now initializes and dispatches lifecycle hooks:
  - `OnStartup`, `OnShutdown`, `OnNavigate`, `OnScanComplete` hooks
  - Plugin manager with Lua, Rhai, and WASM runtimes registered at startup
  - Non-blocking hook dispatch via `tokio::spawn` for scan-complete events
- **Git Status Integration** - Real-time git status indicators in file listings:
  - Modified (`M`), Staged (`A`), Untracked (`?`), Ignored (`!`), Conflict (`C`) indicators
  - Color-coded status using theme colors (modified=yellow, staged=green, etc.)
  - Automatic detection of git repositories
  - Works in both Tree and Miller column views
- **Treemap Visualization** - Squarified treemap view for disk usage analysis:
  - Space-filling rectangular layout showing relative file/directory sizes
  - Color intensity based on size ratio
  - Keyboard navigation (arrow keys, Enter to drill down, Backspace to go up)
  - Directory/file indicators with different border styles
  - Size labels displayed within rectangles
- **Visual Mode** - Vim-style range selection:
  - Press `V` to enter visual mode
  - Use `j`/`k` to extend selection up/down
  - Selected range highlighted
  - `Esc` exits and marks the selected range
  - Works seamlessly with existing mark system
- **Archive Support** - Create and extract archives with full format support:
  - **Supported formats:** ZIP, TAR, TAR.GZ, TAR.BZ2, TAR.XZ
  - **Commands:** `:extract [destination]`, `:compress <name.zip|tar|tar.gz|...>`
  - **Archive preview:** Shows file listing with sizes, compression ratios, and symlink indicators
  - **Symlink support:** Preserves symlinks in archives (ZIP via Unix mode, TAR via link headers)
  - **Loop detection:** Prevents infinite recursion when archiving circular symlinks

### Security

- **CRIT: Rhai code injection** - Replaced string interpolation in `call_function` with `Engine::call_fn` using typed args and stored AST, eliminating arbitrary code execution via plugin args
- **CRIT: TAR decompression bomb bypass** - Size limits now check actual bytes written to disk via `symlink_metadata` instead of trusting attacker-controlled header sizes
- **CRIT: Cross-filesystem move data loss** - Added cleanup on partial copy failure and warning on source removal failure to prevent duplicate/orphaned content
- **HIGH: Plugin sandbox bypass (Rhai)** - All `fs_*` functions now gate on `SandboxConfig.can_read()` via `Arc`-shared config
- **HIGH: Plugin sandbox bypass (Lua)** - `LuaRuntime` now stores and passes `SandboxConfig` to `create_fs_api` instead of `None`
- **HIGH: Plugin sandbox bypass (WASM)** - Manifest now maps sandbox config to `allowed_paths`, memory limits, timeout; WASI disabled by default
- **MED: ZIP symlink escape** - Deferred symlink extraction to second pass preventing symlink-redirected `create_dir_all`
- **MED: Chained symlink attack** - Always validate symlink targets against canonical destination, not only when `..` present
- **MED: Empty sandbox = full access** - Empty `allowed_read_paths`/`allowed_write_paths` now deny by default instead of granting unrestricted access
- **MED: Lua `fs.read_bytes` unbounded read** - Uses `File::open().take(limit).read_to_end()` instead of full allocation
- **MED: Lua instruction timeout bypass** - Wrapped isolate execution in `tokio::time::timeout` for wall-clock enforcement alongside instruction counter
- Archive extraction hardened with path traversal prevention, ZIP bomb detection, and symlink escape prevention

### Fixed

- **Windows build** - Replaced unstable `windows_by_handle` APIs (`file_index()`, `number_of_links()`) with stable fallbacks; hardlink dedup skipped on Windows
- **Move undo pipeline** - Added `MoveComplete` struct carrying `moved_pairs` from move operations, enabling proper undo recording
- **Cross-filesystem undo** - Undo now falls back to copy+delete when `fs::rename` fails across filesystems
- **Windows symlink** - Choose `symlink_dir` vs `symlink_file` based on target type; log failures instead of silent discard
- **Fuzzy search highlights** - Fixed misalignment on non-ASCII filenames by using character positions instead of byte offsets to match nucleo's UTF-32 indices
- **Viewport height** - Correctly subtracts 5 rows when directory tabs are visible instead of always 4
- **Git pathspec** - Empty relative path at repo root now produces `**` instead of `/**`
- **Filename validation** - Uses byte length (`name.len() > 255`) matching OS enforcement instead of char count
- **Archive symlink icon** - Symlinks in archive preview now show distinct `@ ` icon instead of directory icon
- **Doc link warnings** - Escaped `[PATH]` in doc comments to prevent rustdoc treating them as links
- Broken doc comment continuation in plugin crate module docs
- Test assertions updated to match actual `ScanConfig` defaults
- `ContentHash` test helpers updated for `Box<ContentHash>` optimization
- Duplicate finder tests fixed for correct file count assertions

### Changed

- **API Modernization** - ~25 function signatures changed from `&PathBuf` to `&Path` across all crates, following Rust idioms for borrowed path parameters
- **Clippy Clean** - Eliminated all clippy warnings across the workspace (let-chains, derive Default, redundant closures, clamp, strip_prefix, etc.)
- **InodeTracker** - Replaced `DashMap` with `HashMap` since access is single-threaded; ~15% faster inode tracking
- **GlobSet reuse** - Scanner reuses `ScanConfig`'s pre-compiled `GlobSet` with fallback compilation for builder-created configs
- **Progress counter** - Replaced `Arc<AtomicU64>` with plain `u64` in sequential scan loop
- **`truncate_to_width`** - Extracted shared function to `ui/mod.rs`, eliminating 3-way duplication
- **`TuiConfig`** - Added `#[non_exhaustive]` to prevent future breakage from field additions
- **Cross-device filter** - Extended to non-directory entries (files and symlinks), not just directory pruning
- **Undo System Simplification** - `FilesDeleted` variant now stores `paths: Vec<PathBuf>`; `can_undo()` always returns `false` for deletions
- **HookResult Serialization** - Added `Serialize`/`Deserialize` derives for WASM interop
- **Dependencies Updated** - All workspace dependencies brought to latest versions

## [0.2.2] - 2026-01-16

### Fixed

- **Critical: Safe Deletion with Trash** - All deletions now move files to system trash instead of permanent deletion, allowing recovery of accidentally deleted files
- **Critical: Symlink Safety** - Fixed symlink handling across all file operations to prevent accidental deletion of symlink targets:
  - Uses `symlink_metadata()` instead of `is_dir()` to avoid following symlinks
  - Symlinks are always removed as files, never following their targets
  - Applies to delete, copy, move, and undo operations
- **Critical: Errors View Delete Behavior** - Pressing `d` in Errors view now correctly deletes the selected broken symlink, not items from the Explorer view
- **Delete Confirmation Modal** - Now shows full paths (truncated from left if needed) instead of just filenames, with type indicators (🔗 for symlinks, 📁 for directories)
- **Errors View Toggle Mark** - Space key now properly marks/unmarks broken symlinks in Errors view

### Added

- **Errors View Footer Hints** - Shows available actions (`Spc` to select, `d` to delete, `Esc` to clear)
- **Errors View Delete Hint** - Selected broken symlinks show `[d to delete]` hint
- **Errors View Mark Indicator** - Marked items show `[x]` prefix
- **Comprehensive Symlink Tests** - Added tests for deleting symlinks to files, directories, broken symlinks, symlink chains, and directories containing symlinks

### Changed

- Delete confirmation now says "Move to trash?" instead of "cannot be undone"
- Success messages now say "Moved to trash" instead of "Deleted"

## [0.2.1] - 2025-12-14

### Added

- **Settings Modal** - Persistent user settings with `,` keybinding:
  - Scan on startup (enabled by default)
  - Show hidden files
  - Default layout mode
  - Settings saved to `~/.config/gravityfile/settings.toml`
- **Duplicates View Heat Graph** - Visual heat bars showing relative wasted space per group
- **Duplicates View Help Section** - Dedicated help section explaining duplicates-specific keybindings
- **Context-Aware Footer** - Footer hints change based on selection (group vs file)
- **Parent Directory Navigation** - Navigate beyond scan root all the way to `/`:
  - `h`/`←`/`Backspace` now navigate to parent directory in both Tree and Miller modes
  - Tree view: `h` collapses if expanded, navigates back if collapsed or on file
  - Automatically lazy-loads parent directories when navigating above scan root
  - Miller columns parent pane updates correctly when navigating beyond original scan root

### Changed

- **Duplicates View UX Overhaul**:
  - `Space` on group header now toggles all files in group
  - `d` on group header marks all duplicates (keeps first as original)
  - Files labeled as "keep" (green) vs "dup" (muted) for clarity
  - Marked files shown in red for visibility
  - Header shows "reclaimable" instead of "wasted" (positive framing)
  - Heat bars use color gradient (red → orange → yellow → green) based on impact
- **Polished Footer Styling** - Keybinding hints now use pill/badge style with background colors
- **Scan on Startup** - Now enabled by default (can be disabled in settings)

### Fixed

- Duplicates view marking behavior - `Space` and `d` now work intuitively on both headers and individual files
- **Layout Toggle Sync** - Switching between Tree and Miller views preserves exact selection:
  - Selecting a file in tree and pressing `v` now shows that same file selected in Miller
  - For nested items, view_root adjusts automatically so the selected item is visible
- **Rescan Current Directory** - `R` (refresh) now scans the current directory, not the original startup path
  - Navigate anywhere, press `R` to scan that location
  - Parent navigation uses quick_list (no auto-scan)

## [0.2.0] - 2025-12-13

### Added

- **Miller Columns Layout** - Ranger-style three-pane view (Parent | Current | Preview), toggle with `v` or `:layout miller`
- **File Operations** - Full clipboard support with vim-style keybindings:
  - `y` - Yank (copy) to clipboard
  - `x` - Cut to clipboard
  - `p` - Paste from clipboard
  - `r` - Rename file/directory
  - `a` - Create new file
  - `A` - Create new directory
  - `T` - Take (mkdir + cd into new directory)
- **Conflict Resolution** - Interactive handling for file conflicts during copy/move operations
- **Cross-Platform Releases** - GitHub Actions workflow for automated releases:
  - Linux x86_64 and ARM64
  - macOS Intel and Apple Silicon (with optional code signing/notarization)
  - Windows x86_64
- **CI Pipeline** - Automated build and test on push/PR to main

### Changed

- Improved navigation with history preservation across drill-down operations
- Enhanced details panel with more file metadata

## [0.1.2] - 2025-12-09

### Changed

- Renamed binary from `gf` to `gravityfile` (with `grav` alias) to avoid conflict with git-fetch

## [0.1.1] - 2025-12-09

### Added

- **Interactive TUI** - Terminal interface with vim-style navigation (`j`/`k`, `h`/`l`, `g`/`G`)
- **Parallel Scanning** - Fast directory traversal using `jwalk` for efficient multi-threaded scanning
- **Duplicate Detection** - Three-phase algorithm using BLAKE3 hashing:
  - Phase 1: Group files by size
  - Phase 2: Partial hash (first + last 4KB) for quick filtering
  - Phase 3: Full hash for candidate verification
- **Age Analysis** - Identify stale directories and analyze file age distribution
- **Drill-Down Navigation** - Explore directories without rescanning; maintains expansion state
- **Command Palette** - Vim-style `:` commands (`:cd`, `:root`, `:theme`, `:help`, `:q`)
- **Multiple Themes** - Dark and light theme support with semantic color palette
- **Export Support** - Export scan results to JSON format
- **Library-First Design** - Modular crate structure for use as a library:
  - `gravityfile-core` - Core types (FileNode, FileTree)
  - `gravityfile-scan` - File system scanning engine
  - `gravityfile-analyze` - Analysis algorithms (duplicates, age)
  - `gravityfile-tui` - Terminal user interface

### CLI Commands

- `gravityfile [PATH]` - Launch interactive TUI (default)
- `gravityfile scan [PATH]` - Quick disk usage summary with tree output
- `gravityfile duplicates [PATH]` - Find duplicate files
- `gravityfile age [PATH]` - Analyze file ages
- `gravityfile export [PATH]` - Export scan results to JSON

[Unreleased]: https://github.com/epistates/gravityfile/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/epistates/gravityfile/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/epistates/gravityfile/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/epistates/gravityfile/compare/v0.4.2...v0.5.0
[0.4.2]: https://github.com/epistates/gravityfile/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/epistates/gravityfile/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/epistates/gravityfile/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/epistates/gravityfile/releases/tag/v0.3.0
[0.2.6]: https://github.com/epistates/gravityfile/releases/tag/v0.2.6
[0.2.5]: https://github.com/epistates/gravityfile/releases/tag/v0.2.5
[0.2.4]: https://github.com/epistates/gravityfile/releases/tag/v0.2.4
[0.2.2]: https://github.com/epistates/gravityfile/releases/tag/v0.2.2
[0.2.1]: https://github.com/epistates/gravityfile/releases/tag/v0.2.1
[0.2.0]: https://github.com/epistates/gravityfile/releases/tag/v0.2.0
[0.1.2]: https://github.com/epistates/gravityfile/releases/tag/v0.1.2
[0.1.1]: https://github.com/epistates/gravityfile/releases/tag/v0.1.1
[0.1.0]: https://github.com/epistates/gravityfile/releases/tag/v0.1.0
