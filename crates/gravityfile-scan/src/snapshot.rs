//! Reading saved scans: snapshots written by `grav export` and dumps written by
//! `ncdu -o` (or `gdu -o`), either of them optionally zstd-compressed.

use std::cell::Cell;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use gravityfile_core::{FileNode, FileTree, NodeBudget};
use serde::Deserialize;
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, Visitor};

/// Newest snapshot schema this reader understands.
pub const SCHEMA_VERSION: u32 = 2;

/// First bytes of a zstd frame.
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

/// How to measure an imported tree.
#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    /// Measure apparent lengths instead of allocated blocks.
    pub apparent: bool,
    /// Count every hard link to a file, not only the first.
    pub count_hard_links: bool,
    /// Fail if the snapshot has more than this many entries below the root.
    pub max_entries: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error("cannot read snapshot {}: {source}", gravityfile_core::escape_filename(path.as_os_str()))]
    Open { path: PathBuf, source: io::Error },

    #[error(transparent)]
    Io(#[from] io::Error),

    #[error("not an ncdu dump: {message} (at byte {offset})")]
    Syntax { offset: u64, message: String },

    #[error("not a gravityfile snapshot: {0}")]
    Json(#[from] serde_json::Error),

    #[error("unsupported snapshot: {0}")]
    Unsupported(String),

    #[error("damaged snapshot: {0}")]
    Damaged(String),

    #[error("snapshot has more than {limit} entries")]
    EntryLimitExceeded { limit: u64 },
}

/// Which format a saved scan is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// `grav export`
    Gravityfile,
    /// `ncdu -o`
    Ncdu,
}

/// Read the saved scan at `path`, measured as `options` asks.
///
/// A snapshot is not trusted to be what it claims: it is read under limits on
/// the entries it may hold (`options.max_entries`, by default
/// [`DEFAULT_MAX_ENTRIES`]) and, when compressed, on the bytes it may expand
/// to (see [`max_decompressed_bytes`]), so a small hostile file cannot
/// exhaust memory.
pub fn read(path: &Path, options: &ImportOptions) -> Result<FileTree, SnapshotError> {
    let open = |source| SnapshotError::Open {
        path: path.to_path_buf(),
        source,
    };
    let file = std::fs::File::open(path).map_err(open)?;
    read_from(BufReader::with_capacity(256 * 1024, file), options)
}

/// Entries a snapshot may hold below its root when `ImportOptions::max_entries`
/// is `None`. About 8 GiB of tree; raise it with `max_entries` for a bigger one.
pub const DEFAULT_MAX_ENTRIES: u64 = 50_000_000;

/// Decompressed bytes allowed per allowed entry, and slack for the rest.
const DECOMPRESSED_BYTES_PER_ENTRY: u64 = 2048;
const DECOMPRESSED_SLACK: u64 = 16 << 20;

/// How many bytes a compressed snapshot may expand to under `options`: 2 KiB
/// per allowed entry plus 16 MiB. A real dump uses a fraction of that; a bomb
/// of whitespace or endless nesting does not get further.
pub fn max_decompressed_bytes(options: &ImportOptions) -> u64 {
    options
        .max_entries
        .unwrap_or(DEFAULT_MAX_ENTRIES)
        .saturating_mul(DECOMPRESSED_BYTES_PER_ENTRY)
        .saturating_add(DECOMPRESSED_SLACK)
}

/// Bytes looked at to tell formats apart. Reading them takes as many reads as
/// it takes, so a pipe that delivers a few bytes at a time is detected like a
/// file.
const HEAD: u64 = 256;

/// `input` again from its start, after the bytes taken off it.
type Rewound<R> = io::Chain<io::Cursor<Vec<u8>>, R>;

/// The first bytes of `input`, and `input` again from its start.
fn with_head<R: BufRead>(mut input: R) -> io::Result<(Vec<u8>, Rewound<R>)> {
    let mut head = Vec::with_capacity(HEAD as usize);
    (&mut input).take(HEAD).read_to_end(&mut head)?;
    Ok((head.clone(), io::Cursor::new(head).chain(input)))
}

