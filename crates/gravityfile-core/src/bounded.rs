//! Reading a tree from a document that may be hostile: node by node, with a
//! count kept as it goes, so a small compressed file that expands into
//! billions of entries stops at the limit instead of exhausting memory.
//!
//! The result is the same as deserializing a [`FileTree`] directly; only the
//! counting differs.

use std::cell::Cell;
use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::config::ScanConfig;
use crate::error::ScanWarning;
use crate::node::{FileNode, GitStatus, InodeInfo, NodeKind, StoredFileNode, Timestamps};
use crate::tree::{FileTree, TreeStats};

/// How many nodes a document may hold, and how many it has held so far.
#[derive(Debug)]
pub struct NodeBudget {
    limit: u64,
    seen: Cell<u64>,
}

impl NodeBudget {
    /// A budget of `limit` nodes, counting the root.
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            seen: Cell::new(0),
        }
    }

    /// Nodes read so far, including the one that went over the limit.
    pub fn seen(&self) -> u64 {
        self.seen.get()
    }

    /// Whether the document held more nodes than the limit.
    pub fn exceeded(&self) -> bool {
        self.seen.get() > self.limit
    }

    /// The limit.
    pub fn limit(&self) -> u64 {
        self.limit
    }

    fn take(&self) -> bool {
        self.seen.set(self.seen.get().saturating_add(1));
        !self.exceeded()
    }
}

impl FileTree {
    /// Deserialize a tree like [`Deserialize`] does, counting its nodes
    /// against `budget` as they are read and failing once there are too many.
    /// Check [`NodeBudget::exceeded`] to tell that failure from a malformed
    /// document.
    pub fn deserialize_with_budget<'de, D: Deserializer<'de>>(
        deserializer: D,
        budget: &NodeBudget,
    ) -> Result<Self, D::Error> {
        TreeSeed(budget).deserialize(deserializer)
    }
}

const TREE_FIELDS: &[&str] = &[
    "root",
    "root_path",
    "scanned_at",
    "scan_duration",
    "config",
    "stats",
    "warnings",
];

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum TreeField {
    Root,
    RootPath,
    ScannedAt,
    ScanDuration,
    Config,
    Stats,
    Warnings,
    #[serde(other)]
    Unknown,
}

struct TreeSeed<'a>(&'a NodeBudget);

impl<'de> DeserializeSeed<'de> for TreeSeed<'_> {
    type Value = FileTree;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<FileTree, D::Error> {
        deserializer.deserialize_struct("FileTree", TREE_FIELDS, self)
    }
}

#[derive(Deserialize)]
struct RootPath(#[serde(deserialize_with = "crate::path_serde::deserialize")] PathBuf);

fn put<T, E: de::Error>(slot: &mut Option<T>, field: &'static str, value: T) -> Result<(), E> {
    if slot.replace(value).is_some() {
        return Err(E::duplicate_field(field));
    }
    Ok(())
}

fn need<T, E: de::Error>(slot: Option<T>, field: &'static str) -> Result<T, E> {
    slot.ok_or_else(|| E::missing_field(field))
}

impl<'de> Visitor<'de> for TreeSeed<'_> {
    type Value = FileTree;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a file tree")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<FileTree, A::Error> {
        let mut root: Option<FileNode> = None;
        let mut root_path: Option<PathBuf> = None;
        let mut scanned_at: Option<SystemTime> = None;
        let mut scan_duration: Option<Duration> = None;
        let mut config: Option<ScanConfig> = None;
        let mut stats: Option<TreeStats> = None;
        let mut warnings: Option<Vec<ScanWarning>> = None;
        while let Some(field) = map.next_key::<TreeField>()? {
            match field {
                TreeField::Root => put(&mut root, "root", map.next_value_seed(NodeSeed(self.0))?)?,
                TreeField::RootPath => {
                    put(&mut root_path, "root_path", map.next_value::<RootPath>()?.0)?
                }
                TreeField::ScannedAt => put(
                    &mut scanned_at,
                    "scanned_at",
                    map.next_value::<crate::time_serde::SignedOwned>()?.0,
                )?,
                TreeField::ScanDuration => {
                    put(&mut scan_duration, "scan_duration", map.next_value()?)?
                }
                TreeField::Config => put(&mut config, "config", map.next_value()?)?,
                TreeField::Stats => put(&mut stats, "stats", map.next_value()?)?,
                TreeField::Warnings => put(&mut warnings, "warnings", map.next_value()?)?,
                TreeField::Unknown => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(FileTree {
            root: need(root, "root")?,
            root_path: need(root_path, "root_path")?,
            scanned_at: need(scanned_at, "scanned_at")?,
            scan_duration: need(scan_duration, "scan_duration")?,
            config: need(config, "config")?,
            stats: need(stats, "stats")?,
            warnings: need(warnings, "warnings")?,
        })
    }
}

const NODE_FIELDS: &[&str] = &[
    "name",
    "native_name",
    "kind",
    "size",
    "len",
    "blocks",
    "timestamps",
    "inode",
    "nlink",
    "git_status",
    "children",
];

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum NodeField {
    Name,
    NativeName,
    Kind,
    Size,
    Len,
    Blocks,
    Timestamps,
    Inode,
    Nlink,
    GitStatus,
    Children,
    #[serde(other)]
    Unknown,
}

struct NodeSeed<'a>(&'a NodeBudget);

