# Reports and automation

`grav scan` (including `--top` and `--by-type`), `duplicates`, `age`, `diff`
and `history` print text by default and JSON with `-f json`. `grav export`
always writes JSON. Every JSON document has the same envelope, so a consumer can
tell what it is looking at before reading the data.

## Envelope

```json
{
  "schema_version": 2,
  "tool_version": "x.y.z",
  "kind": "scan",
  "root": "/data",
  "scope": { "root": "/data", "apparent_size": false, "max_entries": null, "...": "..." },
  "parameters": { "depth": 1, "limit": 20 },
  "status": {
    "state": "complete",
    "scan_warning_count": 0,
    "issue_count": 0,
    "issues": [],
    "issues_omitted": 0
  },
  "data": {}
}
```

| Field | Meaning |
|---|---|
| `schema_version` | Incremented on any incompatible change to the envelope or a `data` shape. Require the version you understand. |
| `tool_version` | The version of `grav` that wrote the report. |
| `kind` | `scan` (from `scan` and `export`), `top` (`scan --top`), `types` (`scan --by-type`), `duplicates`, `age`, `diff` or `history`. |
| `root` | The canonical directory that was scanned. For `diff`, the older side's root. |
| `scope` | The effective scan configuration: size measure, hard links, symlinks, filesystems, hidden files, excludes, entry limit. Absent from `history`, which spans several scans. |
| `parameters` | The command's own options: `depth`/`limit` for `scan` and `diff`, `count` for `top`, `limit` for `types` and `history`, the analysis configuration (plus `input`, see below) for `duplicates` and `age`, `null` for `export` and `history --all`. |
| `status` | Whether the results cover everything in scope. See [Completeness](#completeness). |
| `data` | The command's results, below. |

Consumers should ignore unknown fields and must not depend on key order or
whitespace. Human-readable messages are not part of the contract.

## Data

**`scan`** lists the largest entries down to `--depth`, at most `--limit` per
directory, in depth-first order:

```json
{
  "total": { "size": 2046296064, "files": 300020, "directories": 21656, "symlinks": 0 },
  "entries": [
    { "path": "node_modules", "depth": 1, "kind": "directory", "size": 1200000000,
      "files": 180000, "directories": 9000,
      "modified": { "secs_since_epoch": 1791467275, "nanos_since_epoch": 843020891 },
      "omitted": { "entries": 312, "size": 41000000 } },
    { "path": "node_modules/typescript", "depth": 2, "kind": "directory", "...": "..." }
  ],
  "omitted": { "entries": 4, "size": 422000 }
}
```

`path` is relative to the root. `kind` is `directory`, `file`, `symlink` or
`other` (FIFOs, sockets, devices). Directories carry `files` and `directories`
counts for their whole subtree; symlinks carry `target`; `git` appears with
`--git`. `omitted` summarizes children beyond the limit, on the directory whose
children were listed, or at the top level for the root.

**`export`** contains the complete tree: every node with `name`, `kind`, `size`
(aggregated, in the scan's measure), `len` and `blocks` (the entry's own length
and 512-byte blocks), `timestamps`, `inode` and `nlink` (the link count; both only
for multiply linked files, and `nlink` is left out when the count is not
recorded), `git_status` and `children`, plus `stats` and `warnings`. It is the snapshot
format; see [Snapshots](#snapshots).

**`duplicates`** contains groups of identical files (`size`, `wasted_bytes`,
`paths`), sorted by wasted space, with totals computed before `--limit`
truncation and `groups_omitted`. Files are identical by content and by
filesystem identity: hard links count once, but clones (APFS, btrfs and XFS
reflinks) have their own identity, so they are listed as duplicates even though
deleting one frees no space.

**`age`** contains the age distribution (`buckets`), `stale_directories`, and
`stale_directory_status`. Files with no recorded modification time (an ncdu dump
made without `-e`, for one) are counted in `undated_files` and `undated_size`
(both 0 when absent). They are left out of the buckets, the average and the
median, and a directory that holds one is never reported as stale.

**`top`** (`scan --top N`) has the `total` and the `files` anywhere below the
root, largest first, each with a root-relative `path` and `size`. **`types`**
(`scan --by-type`) has the `total` and `types`, one row per `extension` (`null`
for files without one) with `files` and `size`, largest first, at most `--limit`
rows.

**`diff`** has `old` and `new`, each with `root`, `scanned_at`, `snapshot`
(read from a saved snapshot rather than scanned now), `size` and `files`, then
`old_size`, `new_size`, `delta` and `entries`. Each entry has a root-relative
`path`, `depth`, `change` (`added`, `removed` or `changed`), `is_dir`, the
sizes on each side that exist, and `delta`, largest change first.

**`history`** has `scans`, the recorded scans of one directory (`at`, `apparent`,
`size`, `files`, `directories`, `top`), each with the `change` in bytes since
the previous scan measured the same way and the top-level `largest_change`.
`history --all` has a list of directories with their `scans` count, `first` and
`last` times and latest `size`.

## Sizes

Sizes are bytes. By default they are disk usage (allocated blocks), and
directories include their own allocation, so the root total matches `du -s`.
`-A` switches to apparent sizes (file lengths). A file with several hard links
counts once unless `-l` is given; with `-L`, an object reached through several
symlinks also counts once.

Byte counts are JSON integers and can exceed 2^53. Parse them with a 64-bit
integer type, not an IEEE double. Times are `{secs_since_epoch, nanos_since_epoch}`.

## Paths

Paths are JSON strings when they are valid Unicode. Other paths use a tagged
object that preserves them exactly:

```json
{"platform":"unix","bytes":[47,100,97,116,97,47,255]}
{"platform":"windows","wide":[67,58,92,55296]}
```

Handle both forms. Do not substitute a lossy display string for the native
value.

In text output, control characters, Unicode direction marks and invalid bytes
in names are shown as visible escapes (`\n`, `\u{202e}`, `\xff`), and literal
backslashes in paths are doubled, so a file name can neither inject terminal
sequences nor forge extra lines. Use JSON when the exact name matters.

## Completeness

`status.state` is one of:

- `complete`: everything in scope was read and analyzed. Excludes, `--no-hidden`
  and display limits are deliberate scope choices and do not make a report partial.
- `partial`: some entries could not be read (`scan_warning_count`) or some files
  could not be analyzed (`issue_count`, with up to 100 `issues`). Sizes and
  counts are lower bounds.
- `cancelled`: the run was interrupted.
- `unknown`: a report written before completeness was recorded.

Stale-directory recommendations are only produced when nothing could hide a
recent file: `stale_directory_status` is `evaluated`, or else
`suppressed_incomplete_scan` / `suppressed_filtered_scan`.

A partial report is printed with a warning on stderr. Check `status`, not just
the exit status, before treating an empty result as evidence.

## Exit status

| Status | Meaning |
|---|---|
| 0 | Success, including partial results without `--strict`, and a reader closing the pipe early (`grav scan \| head`). |
| 1 | The command failed. No report is promised. |
| 2 | Invalid arguments. |
| 3 | `--strict` and the results are incomplete. The report is still written. |
| 128 + signal | Interrupted: 130 for SIGINT (Ctrl-C, or Ctrl-Break on Windows), 143 for SIGTERM. A second signal exits immediately. |

With `--strict`, a reader closing the pipe early is a failure (status 1),
because the report was not fully delivered.

## Output delivery

JSON is serialized completely before any of it is written (in memory up to
1 MiB, then in a temporary file), so a serialization error or an interruption
before output begins leaves stdout empty. `export -o FILE` writes a private
temporary file beside `FILE`, syncs it, and renames it into place; the previous
file survives any failure up to that rename. A symlink at `FILE` is replaced,
not followed. On Unix the containing directory is synced afterwards; if that
fails the error says the export was published but durability is uncertain.

A new export file is readable by its owner alone (mode 0600), because file
names can be private. Replacing an existing regular file keeps that file's
permission bits (setuid, setgid and sticky bits excepted), so a shared export
stays shared; `chmod` a new file to share it.

`--max-entries N` fails the command before any output if the scan reaches more
than `N` entries below the root, and leaves an existing export untouched. It
bounds the scanner's work, not total memory.

## Snapshots

`grav export` saves a complete scan. `-f json` (the default) writes the envelope
above; `-f ncdu` writes an [ncdu dump](https://dev.yorhel.nl/ncdu/jsonfmt)
(format 1.2) that `ncdu -f` and `gdu -f` can browse. With `-o FILE.zst` the
file is zstd-compressed.

`scan`, `age`, `duplicates` and `export` accept a snapshot wherever they accept
a directory. They detect the format and compression themselves and also read
dumps made by `ncdu -o` and by grav 0.3. Because every entry keeps its own
length and blocks, `-A` and `-l` re-measure a snapshot exactly as a fresh scan
would. Options that only make sense while walking a filesystem (`-L`,
`--cross-fs`, `--no-hidden`, `-e`, `-j`, `--git`) are rejected. `duplicates`
re-reads the files the snapshot names, because a snapshot holds no contents: it
only works where those files still exist, and it describes them as they are
now, not as they were when the snapshot was taken. It says so on stderr, and
its JSON `parameters` carry `"input": "snapshot"` and `"contents": "live_files"`
(a directory scan has `"input": "directory"` and no `contents`).

Both readers stream: neither the nesting depth nor the size of a snapshot is
limited by the stack, and a 300,000-entry snapshot loads in a fraction of the
time a rescan takes. In ncdu dumps, entries ncdu marked `excluded` are skipped,
`read_error` entries become warnings, `notreg` entries (symlinks, devices and
the like) are listed as `other`, and names that are not valid UTF-8 are kept
byte for byte in both directions. Hard-linked files carry `ino`, `dev`,
`hlnkc` and `nlink` (the link count, as in ncdu 1.16 and later), which grav
reads back, so link counts survive an export and an import. Dumps that grav
writes also carry `grav_target` and `grav_broken` on symlinks and `mode` on
executable files, so a grav-to-grav round trip keeps symlinks and executable
bits. Other readers ignore these fields.

Importing is bounded, because a snapshot is untrusted input: by default a file
may hold 50 million entries and its compressed size is capped in proportion.
Entries whose names are empty, contain `/` or NUL, or are `.` or `..` are
rejected as damaged.

## Compatibility fixtures

[`tests/fixtures/reports`](../tests/fixtures/reports/README.md) holds
hand-written schema 1 documents. Tests check that they still load, that fields
dropped in schema 2 (node ids, content hashes, access and creation times) are
ignored, that unknown fields are accepted, and that malformed known fields are
rejected.