/// Read a saved scan from `input`, decompressing it if it is zstd.
/// See [`read`] for the limits it is read under.
pub fn read_from(input: impl BufRead, options: &ImportOptions) -> Result<FileTree, SnapshotError> {
    let (head, input) = with_head(input)?;
    if head.starts_with(&ZSTD_MAGIC) {
        let decoder = zstd::stream::read::Decoder::with_buffer(input)?;
        let limited = LimitedRead {
            inner: decoder,
            remaining: max_decompressed_bytes(options),
            limit: max_decompressed_bytes(options),
        };
        return read_plain(BufReader::with_capacity(256 * 1024, limited), options);
    }
    read_plain(input, options)
}

/// A reader that fails instead of delivering more than a set number of bytes.
struct LimitedRead<R> {
    inner: R,
    remaining: u64,
    limit: u64,
}

impl<R: io::Read> io::Read for LimitedRead<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // One byte past the allowance, to tell the end from more.
        let allowed = usize::try_from(self.remaining.saturating_add(1)).unwrap_or(usize::MAX);
        let length = buffer.len().min(allowed);
        let count = self.inner.read(&mut buffer[..length])?;
        if count as u64 > self.remaining {
            return Err(io::Error::other(format!(
                "the snapshot expands to more than {} bytes",
                self.limit
            )));
        }
        self.remaining -= count as u64;
        Ok(count)
    }
}

fn read_plain(input: impl BufRead, options: &ImportOptions) -> Result<FileTree, SnapshotError> {
    let (head, input) = with_head(input)?;
    let entries = options.max_entries.unwrap_or(DEFAULT_MAX_ENTRIES);
    match detect(&head)? {
        Format::Ncdu => crate::ncdu::read(
            input,
            &ImportOptions {
                max_entries: Some(entries),
                ..options.clone()
            },
        ),
        Format::Gravityfile => {
            let mut tree = read_gravityfile(input, &head, entries)?;
            check_structure(&tree.root)?;
            // Totals are derived from the entries, as for an ncdu dump, never
            // taken on trust: an edited or damaged file could claim anything.
            // The exception is a tree cut off at `max_depth`, where the
            // directories at the cut-off keep what the scan counted in them.
            tree.root
                .update_counts_with_retained_depth(tree.config.max_depth);
            // A tree cut off at `max_depth` cannot be measured another way:
            // what is below the cut-off is known only in the measure it was
            // scanned in.
            if tree.is_truncated()
                && (tree.config.apparent_size != options.apparent
                    || tree.config.count_hard_links != options.count_hard_links)
            {
                return Err(SnapshotError::Unsupported(format!(
                    "this snapshot keeps only {} levels of a {} measure; its sizes below that cannot be re-measured as {}",
                    tree.config.max_depth.unwrap_or(0),
                    measure(tree.config.apparent_size, tree.config.count_hard_links),
                    measure(options.apparent, options.count_hard_links),
                )));
            }
            tree.remeasure(options.apparent, options.count_hard_links);
            Ok(tree)
        }
    }
}

fn measure(apparent: bool, count_hard_links: bool) -> String {
    format!(
        "{}{}",
        if apparent {
            "apparent-size"
        } else {
            "disk-usage"
        },
        if count_hard_links {
            ", every hard link counted"
        } else {
            ""
        }
    )
}

/// Why `name` cannot be the name of an entry inside a directory: it is not
/// one path component, so joining it to the directory's path could replace
/// that path (`/etc`), climb out of it (`..`) or add a level that popping one
/// component does not remove (`a/b`).
pub(crate) fn check_component(name: &[u8]) -> Result<(), String> {
    let separator = |byte: &u8| *byte == b'/' || (cfg!(windows) && *byte == b'\\');
    if name.is_empty()
        || name == b"."
        || name == b".."
        || name.iter().any(separator)
        || name.contains(&0)
    {
        Err(format!(
            "entry name {:?} is not a single path component",
            String::from_utf8_lossy(name)
        ))
    } else {
        Ok(())
    }
}