impl<'de> DeserializeSeed<'de> for NodeSeed<'_> {
    type Value = FileNode;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<FileNode, D::Error> {
        deserializer.deserialize_struct("FileNode", NODE_FIELDS, self)
    }
}

impl<'de> Visitor<'de> for NodeSeed<'_> {
    type Value = FileNode;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a file node")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<FileNode, A::Error> {
        // Counted before its entries are read, so a deep or wide document
        // stops here rather than after it has been built.
        if !self.0.take() {
            return Err(de::Error::custom(format_args!(
                "more than {} entries",
                self.0.limit()
            )));
        }
        let mut name = None;
        let mut native_name: Option<Option<Box<std::ffi::OsString>>> = None;
        let mut kind: Option<NodeKind> = None;
        let mut size = None;
        let mut len: Option<Option<u64>> = None;
        let mut blocks = None;
        let mut timestamps: Option<Timestamps> = None;
        let mut inode: Option<Option<InodeInfo>> = None;
        let mut nlink: Option<u32> = None;
        let mut git_status: Option<Option<GitStatus>> = None;
        let mut children: Option<Vec<FileNode>> = None;
        while let Some(field) = map.next_key::<NodeField>()? {
            match field {
                NodeField::Name => put(&mut name, "name", map.next_value()?)?,
                NodeField::NativeName => put(&mut native_name, "native_name", map.next_value()?)?,
                NodeField::Kind => put(&mut kind, "kind", map.next_value()?)?,
                NodeField::Size => put(&mut size, "size", map.next_value()?)?,
                NodeField::Len => put(&mut len, "len", map.next_value()?)?,
                NodeField::Blocks => put(&mut blocks, "blocks", map.next_value()?)?,
                NodeField::Timestamps => put(&mut timestamps, "timestamps", map.next_value()?)?,
                NodeField::Inode => put(&mut inode, "inode", map.next_value()?)?,
                NodeField::Nlink => put(&mut nlink, "nlink", map.next_value()?)?,
                NodeField::GitStatus => put(&mut git_status, "git_status", map.next_value()?)?,
                NodeField::Children => put(
                    &mut children,
                    "children",
                    map.next_value_seed(ChildrenSeed(self.0))?,
                )?,
                NodeField::Unknown => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(StoredFileNode {
            name: need(name, "name")?,
            native_name: native_name.flatten(),
            kind: need(kind, "kind")?,
            size: need(size, "size")?,
            len: len.flatten(),
            blocks: need(blocks, "blocks")?,
            timestamps: need(timestamps, "timestamps")?,
            inode: inode.flatten(),
            nlink: nlink.unwrap_or(0),
            git_status: git_status.flatten(),
            children: need(children, "children")?,
        }
        .into())
    }
}

struct ChildrenSeed<'a>(&'a NodeBudget);