/// Only directories have entries, and every entry is named by one path
/// component. Walks without recursion, as trees can be as deep as the
/// filesystem.
fn check_structure(root: &FileNode) -> Result<(), SnapshotError> {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if !node.is_dir() && !node.children.is_empty() {
            return Err(SnapshotError::Damaged(format!(
                "{} is not a directory but has entries",
                node.display_name()
            )));
        }
        for child in &node.children {
            check_component(child.file_name().as_encoded_bytes())
                .map_err(SnapshotError::Damaged)?;
        }
        pending.extend(&node.children);
    }
    Ok(())
}

/// Tell the formats apart by their first significant byte.
fn detect(head: &[u8]) -> Result<Format, SnapshotError> {
    let Some(&first) = head.iter().find(|byte| !byte.is_ascii_whitespace()) else {
        return Err(SnapshotError::Unsupported(if head.is_empty() {
            "the file is empty".into()
        } else {
            "the file has no content".into()
        }));
    };
    match first {
        b'[' => Ok(Format::Ncdu),
        b'{' => Ok(Format::Gravityfile),
        _ => Err(SnapshotError::Unsupported(
            "expected a grav export or an ncdu dump".into(),
        )),
    }
}

/// A `grav export` document: the versioned envelope, or the bare tree that
/// `grav export` wrote before schema 2. The two are told apart by their first
/// key so the document streams straight into the tree without being buffered.
///
/// The envelope's `schema_version` and `kind` are checked as soon as they are
/// read, before `data`, so a document from a newer grav or a report of another
/// kind is named as such rather than failing to parse as a scan.
fn read_gravityfile(
    input: impl BufRead,
    head: &[u8],
    max_entries: u64,
) -> Result<FileTree, SnapshotError> {
    let bare = first_key(head).as_deref() == Some(b"root".as_slice());
    // The root counts as an entry for the budget, not for the limit.
    let budget = NodeBudget::new(max_entries.saturating_add(1));
    let verdict = Cell::new(None);
    let mut json = serde_json::Deserializer::from_reader(input);
    json.disable_recursion_limit();
    // Trees are as deep as the filesystem; grow the stack instead of
    // overflowing it.
    let deserializer = serde_stacker::Deserializer::new(&mut json);
    let outcome = if bare {
        FileTree::deserialize_with_budget(deserializer, &budget)
    } else {
        Envelope {
            budget: &budget,
            verdict: &verdict,
        }
        .deserialize(deserializer)
    };
    let tree = match outcome {
        Ok(tree) => tree,
        Err(error) => {
            return Err(if let Some(problem) = verdict.take() {
                problem
            } else if budget.exceeded() {
                SnapshotError::EntryLimitExceeded { limit: max_entries }
            } else if error.is_io() {
                // The reader failed: a truncated or oversized compressed
                // stream, say, not a document in the wrong shape.
                SnapshotError::Io(error.into())
            } else {
                SnapshotError::Json(error)
            });
        }
    };
    json.end().map_err(|error| {
        if error.is_io() {
            SnapshotError::Io(error.into())
        } else {
            SnapshotError::Json(error)
        }
    })?;
    Ok(tree)
}

const ENVELOPE_FIELDS: &[&str] = &["schema_version", "kind", "data"];

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum EnvelopeField {
    SchemaVersion,
    Kind,
    Data,
    #[serde(other)]
    Other,
}

/// The `data` of an envelope, read under the budget.
struct Data<'a>(&'a NodeBudget);

impl<'de> DeserializeSeed<'de> for Data<'_> {
    type Value = FileTree;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<FileTree, D::Error> {
        FileTree::deserialize_with_budget(deserializer, self.0)
    }
}

/// Reads an envelope. A problem with the document itself (as opposed to its
/// syntax) is left in `verdict` for the caller, which has the error type.
struct Envelope<'a> {
    budget: &'a NodeBudget,
    verdict: &'a Cell<Option<SnapshotError>>,
}

impl Envelope<'_> {
    fn check(&self, schema_version: Option<u32>, kind: Option<&str>) -> Result<(), SnapshotError> {
        if let Some(version) = schema_version
            && version > SCHEMA_VERSION
        {
            return Err(SnapshotError::Unsupported(format!(
                "schema version {version} is newer than this grav understands ({SCHEMA_VERSION})"
            )));
        }
        if let Some(kind) = kind
            && kind != "scan"
        {
            return Err(SnapshotError::Unsupported(format!(
                "a {kind:?} report, not a scan; save one with `grav export`"
            )));
        }
        Ok(())
    }

    fn reject<E: de::Error>(&self, problem: SnapshotError) -> E {
        let message = problem.to_string();
        self.verdict.set(Some(problem));
        E::custom(message)
    }
}

impl<'de> DeserializeSeed<'de> for Envelope<'_> {
    type Value = FileTree;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<FileTree, D::Error> {
        deserializer.deserialize_struct("Envelope", ENVELOPE_FIELDS, self)
    }
}

impl<'de> Visitor<'de> for Envelope<'_> {
    type Value = FileTree;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a grav export")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<FileTree, A::Error> {
        let mut schema_version: Option<u32> = None;
        let mut kind: Option<String> = None;
        let mut data = None;
        while let Some(field) = map.next_key::<EnvelopeField>()? {
            match field {
                EnvelopeField::SchemaVersion => schema_version = Some(map.next_value()?),
                EnvelopeField::Kind => kind = Some(map.next_value()?),
                EnvelopeField::Data => {
                    // With the header already read (as `grav export` writes it)
                    // a future version or another report is turned away before
                    // its data is touched; the data of either need not look
                    // like a scan.
                    if let Err(problem) = self.check(schema_version, kind.as_deref()) {
                        return Err(self.reject(problem));
                    }
                    data = Some(map.next_value_seed(Data(self.budget))?);
                }
                EnvelopeField::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        let missing = |what: &str| {
            self.reject::<A::Error>(SnapshotError::Unsupported(format!(
                "not a grav export: the document has no {what}"
            )))
        };
        let Some(schema_version) = schema_version else {
            return Err(missing("schema_version"));
        };
        let Some(kind) = kind else {
            return Err(missing("kind"));
        };
        // Whatever came first, the header must be good.
        if let Err(problem) = self.check(Some(schema_version), Some(&kind)) {
            return Err(self.reject(problem));
        }
        data.ok_or_else(|| missing("data"))
    }
}