impl<'de> DeserializeSeed<'de> for ChildrenSeed<'_> {
    type Value = Vec<FileNode>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for ChildrenSeed<'_> {
    type Value = Vec<FileNode>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a list of file nodes")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut children = Vec::new();
        while let Some(child) = seq.next_element_seed(NodeSeed(self.0))? {
            children.push(child);
        }
        Ok(children)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree_json(files: usize) -> String {
        let time = r#"{"modified":{"secs_since_epoch":5,"nanos_since_epoch":0}}"#;
        let node = |name: &str, kind: &str, children: &str| {
            format!(
                r#"{{"name":"{name}","kind":{kind},"size":10,"len":10,"blocks":1,"timestamps":{time},"inode":null,"git_status":null,"children":[{children}]}}"#
            )
        };
        let children: Vec<String> = (0..files)
            .map(|n| node(&format!("f{n}"), r#"{"File":{"executable":false}}"#, ""))
            .collect();
        let root = node(
            "r",
            r#"{"Directory":{"file_count":0,"dir_count":0}}"#,
            &children.join(","),
        );
        let config = serde_json::to_string(&ScanConfig::new("/r")).unwrap();
        let stats = serde_json::to_string(&TreeStats::new()).unwrap();
        format!(
            r#"{{"root":{root},"root_path":"/r","scanned_at":{{"secs_since_epoch":7,"nanos_since_epoch":0}},"scan_duration":{{"secs":0,"nanos":0}},"config":{config},"stats":{stats},"warnings":[]}}"#
        )
    }

    fn read(json: &str, limit: u64) -> (Result<FileTree, serde_json::Error>, NodeBudget) {
        let budget = NodeBudget::new(limit);
        let mut deserializer = serde_json::Deserializer::from_str(json);
        let result = FileTree::deserialize_with_budget(&mut deserializer, &budget);
        (result, budget)
    }

    #[test]
    fn a_tree_reads_the_same_as_without_a_budget() {
        let json = tree_json(3);
        let (counted, budget) = read(&json, 4);
        let counted = counted.unwrap();
        let plain: FileTree = serde_json::from_str(&json).unwrap();
        assert_eq!(budget.seen(), 4);
        assert!(!budget.exceeded());
        assert_eq!(
            serde_json::to_value(&counted).unwrap(),
            serde_json::to_value(&plain).unwrap()
        );
    }

    #[test]
    fn a_tree_over_the_budget_stops_early() {
        let json = tree_json(1_000);
        let (result, budget) = read(&json, 10);
        assert!(result.is_err());
        assert!(budget.exceeded());
        assert_eq!(
            budget.seen(),
            11,
            "it stopped at the first node past the limit"
        );
        // A malformed document is not mistaken for one over the limit.
        let (result, budget) = read(&json.replace("\"size\":10,", ""), 1_000_000);
        assert!(result.is_err());
        assert!(!budget.exceeded());
    }

    #[test]
    fn link_counts_survive_a_bounded_read_and_old_documents_read_as_unrecorded() {
        let mut root = FileNode::new_directory("r", Timestamps::unknown());
        let mut linked = FileNode::new_file("l", 1, 1, Timestamps::unknown(), false);
        linked.nlink = 4;
        root.children.push(linked);
        root.children
            .push(FileNode::new_file("s", 1, 1, Timestamps::unknown(), false));
        let tree = FileTree::new(
            root,
            "/r".into(),
            ScanConfig::new("/r"),
            TreeStats::new(),
            std::time::Duration::ZERO,
            Vec::new(),
        );
        let json = serde_json::to_string(&tree).unwrap();
        assert_eq!(json.matches("nlink").count(), 1, "only the linked file");
        let (read_back, _) = read(&json, 10);
        let read_back = read_back.unwrap();
        let counts: Vec<u32> = read_back.root.children.iter().map(|n| n.nlink).collect();
        assert_eq!(counts.iter().copied().max(), Some(4));
        assert_eq!(counts.iter().filter(|&&n| n == 0).count(), 1);
        // A document from before the field existed has none.
        let old = json.replace(r#""nlink":4,"#, "");
        assert_ne!(old, json);
        let (old, _) = read(&old, 10);
        assert!(old.unwrap().root.children.iter().all(|n| n.nlink == 0));
    }
}