/// The first key of the object at the start of `head`, if it is visible
/// and has no escapes.
fn first_key(head: &[u8]) -> Option<Vec<u8>> {
    let rest = head
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .and_then(|start| head[start..].strip_prefix(b"{"))?;
    let start = rest.iter().position(|byte| !byte.is_ascii_whitespace())?;
    let rest = rest[start..].strip_prefix(b"\"")?;
    rest.iter()
        .position(|&byte| byte == b'"' || byte == b'\\')
        .filter(|&end| rest[end] == b'"')
        .map(|end| rest[..end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gravityfile_core::{FileNode, ScanConfig, Timestamps, TreeStats};

    fn tree() -> FileTree {
        let mut root =
            FileNode::new_directory("r", Timestamps::with_modified(std::time::UNIX_EPOCH));
        root.children.push(FileNode::new_file(
            "f",
            1000,
            8,
            Timestamps::with_modified(std::time::UNIX_EPOCH),
            false,
        ));
        root.update_counts();
        let mut tree = FileTree::new(
            root,
            PathBuf::from("/r"),
            ScanConfig::new("/r"),
            TreeStats::new(),
            std::time::Duration::ZERO,
            Vec::new(),
        );
        tree.remeasure(false, false);
        tree
    }

    fn envelope(tree: &FileTree) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 2,
            "kind": "scan",
            "root": "/r",
            "data": tree,
        }))
        .unwrap()
    }

    #[test]
    fn reads_envelopes_bare_trees_and_ncdu_dumps_alike() {
        let tree = tree();
        let mut dump = Vec::new();
        crate::ncdu::write(&tree, &mut dump).unwrap();
        for document in [envelope(&tree), serde_json::to_vec(&tree).unwrap(), dump] {
            let read = read_from(document.as_slice(), &ImportOptions::default()).unwrap();
            assert_eq!(read.root.size, 4096);
            assert_eq!(read.stats.total_files, 1);
        }
    }

    #[test]
    fn compressed_snapshots_are_detected() {
        let compressed = zstd::encode_all(envelope(&tree()).as_slice(), 3).unwrap();
        let read = read_from(compressed.as_slice(), &ImportOptions::default()).unwrap();
        assert_eq!(read.root.size, 4096);
    }

    #[test]
    fn imports_can_switch_the_measure() {
        let options = ImportOptions {
            apparent: true,
            ..ImportOptions::default()
        };
        let read = read_from(envelope(&tree()).as_slice(), &options).unwrap();
        assert_eq!(read.root.size, 1000);
        assert!(read.config.apparent_size);
    }

    #[test]
    fn totals_come_from_the_entries_not_the_file() {
        let mut edited = tree();
        edited.root.size = 1 << 40;
        edited.stats.total_files = 1_000_000;
        let read = read_from(envelope(&edited).as_slice(), &ImportOptions::default()).unwrap();
        assert_eq!(read.root.size, 4096);
        assert_eq!(read.stats.total_files, 1);
        // The entry limit sees the real count, not the claimed one.
        let limited = ImportOptions {
            max_entries: Some(1),
            ..ImportOptions::default()
        };
        assert!(read_from(envelope(&edited).as_slice(), &limited).is_ok());
    }

    /// Found by fuzzing: such a tree read differently after a trip through
    /// an ncdu dump.
    #[test]
    fn a_file_with_entries_is_damage() {
        let mut damaged = tree();
        let stray = damaged.root.children[0].clone();
        damaged.root.children[0].children.push(stray);
        let error = read_from(envelope(&damaged).as_slice(), &ImportOptions::default());
        assert!(
            matches!(&error, Err(SnapshotError::Damaged(message)) if message.contains('f')),
            "{error:?}"
        );
    }

    #[test]
    fn deep_snapshots_load_without_overflowing_the_stack() {
        let mut node =
            FileNode::new_directory("d", Timestamps::with_modified(std::time::UNIX_EPOCH));
        for _ in 0..5000 {
            let mut parent =
                FileNode::new_directory("d", Timestamps::with_modified(std::time::UNIX_EPOCH));
            parent.children.push(node);
            node = parent;
        }
        let mut deep = tree();
        deep.root = node;
        let mut bytes = Vec::new();
        {
            // Serialize on a large stack: serde's writer is recursive.
            let deep = &deep;
            std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .stack_size(256 * 1024 * 1024)
                    .spawn_scoped(scope, || bytes = envelope(deep))
                    .unwrap();
            });
        }
        let read = read_from(bytes.as_slice(), &ImportOptions::default()).unwrap();
        let mut depth = 0;
        let mut node = &read.root;
        while let Some(child) = node.children.first() {
            depth += 1;
            node = child;
        }
        assert_eq!(depth, 5000);
    }

    #[test]
    fn rejects_other_reports_and_future_versions() {
        for document in [
            r#"{"schema_version":2,"kind":"age","data":{}}"#,
            r#"{"schema_version":99,"kind":"scan","data":{}}"#,
            "",
            "garbage",
            "{}",
        ] {
            assert!(
                read_from(document.as_bytes(), &ImportOptions::default()).is_err(),
                "{document:?}"
            );
        }
    }

    fn message(document: &[u8]) -> String {
        read_from(document, &ImportOptions::default())
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn a_future_schema_or_another_report_is_named_whatever_its_data_looks_like() {
        // A real age report, which is no tree.
        let report = r#"{"schema_version":2,"kind":"age","root":"/r","data":{"buckets":[{"name":"Today","max_age":{"secs":86400,"nanos":0},"file_count":1,"total_size":5,"largest_files":[]}],"stale_directories":[],"total_files":1}}"#;
        let error = message(report.as_bytes());
        assert!(
            error.contains("\"age\" report, not a scan"),
            "unhelpful: {error}"
        );
        // A newer schema whose data has another shape entirely.
        for data in ["[1,2,3]", r#"{"tree":{"nodes":[]}}"#, "null", "7"] {
            let future = format!(r#"{{"schema_version":3,"kind":"scan","data":{data}}}"#);
            let error = message(future.as_bytes());
            assert!(
                error.contains("newer than this grav understands"),
                "{data}: {error}"
            );
        }
        // A header after the data (`grav export` writes it first) is checked
        // once the data is read, which it must then be able to be.
        let mut real = serde_json::to_value(tree()).unwrap();
        real = serde_json::json!({"data": real, "kind": "age", "schema_version": 2});
        let error = message(&serde_json::to_vec(&real).unwrap());
        assert!(error.contains("report, not a scan"), "{error}");
        // An envelope without a header is not one of ours.
        let headless = format!(r#"{{"data":{}}}"#, serde_json::to_string(&tree()).unwrap());
        assert!(message(headless.as_bytes()).contains("no schema_version"));
        // Extra fields in the header are left alone.
        let mut with_extras =
            serde_json::from_slice::<serde_json::Value>(&envelope(&tree())).unwrap();
        with_extras["tool_version"] = "9.9.9".into();
        with_extras["scope"] = serde_json::json!({"anything": [1, 2]});
        assert!(
            read_from(
                serde_json::to_vec(&with_extras).unwrap().as_slice(),
                &ImportOptions::default()
            )
            .is_ok()
        );
    }

    /// A tree of `files` files.
    fn big_tree(files: usize) -> FileTree {
        let mut big = tree();
        let template = big.root.children[0].clone();
        big.root.children = (0..files)
            .map(|n| {
                let mut file = template.clone();
                file.name = format!("f{n}").into();
                file
            })
            .collect();
        big
    }

    fn big_envelope(files: usize) -> Vec<u8> {
        envelope(&big_tree(files))
    }

    #[test]
    fn the_entry_limit_stops_the_parse_not_the_result() {
        let document = big_envelope(5_000);
        let limited = |limit| ImportOptions {
            max_entries: Some(limit),
            ..ImportOptions::default()
        };
        assert!(matches!(
            read_from(document.as_slice(), &limited(100)),
            Err(SnapshotError::EntryLimitExceeded { limit: 100 })
        ));
        assert!(read_from(document.as_slice(), &limited(5_000)).is_ok());
        assert!(matches!(
            read_from(document.as_slice(), &limited(4_999)),
            Err(SnapshotError::EntryLimitExceeded { .. })
        ));
        // A bare tree and compressed snapshots are limited the same way.
        let bare = serde_json::to_vec(&big_tree(5_000)).unwrap();
        assert!(matches!(
            read_from(bare.as_slice(), &limited(100)),
            Err(SnapshotError::EntryLimitExceeded { .. })
        ));
        let compressed = zstd::encode_all(document.as_slice(), 1).unwrap();
        assert!(matches!(
            read_from(compressed.as_slice(), &limited(100)),
            Err(SnapshotError::EntryLimitExceeded { .. })
        ));
        // By default a sane limit applies, and it is documented.
        const { assert!(DEFAULT_MAX_ENTRIES >= 10_000_000) };
        assert!(read_from(document.as_slice(), &ImportOptions::default()).is_ok());
    }

    #[test]
    fn a_small_compressed_file_cannot_expand_without_bound() {
        // Valid JSON followed by a great deal of whitespace: no entries to
        // count, only bytes.
        let mut bomb = envelope(&tree());
        bomb.resize(bomb.len() + 24 * 1024 * 1024, b' ');
        let compressed = zstd::encode_all(bomb.as_slice(), 1).unwrap();
        assert!(compressed.len() < 100 * 1024, "{} bytes", compressed.len());
        drop(bomb);
        let options = ImportOptions {
            max_entries: Some(10),
            ..ImportOptions::default()
        };
        assert_eq!(max_decompressed_bytes(&options), 10 * 2048 + (16 << 20));
        let error = read_from(compressed.as_slice(), &options).unwrap_err();
        assert!(
            error.to_string().contains("expands to more than"),
            "{error}"
        );
        // The same for an ncdu dump.
        let mut dump = br#"[1,2,{},[{"name":"/r"}]]"#.to_vec();
        dump.resize(dump.len() + 24 * 1024 * 1024, b'\n');
        let compressed = zstd::encode_all(dump.as_slice(), 1).unwrap();
        let error = read_from(compressed.as_slice(), &options).unwrap_err();
        assert!(
            error.to_string().contains("expands to more than"),
            "{error}"
        );
        // Under the allowance it reads.
        let roomy = ImportOptions::default();
        assert!(max_decompressed_bytes(&roomy) > 24 * 1024 * 1024);
        assert!(read_from(compressed.as_slice(), &roomy).is_ok());
    }

    #[test]
    fn truncated_compressed_snapshots_are_errors_not_partial_trees() {
        let whole = zstd::encode_all(big_envelope(300).as_slice(), 3).unwrap();
        assert!(read_from(whole.as_slice(), &ImportOptions::default()).is_ok());
        for cut in [
            whole.len() - 1,
            whole.len() - 4,
            whole.len() - 5,
            whole.len() / 2,
            40,
            5,
        ] {
            let result = read_from(&whole[..cut], &ImportOptions::default());
            assert!(result.is_err(), "cut at {cut} of {}: read", whole.len());
        }
        // An ncdu dump the same way.
        let mut dump = Vec::new();
        crate::ncdu::write(&tree(), &mut dump).unwrap();
        let whole = zstd::encode_all(dump.as_slice(), 3).unwrap();
        for cut in [whole.len() - 1, whole.len() - 4, whole.len() / 2] {
            assert!(
                read_from(&whole[..cut], &ImportOptions::default()).is_err(),
                "ncdu cut at {cut}"
            );
        }
    }

    /// A reader that returns one byte per read, as a slow pipe can.
    struct Trickle<'a>(&'a [u8]);

    impl io::Read for Trickle<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let Some((&first, rest)) = self.0.split_first() else {
                return Ok(0);
            };
            if buffer.is_empty() {
                return Ok(0);
            }
            buffer[0] = first;
            self.0 = rest;
            Ok(1)
        }
    }

    #[test]
    fn formats_are_detected_when_the_first_read_is_short() {
        let tree = tree();
        let mut dump = Vec::new();
        crate::ncdu::write(&tree, &mut dump).unwrap();
        let documents = [
            envelope(&tree),
            serde_json::to_vec(&tree).unwrap(),
            dump.clone(),
            zstd::encode_all(envelope(&tree).as_slice(), 3).unwrap(),
            zstd::encode_all(dump.as_slice(), 3).unwrap(),
            [b"   \n\n  ".as_slice(), &envelope(&tree)].concat(),
        ];
        for document in &documents {
            let input = BufReader::with_capacity(1, Trickle(document));
            let read = read_from(input, &ImportOptions::default()).unwrap();
            assert_eq!(read.stats.total_files, 1);
        }
        let empty = read_from(
            BufReader::with_capacity(1, Trickle(b"")),
            &ImportOptions::default(),
        );
        assert!(matches!(empty, Err(SnapshotError::Unsupported(_))));
    }

    #[test]
    fn entry_names_must_be_single_path_components() {
        let named = |name: &str| {
            let mut hostile = tree();
            hostile.root.children[0].set_file_name(std::ffi::OsStr::new(name));
            hostile
        };
        for name in ["/etc", "a/b", "..", ".", "", "x\0y", "../escape", "/"] {
            let json = named(name);
            let error =
                read_from(envelope(&json).as_slice(), &ImportOptions::default()).expect_err(name);
            assert!(
                matches!(&error, SnapshotError::Damaged(message) if message.contains("path component")),
                "{name:?}: {error:?}"
            );
            // The same through an ncdu dump.
            let mut dump = Vec::new();
            crate::ncdu::write(&json, &mut dump).unwrap();
            let error = read_from(dump.as_slice(), &ImportOptions::default()).expect_err(name);
            assert!(
                matches!(&error, SnapshotError::Damaged(message) if message.contains("path component")),
                "ncdu {name:?}: {error:?}"
            );
        }
        // A deeper entry is held to the same rule, and ordinary odd names pass.
        let mut deeper = tree();
        let mut inner = deeper.root.children[0].clone();
        inner.set_file_name(std::ffi::OsStr::new("..."));
        let mut directory = FileNode::new_directory("d", Timestamps::unknown());
        directory.children.push(inner);
        deeper.root.children.push(directory);
        assert!(read_from(envelope(&deeper).as_slice(), &ImportOptions::default()).is_ok());
        deeper.root.children[1].children[0].set_file_name(std::ffi::OsStr::new("a/.."));
        assert!(read_from(envelope(&deeper).as_slice(), &ImportOptions::default()).is_err());
        // The root is a whole path in an ncdu dump and may hold separators.
        let dump = br#"[1,2,{},[{"name":"/a/b"},{"name":"ok","asize":1}]]"#;
        let tree = read_from(dump.as_slice(), &ImportOptions::default()).unwrap();
        assert_eq!(tree.root_path, PathBuf::from("/a/b"));
        assert_eq!(tree.root.name, "b");
    }

    /// A scan limited to one level, as a snapshot: below it, only totals.
    fn depth_limited(apparent: bool) -> FileTree {
        let time =
            Timestamps::with_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(9));
        let mut deep = FileNode::new_directory("deep", time);
        deep.kind = gravityfile_core::NodeKind::Directory {
            file_count: 40,
            dir_count: 3,
        };
        deep.blocks = 1;
        deep.len = 64;
        deep.size = if apparent { 64 + 9_000 } else { 512 + 20_480 };
        let mut root = FileNode::new_directory("r", time);
        root.blocks = 1;
        root.len = 64;
        root.children = vec![deep];
        root.size = if apparent {
            64 * 2 + 9_000
        } else {
            512 * 2 + 20_480
        };
        root.update_counts_with_retained_depth(Some(1));
        let mut config = ScanConfig::new("/r");
        config.max_depth = Some(1);
        config.apparent_size = apparent;
        let mut tree = FileTree::new(
            root,
            PathBuf::from("/r"),
            config,
            TreeStats::new(),
            std::time::Duration::ZERO,
            Vec::new(),
        );
        tree.recount();
        tree
    }

    #[test]
    fn a_depth_limited_snapshot_keeps_what_it_did_not_retain() {
        let tree = depth_limited(false);
        let (size, files, dirs) = (
            tree.root.size,
            tree.stats.total_files,
            tree.stats.total_dirs,
        );
        assert_eq!((files, dirs), (40, 5));
        for document in [envelope(&tree), serde_json::to_vec(&tree).unwrap()] {
            let read = read_from(document.as_slice(), &ImportOptions::default()).unwrap();
            assert_eq!(read.root.size, size, "sizes below the cut-off survive");
            assert_eq!(read.root.file_count(), 40);
            assert_eq!(read.root.dir_count(), 4);
            assert_eq!(
                (read.stats.total_files, read.stats.total_dirs),
                (files, dirs)
            );
            assert_eq!(read.root.children.len(), 1);
        }
        // Switching measure would mix measures below the cut-off: refused.
        let options = ImportOptions {
            apparent: true,
            ..ImportOptions::default()
        };
        let error = read_from(envelope(&tree).as_slice(), &options).unwrap_err();
        assert!(
            matches!(&error, SnapshotError::Unsupported(message) if message.contains("cannot be re-measured")),
            "{error:?}"
        );
        // The measure it was scanned in is fine.
        let apparent = depth_limited(true);
        assert!(read_from(envelope(&apparent).as_slice(), &options).is_ok());
    }
}
