//! File and directory node types.

use std::fmt;
use std::time::SystemTime;

use compact_str::CompactString;
use serde::{Deserialize, Serialize};

/// Git status for a file or directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum GitStatus {
    /// File/directory has been modified.
    Modified,
    /// File/directory is staged for commit.
    Staged,
    /// File/directory is not tracked by git.
    Untracked,
    /// File/directory is ignored by git.
    Ignored,
    /// File/directory has merge conflicts.
    Conflict,
    /// File/directory is clean (no changes).
    #[default]
    Clean,
}

impl GitStatus {
    /// Get a single character indicator for display.
    #[inline]
    pub fn indicator(&self) -> &'static str {
        match self {
            GitStatus::Modified => "M",
            GitStatus::Staged => "A",
            GitStatus::Untracked => "?",
            GitStatus::Ignored => "!",
            GitStatus::Conflict => "C",
            GitStatus::Clean => " ",
        }
    }

    /// Check if this status should be displayed (not clean).
    #[inline]
    pub fn is_displayable(&self) -> bool {
        !matches!(self, GitStatus::Clean)
    }
}

impl fmt::Display for GitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            GitStatus::Modified => "Modified",
            GitStatus::Staged => "Staged",
            GitStatus::Untracked => "Untracked",
            GitStatus::Ignored => "Ignored",
            GitStatus::Conflict => "Conflict",
            GitStatus::Clean => "Clean",
        })
    }
}

/// BLAKE3 content hash for duplicate detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// Create a new ContentHash from raw bytes.
    #[inline]
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Get the raw hash bytes.
    #[inline]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Get the hash as a hex string.
    pub fn to_hex(&self) -> String {
        use std::fmt::Write;
        let mut out = String::with_capacity(64);
        for byte in &self.0 {
            write!(out, "{byte:02x}").unwrap();
        }
        out
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in &self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Inode information for hardlink detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct InodeInfo {
    /// Inode number.
    pub inode: u64,
    /// Device ID.
    pub device: u64,
}

impl InodeInfo {
    /// Create new inode info.
    #[inline]
    pub fn new(inode: u64, device: u64) -> Self {
        Self { inode, device }
    }
}

/// Node timestamps retained in the tree. Access and creation times are not
/// kept per node; read them from the filesystem when a single item needs them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timestamps {
    /// Last modification time. Exactly the Unix epoch means the time is
    /// unknown (see [`Timestamps::unknown`]); times before 1970 are real.
    #[serde(with = "crate::time_serde")]
    pub modified: SystemTime,
}

impl Timestamps {
    #[inline]
    pub fn with_modified(modified: SystemTime) -> Self {
        Self { modified }
    }

    /// Timestamps for an entry whose modification time could not be read,
    /// such as one imported from an ncdu dump exported without `-e`.
    ///
    /// Unknown is stored as exactly the Unix epoch, as older versions already
    /// wrote it, so existing snapshots read the same way and the node stays
    /// compact. An entry really modified at that instant cannot be told apart
    /// from one with no time; that instant is, in practice, a placeholder.
    #[inline]
    pub fn unknown() -> Self {
        Self::with_modified(SystemTime::UNIX_EPOCH)
    }

    /// The modification time, or `None` when it is unknown.
    #[inline]
    pub fn known_modified(&self) -> Option<SystemTime> {
        (self.modified != SystemTime::UNIX_EPOCH).then_some(self.modified)
    }
}

/// Type of file system node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NodeKind {
    /// Regular file.
    File {
        /// Whether the file is executable.
        executable: bool,
    },
    /// Directory.
    Directory {
        /// Total number of files in this subtree.
        file_count: u64,
        /// Total number of directories in this subtree.
        dir_count: u64,
    },
    /// Symbolic link.
    Symlink {
        /// Link target path (lossy display form).
        target: Box<str>,
        /// Whether the link target exists.
        broken: bool,
    },
    /// Other file types (sockets, devices, etc.).
    Other,
}

impl NodeKind {
    /// Check if this is a directory.
    #[inline]
    pub fn is_dir(&self) -> bool {
        matches!(self, NodeKind::Directory { .. })
    }

    /// Check if this is a regular file.
    #[inline]
    pub fn is_file(&self) -> bool {
        matches!(self, NodeKind::File { .. })
    }

    /// Check if this is a symlink.
    #[inline]
    pub fn is_symlink(&self) -> bool {
        matches!(self, NodeKind::Symlink { .. })
    }
}

impl fmt::Display for NodeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NodeKind::File { executable: true } => f.write_str("Executable"),
            NodeKind::File { executable: false } => f.write_str("File"),
            NodeKind::Directory { .. } => f.write_str("Directory"),
            NodeKind::Symlink { broken: true, .. } => f.write_str("Broken Symlink"),
            NodeKind::Symlink { .. } => f.write_str("Symlink"),
            NodeKind::Other => f.write_str("Other"),
        }
    }
}

/// A single file or directory in the tree.
///
/// Debug formatting includes this node's metadata and direct child count, not
/// descendant contents, so logging a node does not walk the entire tree.
#[derive(Serialize, Deserialize)]
#[serde(from = "StoredFileNode")]
pub struct FileNode {
    /// File/directory name (not full path).
    pub name: CompactString,

    /// Exact platform filename when the display name cannot represent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_name: Option<Box<std::ffi::OsString>>,

    /// Node type and associated metadata.
    pub kind: NodeKind,

    /// Size in bytes: disk usage, or apparent length when the scan used
    /// apparent sizes. Directories aggregate their contents and their own
    /// allocation; additional hard links to a counted file contribute zero.
    /// Derived from `len` and `blocks`; see [`FileNode::remeasure`].
    pub size: u64,

    /// Apparent length of this entry itself (`st_size`), not aggregated.
    /// Exports from before 0.4 omit it; reading one estimates it, see
    /// [`FileNode::remeasure`].
    pub len: u64,

    /// 512-byte blocks allocated to this entry itself (not aggregated).
    pub blocks: u64,

    /// File metadata timestamps.
    pub timestamps: Timestamps,

    /// Identity of multiply-linked files, for hard-link aware analysis. A
    /// scan that follows symlinks records it for every entry other than a
    /// symlink, since any of them may be reached through an alias too.
    pub inode: Option<InodeInfo>,

    /// Hard-link count of a multiply linked file (at least 2), as `st_nlink`
    /// reported it; 0 for anything else, including snapshots that predate it.
    /// Not serialized when 0, so single-link entries encode as before.
    #[serde(default, skip_serializing_if = "is_unrecorded")]
    pub nlink: u32,

    /// Git status for this file/directory.
    #[serde(default)]
    pub git_status: Option<GitStatus>,

    /// Children nodes (directories only), sorted by size descending.
    #[serde(serialize_with = "serialize_children")]
    pub children: Vec<FileNode>,
}

fn is_unrecorded(nlink: &u32) -> bool {
    *nlink == 0
}

/// Serialize children on a stack that grows as needed, so serializing a tree
/// as deep as the filesystem allows cannot overflow the thread's stack.
/// (Deserializing with serde_json stops at its recursion limit with an error;
/// `gravityfile-scan` reads snapshots with that limit lifted.)
fn serialize_children<S: serde::Serializer>(
    children: &Vec<FileNode>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    const RED_ZONE: usize = 128 * 1024;
    const NEW_STACK: usize = 4 * 1024 * 1024;
    stacker::maybe_grow(RED_ZONE, NEW_STACK, || children.serialize(serializer))
}

/// A node as stored. Identical to [`FileNode`] except that `len` may be absent,
/// as in exports from before it existed; reading one fills it in rather than
/// leaving zero, which would zero every size when the tree is re-measured as
/// apparent lengths.
#[derive(Deserialize)]
pub(crate) struct StoredFileNode {
    pub(crate) name: CompactString,
    #[serde(default)]
    pub(crate) native_name: Option<Box<std::ffi::OsString>>,
    pub(crate) kind: NodeKind,
    pub(crate) size: u64,
    #[serde(default)]
    pub(crate) len: Option<u64>,
    pub(crate) blocks: u64,
    pub(crate) timestamps: Timestamps,
    pub(crate) inode: Option<InodeInfo>,
    #[serde(default)]
    pub(crate) nlink: u32,
    #[serde(default)]
    pub(crate) git_status: Option<GitStatus>,
    pub(crate) children: Vec<FileNode>,
}

impl From<StoredFileNode> for FileNode {
    fn from(stored: StoredFileNode) -> Self {
        let StoredFileNode {
            name,
            native_name,
            kind,
            size,
            len,
            blocks,
            timestamps,
            inode,
            nlink,
            git_status,
            children,
        } = stored;
        // Without the stored length, the best estimate of an entry's own length
        // is what it was measured as: its size for a file, the allocation for a
        // directory (whose size includes its contents).
        let len = len.unwrap_or(match kind {
            NodeKind::Directory { .. } => blocks.saturating_mul(512),
            NodeKind::Symlink { .. } => 0,
            NodeKind::File { .. } | NodeKind::Other => size,
        });
        Self {
            name,
            native_name,
            kind,
            size,
            len,
            blocks,
            timestamps,
            inode,
            nlink,
            git_status,
            children,
        }
    }
}

impl fmt::Debug for FileNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileNode")
            .field("name", &self.name)
            .field("native_name", &self.native_name)
            .field("kind", &self.kind)
            .field("size", &self.size)
            .field("len", &self.len)
            .field("blocks", &self.blocks)
            .field("timestamps", &self.timestamps)
            .field("inode", &self.inode)
            .field("nlink", &self.nlink)
            .field("git_status", &self.git_status)
            .field("child_count", &self.children.len())
            .finish()
    }
}

impl Drop for FileNode {
    fn drop(&mut self) {
        if self.children.is_empty() {
            return;
        }
        // Each drained node reaches its destructor with no children. Keep the
        // remaining siblings in their original allocation, one iterator per depth.
        let mut stack = vec![std::mem::take(&mut self.children).into_iter()];
        while let Some(children) = stack.last_mut() {
            let Some(mut child) = children.next() else {
                stack.pop();
                continue;
            };
            if !child.children.is_empty() {
                stack.push(std::mem::take(&mut child.children).into_iter());
            }
        }
    }
}

impl Clone for FileNode {
    fn clone(&self) -> Self {
        fn shallow(node: &FileNode) -> FileNode {
            // Exhaustive destructuring makes added metadata fields require a
            // deliberate cloning decision instead of silently losing them.
            let FileNode {
                name,
                native_name,
                kind,
                size,
                len,
                blocks,
                timestamps,
                inode,
                nlink,
                git_status,
                children: _,
            } = node;
            FileNode {
                name: name.clone(),
                native_name: native_name.clone(),
                kind: kind.clone(),
                size: *size,
                len: *len,
                blocks: *blocks,
                timestamps: *timestamps,
                inode: *inode,
                nlink: *nlink,
                git_status: *git_status,
                children: Vec::new(),
            }
        }
        let mut cloned = shallow(self);
        cloned.children = self.children.iter().map(shallow).collect();
        let mut stack = vec![self.children.iter().zip(cloned.children.iter_mut())];
        while let Some(children) = stack.last_mut() {
            let Some((source, destination)) = children.next() else {
                stack.pop();
                continue;
            };
            destination.children = source.children.iter().map(shallow).collect();
            stack.push(source.children.iter().zip(destination.children.iter_mut()));
        }
        cloned
    }
}

impl FileNode {
    /// Compare compatibility labels with exact native identity as a tiebreak.
    pub fn compare_name(&self, other: &Self) -> std::cmp::Ordering {
        self.name
            .cmp(&other.name)
            .then_with(|| self.file_name().cmp(other.file_name()))
    }
    /// Terminal-safe filename label that preserves visible byte distinctions.
    pub fn display_name(&self) -> std::borrow::Cow<'_, str> {
        crate::escape_filename(self.file_name())
    }
    /// Filename component for filesystem access; `name` is display text only.
    pub fn file_name(&self) -> &std::ffi::OsStr {
        self.native_name
            .as_ref()
            .map(|name| name.as_os_str())
            .unwrap_or_else(|| std::ffi::OsStr::new(self.name.as_str()))
    }

    /// Preserve an exact component while retaining a Unicode display label.
    pub fn set_file_name(&mut self, name: &std::ffi::OsStr) {
        self.name = CompactString::new(name.to_string_lossy());
        self.native_name = name
            .to_str()
            .is_none()
            .then(|| Box::new(name.to_os_string()));
    }
    /// Create a new file node.
    pub fn new_file(
        name: impl Into<CompactString>,
        size: u64,
        blocks: u64,
        timestamps: Timestamps,
        executable: bool,
    ) -> Self {
        Self::leaf(
            name,
            NodeKind::File { executable },
            size,
            blocks,
            timestamps,
        )
    }

    /// Create a new, empty directory node.
    pub fn new_directory(name: impl Into<CompactString>, timestamps: Timestamps) -> Self {
        let kind = NodeKind::Directory {
            file_count: 0,
            dir_count: 0,
        };
        Self::leaf(name, kind, 0, 0, timestamps)
    }

    /// Create a symbolic link node.
    pub fn new_symlink(
        name: impl Into<CompactString>,
        target: impl Into<Box<str>>,
        broken: bool,
        timestamps: Timestamps,
    ) -> Self {
        let kind = NodeKind::Symlink {
            target: target.into(),
            broken,
        };
        Self::leaf(name, kind, 0, 0, timestamps)
    }

    /// A childless node whose apparent length is `size`.
    fn leaf(
        name: impl Into<CompactString>,
        kind: NodeKind,
        size: u64,
        blocks: u64,
        timestamps: Timestamps,
    ) -> Self {
        Self {
            name: name.into(),
            native_name: None,
            kind,
            size,
            len: size,
            blocks,
            timestamps,
            inode: None,
            nlink: 0,
            git_status: None,
            children: Vec::new(),
        }
    }

    /// Check if this node is a directory.
    #[inline]
    pub fn is_dir(&self) -> bool {
        self.kind.is_dir()
    }

    /// Check if this node is a file.
    #[inline]
    pub fn is_file(&self) -> bool {
        self.kind.is_file()
    }

    /// Get the number of direct children.
    #[inline]
    pub fn child_count(&self) -> usize {
        self.children.len()
    }

    /// Get file count for directories (includes files, symlinks, and other entries),
    /// 1 for files/symlinks/other.
    #[inline]
    pub fn file_count(&self) -> u64 {
        match &self.kind {
            NodeKind::Directory { file_count, .. } => *file_count,
            NodeKind::File { .. } | NodeKind::Symlink { .. } | NodeKind::Other => 1,
        }
    }

    /// Get directory count for directories.
    #[inline]
    pub fn dir_count(&self) -> u64 {
        match &self.kind {
            NodeKind::Directory { dir_count, .. } => *dir_count,
            _ => 0,
        }
    }

    /// Sort children by size descending, breaking ties by name and native name.
    ///
    /// Uses stored sizes without recomputing them. Traversal retains one child
    /// iterator per directory depth instead of using recursive calls.
    pub fn sort_children_by_size(&mut self) {
        self.children
            .sort_unstable_by(|a, b| b.size.cmp(&a.size).then_with(|| a.compare_name(b)));
        let mut stack = vec![self.children.iter_mut()];
        while let Some(children) = stack.last_mut() {
            let Some(child) = children.next() else {
                stack.pop();
                continue;
            };
            if child.is_dir() {
                child
                    .children
                    .sort_unstable_by(|a, b| b.size.cmp(&a.size).then_with(|| a.compare_name(b)));
                stack.push(child.children.iter_mut());
            }
        }
    }

    /// Update directory file/dir counts with an iterative post-order traversal.
    ///
    /// Retains one traversal frame per directory depth. Symlinks and Other
    /// entries are counted in the file count; non-directory children are leaves.
    /// A directory without children counts as empty; for a tree cut short by
    /// `max_depth`, use [`FileNode::update_counts_with_retained_depth`].
    pub fn update_counts(&mut self) {
        self.update_counts_with_retained_depth(None);
    }

    /// [`FileNode::update_counts`] for a tree scanned with `max_depth`.
    ///
    /// A directory exactly at `retained_depth` whose entries were not kept
    /// (see [`FileNode::is_truncated`]) keeps the counts it was scanned with,
    /// since they cannot be derived from the tree. Every other directory is
    /// counted from its entries. `self` is at depth 0.
    pub fn update_counts_with_retained_depth(&mut self, retained_depth: Option<u32>) {
        let NodeKind::Directory {
            file_count,
            dir_count,
        } = &mut self.kind
        else {
            return;
        };
        // Counts a frame starts with: those of a directory whose entries were
        // not retained, otherwise zero.
        let keeps = |depth: usize, children: &[FileNode], files: u64, dirs: u64| {
            if children.is_empty() && retained_depth.is_some_and(|d| d as usize == depth) {
                (files, dirs)
            } else {
                (0, 0)
            }
        };
        let (files, dirs) = keeps(0, &self.children, *file_count, *dir_count);
        let mut stack = vec![(file_count, dir_count, self.children.iter_mut(), files, dirs)];
        while let Some((_, _, children, files, _)) = stack.last_mut() {
            if let Some(child) = children.next() {
                if let NodeKind::Directory {
                    file_count,
                    dir_count,
                } = &mut child.kind
                {
                    let (files, dirs) =
                        keeps(stack.len(), &child.children, *file_count, *dir_count);
                    stack.push((
                        file_count,
                        dir_count,
                        child.children.iter_mut(),
                        files,
                        dirs,
                    ));
                } else {
                    *files += 1;
                }
                continue;
            }
            // End the child borrow before propagating its completed totals.
            let (file_count, dir_count, _, files, dirs) = stack.pop().expect("active frame");
            *file_count = files;
            *dir_count = dirs;
            if let Some((_, _, _, parent_files, parent_dirs)) = stack.last_mut() {
                *parent_files += files;
                *parent_dirs += dirs + 1;
            }
        }
    }

    /// True for a directory that has contents but whose entries were not
    /// retained: one at the `max_depth` of the scan. Its `size` and counts
    /// still cover everything below it.
    #[inline]
    pub fn is_truncated(&self) -> bool {
        matches!(
            self.kind,
            NodeKind::Directory { file_count, dir_count } if file_count + dir_count > 0
        ) && self.children.is_empty()
    }

    /// Update counts and sort children in the correct order.
    pub fn finalize(&mut self) {
        self.update_counts();
        self.sort_children_by_size();
    }

    /// This entry's own size under `apparent`: its length, or its allocated
    /// blocks. Symbolic links count as zero, as in a scan.
    pub fn own_size(&self, apparent: bool) -> u64 {
        match self.kind {
            NodeKind::Symlink { .. } => 0,
            _ if apparent => self.len,
            _ => self.blocks.saturating_mul(512),
        }
    }

    /// Recompute every `size` below and including this node from the entries'
    /// own lengths and blocks, then re-sort children by size.
    ///
    /// An entry with an `inode` (a multiply linked file, or anything a scan
    /// that followed symlinks could reach twice) counts once, at its first
    /// occurrence in name order (not size order, which this changes), unless
    /// `count_hard_links`. A directory whose entries were not retained
    /// ([`FileNode::is_truncated`]) keeps its size, which already covers them;
    /// that part stays in the measure it was scanned with. An export from
    /// before `len` was recorded has `len` estimated at read time, so
    /// re-measuring it as apparent lengths is approximate.
    /// Iterative, so deep trees cannot exhaust the stack.
    pub fn remeasure(&mut self, apparent: bool, count_hard_links: bool) {
        let mut seen = std::collections::HashSet::new();
        // Directories cannot be hard links, but a scan that followed symlinks
        // keeps the identity of everything it may have reached twice.
        let mut counted = |node: &FileNode| match node.inode {
            Some(identity) if !count_hard_links && !seen.insert(identity) => 0,
            _ => node.own_size(apparent),
        };
        if !self.is_truncated() {
            self.size = counted(self);
        }
        // A directory's children are taken out while they are measured and
        // put back, sorted, once all of them are done.
        struct Frame {
            children: Vec<FileNode>,
            /// Visiting order when it must not follow the current sort.
            order: Option<Vec<usize>>,
            next: usize,
            current: usize,
            total: u64,
        }
        let frame = |children: Vec<FileNode>| {
            // Which copy of a hard link counts must not depend on the sizes the
            // children are currently sorted by, so visit them by name whenever
            // a link could be among them or below them.
            let order = (!count_hard_links
                && children.len() > 1
                && children
                    .iter()
                    .any(|child| child.inode.is_some() || child.is_dir()))
            .then(|| {
                let mut order: Vec<usize> = (0..children.len()).collect();
                order.sort_unstable_by(|&a, &b| children[a].compare_name(&children[b]));
                order
            });
            Frame {
                children,
                order,
                next: 0,
                current: 0,
                total: 0,
            }
        };
        let mut stack = vec![frame(std::mem::take(&mut self.children))];
        while let Some(frame_ref) = stack.last_mut() {
            if frame_ref.next < frame_ref.children.len() {
                let index = frame_ref
                    .order
                    .as_ref()
                    .map_or(frame_ref.next, |order| order[frame_ref.next]);
                frame_ref.next += 1;
                frame_ref.current = index;
                let child = &mut frame_ref.children[index];
                if !child.is_truncated() {
                    child.size = counted(child);
                }
                if child.children.is_empty() {
                    frame_ref.total = frame_ref.total.saturating_add(child.size);
                } else {
                    let children = std::mem::take(&mut child.children);
                    stack.push(frame(children));
                }
                continue;
            }
            let Frame {
                mut children,
                total,
                ..
            } = stack.pop().expect("active frame");
            children.sort_unstable_by(|a, b| b.size.cmp(&a.size).then_with(|| a.compare_name(b)));
            let directory = match stack.last_mut() {
                Some(parent) => &mut parent.children[parent.current],
                None => &mut *self,
            };
            directory.size = directory.size.saturating_add(total);
            directory.children = children;
            let size = directory.size;
            if let Some(parent) = stack.last_mut() {
                parent.total = parent.total.saturating_add(size);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_stays_compact() {
        // Every scanned entry is a node; growth here multiplies across
        // millions of files.
        assert!(
            std::mem::size_of::<FileNode>() <= 152,
            "{}",
            std::mem::size_of::<FileNode>()
        );
        assert!(std::mem::size_of::<NodeKind>() <= 24);
    }

    fn file(name: &str, len: u64, blocks: u64) -> FileNode {
        FileNode::new_file(
            name,
            len,
            blocks,
            Timestamps::with_modified(SystemTime::UNIX_EPOCH),
            false,
        )
    }

    fn directory(name: &str, blocks: u64, children: Vec<FileNode>) -> FileNode {
        let mut node =
            FileNode::new_directory(name, Timestamps::with_modified(SystemTime::UNIX_EPOCH));
        node.len = 64;
        node.blocks = blocks;
        node.children = children;
        node
    }

    #[test]
    fn remeasure_switches_measures_and_counts_hard_links_once() {
        let mut linked = file("linked", 1000, 8);
        linked.inode = Some(InodeInfo::new(7, 1));
        let mut tree = directory(
            "root",
            1,
            vec![
                directory("a", 1, vec![linked.clone(), file("small", 10, 1)]),
                directory("b", 1, vec![linked]),
                FileNode::new_symlink(
                    "link",
                    "a",
                    false,
                    Timestamps::with_modified(SystemTime::UNIX_EPOCH),
                ),
            ],
        );
        tree.remeasure(false, false);
        assert_eq!(tree.size, 512 * (1 + 1 + 8 + 1 + 1));
        assert_eq!(tree.children[0].name, "a", "the counted copy sorts first");
        assert_eq!(tree.children[0].size, 512 * 10);
        assert_eq!(tree.children[1].size, 512);
        tree.remeasure(true, false);
        assert_eq!(tree.size, 64 * 3 + 1000 + 10);
        tree.remeasure(true, true);
        assert_eq!(tree.size, 64 * 3 + 2000 + 10);
    }

    #[test]
    fn remeasure_handles_deep_trees_on_a_small_stack() {
        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(|| {
                let mut node = file("leaf", 1, 1);
                for _ in 0..20_000 {
                    node = directory("d", 1, vec![node]);
                }
                node.remeasure(false, false);
                assert_eq!(node.size, 512 * 20_001);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    /// A directory scanned with `max_depth` whose contents were not kept.
    fn truncated(name: &str, size: u64, files: u64, dirs: u64) -> FileNode {
        let mut node = directory(name, 1, Vec::new());
        node.kind = NodeKind::Directory {
            file_count: files,
            dir_count: dirs,
        };
        node.size = size;
        node
    }

    #[test]
    fn remeasure_keeps_what_a_depth_limited_scan_did_not_retain() {
        let mut tree = directory(
            "root",
            1,
            vec![
                truncated("deep", 512 * 1_000, 40, 3),
                directory("shallow", 1, vec![file("f", 10, 2)]),
            ],
        );
        assert!(tree.children[0].is_truncated());
        assert!(!tree.children[1].is_truncated());
        tree.remeasure(false, false);
        assert_eq!(tree.children[0].size, 512 * 1_000, "the unretained bytes");
        assert_eq!(tree.size, 512 * (1 + 1_000 + 1 + 2));
        assert_eq!(tree.children[0].file_count(), 40);
        // An empty directory is not truncated, and counts as empty.
        assert!(!directory("empty", 1, Vec::new()).is_truncated());
        // A directory whose own entries are gone keeps no stale contents.
        let mut emptied = truncated("emptied", 0, 0, 0);
        emptied.remeasure(false, false);
        assert_eq!(emptied.size, 512);
    }

    #[test]
    fn counts_of_unretained_directories_survive_recounting_at_the_cut_off() {
        let mut tree = directory(
            "root",
            1,
            vec![
                truncated("deep", 100, 40, 3),
                directory("kept", 1, vec![file("f", 10, 2)]),
            ],
        );
        tree.update_counts();
        assert_eq!(
            (tree.file_count(), tree.dir_count()),
            (1, 2),
            "without a depth limit a directory without entries is empty"
        );
        let mut tree = directory(
            "root",
            1,
            vec![
                truncated("deep", 100, 40, 3),
                directory("kept", 1, vec![file("f", 10, 2)]),
            ],
        );
        tree.update_counts_with_retained_depth(Some(1));
        assert_eq!((tree.file_count(), tree.dir_count()), (41, 5));
        assert_eq!(tree.children[0].file_count(), 40);
        // Only at the cut-off: an emptied directory elsewhere is empty.
        tree.update_counts_with_retained_depth(Some(2));
        assert_eq!((tree.file_count(), tree.dir_count()), (1, 2));
    }

    #[test]
    fn the_hard_link_that_counts_is_the_first_by_name_not_by_size() {
        let mut linked = file("linked", 1000, 8);
        linked.inode = Some(InodeInfo::new(7, 1));
        // `b` is the larger directory and sorts first by size; `a` is first
        // by name.
        let build = |b_first: bool| {
            let a = directory("a", 1, vec![linked.clone()]);
            let b = directory("b", 1, vec![linked.clone(), file("big", 100_000, 200)]);
            directory("root", 1, if b_first { vec![b, a] } else { vec![a, b] })
        };
        for b_first in [true, false] {
            let mut tree = build(b_first);
            tree.remeasure(false, false);
            let size = |name: &str| {
                tree.children
                    .iter()
                    .find(|child| child.name == name)
                    .unwrap()
                    .size
            };
            assert_eq!(size("a"), 512 * 9, "b_first={b_first}");
            assert_eq!(size("b"), 512 * (1 + 200), "b_first={b_first}");
        }
    }

    #[test]
    fn exports_without_a_length_read_with_an_estimate_not_zero() {
        let json = |kind: &str, size: u64, blocks: u64| {
            format!(
                r#"{{"name":"n","kind":{kind},"size":{size},"blocks":{blocks},
                "timestamps":{{"modified":{{"secs_since_epoch":5,"nanos_since_epoch":0}}}},
                "inode":null,"children":[]}}"#
            )
        };
        let file: FileNode =
            serde_json::from_str(&json(r#"{"File":{"executable":false}}"#, 700, 2)).unwrap();
        assert_eq!(file.len, 700);
        let directory: FileNode = serde_json::from_str(&json(
            r#"{"Directory":{"file_count":0,"dir_count":0}}"#,
            90_000,
            8,
        ))
        .unwrap();
        assert_eq!(directory.len, 4096, "its allocation, not its contents");
        let mut tree = directory;
        tree.remeasure(true, false);
        assert_eq!(tree.size, 4096);
        // A stored length wins.
        let stored = json(r#""Other""#, 5, 1).replace(r#""blocks""#, r#""len":9,"blocks""#);
        assert_eq!(serde_json::from_str::<FileNode>(&stored).unwrap().len, 9);
    }

    #[test]
    fn unknown_times_are_distinguished_and_pre_epoch_times_are_known() {
        assert_eq!(Timestamps::unknown().known_modified(), None);
        let day = std::time::Duration::from_secs(86_400);
        let before = Timestamps::with_modified(SystemTime::UNIX_EPOCH - day);
        assert_eq!(before.known_modified(), Some(SystemTime::UNIX_EPOCH - day));
        let json = serde_json::to_string(&before).unwrap();
        assert_eq!(serde_json::from_str::<Timestamps>(&json).unwrap(), before);
    }

    #[test]
    fn serializing_a_deep_tree_does_not_overflow_a_small_stack() {
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(|| {
                let mut node = file("leaf", 1, 1);
                for _ in 0..30_000 {
                    node = directory("d", 1, vec![node]);
                }
                let json = serde_json::to_vec(&node).unwrap();
                assert!(json.len() > 30_000 * 50);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn test_content_hash_hex() {
        let hash = ContentHash::new([0xab; 32]);
        assert_eq!(hash.to_hex().len(), 64);
        assert!(hash.to_hex().starts_with("abab"));
        // Test Display impl
        assert_eq!(format!("{hash}"), hash.to_hex());
    }

    #[test]
    fn test_content_hash_as_bytes() {
        let bytes = [0xcd; 32];
        let hash = ContentHash::new(bytes);
        assert_eq!(hash.as_bytes(), &bytes);
    }

    #[test]
    fn test_file_node_creation() {
        let node = FileNode::new_file(
            "test.txt",
            1024,
            2,
            Timestamps::with_modified(SystemTime::now()),
            false,
        );
        assert!(node.is_file());
        assert!(!node.is_dir());
        assert_eq!(node.size, 1024);
    }

    #[test]
    fn test_directory_node_creation() {
        let node =
            FileNode::new_directory("test_dir", Timestamps::with_modified(SystemTime::now()));
        assert!(node.is_dir());
        assert!(!node.is_file());
    }

    #[test]
    fn deep_tree_drops_on_a_small_thread_stack() {
        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(|| {
                let depth = 50_000u64;
                let mut root = FileNode::new_directory(
                    "leaf",
                    Timestamps::with_modified(std::time::UNIX_EPOCH),
                );
                for _ in 0..depth {
                    let mut parent = FileNode::new_directory(
                        "d",
                        Timestamps::with_modified(std::time::UNIX_EPOCH),
                    );
                    parent.children.push(root);
                    parent.children.push(FileNode::new_file(
                        "sibling",
                        1,
                        1,
                        Timestamps::with_modified(std::time::UNIX_EPOCH),
                        false,
                    ));
                    root = parent;
                }
                // Both formatting modes must stay independent of descendant
                // count and depth, even on a stack too small for recursive Debug.
                for formatted in [format!("{root:?}"), format!("{root:#?}")] {
                    assert!(formatted.contains("child_count: 2"));
                    assert!(!formatted.contains("sibling"));
                    assert!(formatted.len() < 2048);
                }
                drop(root);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn deep_tree_clone_is_independent_without_recursive_traversal() {
        let depth = 20_000u64;
        let mut root =
            FileNode::new_directory("leaf", Timestamps::with_modified(std::time::UNIX_EPOCH));
        for _ in 0..depth {
            let mut parent =
                FileNode::new_directory("d", Timestamps::with_modified(std::time::UNIX_EPOCH));
            parent.children.push(root);
            root = parent;
        }
        let mut cloned = root.clone();
        let mut current = &mut cloned;
        let mut copied_depth = 0;
        while !current.children.is_empty() {
            copied_depth += 1;
            current = &mut current.children[0];
        }
        let copied_name = current.name.clone();
        current.name = "changed".into();
        let mut original = &root;
        while let Some(child) = original.children.first() {
            original = child;
        }
        let original_name = original.name.clone();
        drop(root);
        drop(cloned);
        assert_eq!(copied_depth, depth);
        assert_eq!(copied_name, "leaf");
        assert_eq!(
            original_name, "leaf",
            "editing the clone left the source alone"
        );
    }

    #[test]
    fn deep_directory_finalization_avoids_recursive_traversal() {
        let depth = 20_000u64;
        let mut node =
            FileNode::new_directory("empty", Timestamps::with_modified(std::time::UNIX_EPOCH));
        for _ in 0..depth {
            let mut parent =
                FileNode::new_directory("d", Timestamps::with_modified(std::time::UNIX_EPOCH));
            parent.kind = NodeKind::Directory {
                file_count: u64::MAX,
                dir_count: u64::MAX,
            };
            parent.children.push(node);
            parent.children.push(FileNode::new_file(
                "f",
                1,
                1,
                Timestamps::with_modified(std::time::UNIX_EPOCH),
                false,
            ));
            node = parent;
        }
        node.finalize();
        let actual = node.kind.clone();
        let mut sorted_directories = 0;
        let mut correctly_sorted = node.children[0].size == 1 && node.children[1].size == 0;
        // Inspect ordering while draining the fixture.
        let mut pending = std::mem::take(&mut node.children);
        while let Some(mut child) = pending.pop() {
            if child.children.len() == 2 {
                sorted_directories += 1;
                correctly_sorted &= child.children[0].size == 1 && child.children[1].size == 0;
            }
            pending.append(&mut child.children);
        }
        assert_eq!(sorted_directories, depth - 1);
        assert!(correctly_sorted);
        assert!(
            matches!(actual, NodeKind::Directory { file_count, dir_count } if file_count == depth && dir_count == depth)
        );
    }

    #[test]
    fn test_update_counts_recursive() {
        let now = SystemTime::now();
        let mut root = FileNode::new_directory("root", Timestamps::with_modified(now));
        let mut dir1 = FileNode::new_directory("dir1", Timestamps::with_modified(now));
        let mut dir2 = FileNode::new_directory("dir2", Timestamps::with_modified(now));
        let file1 = FileNode::new_file("f1", 100, 1, Timestamps::with_modified(now), false);
        let file2 = FileNode::new_file("f2", 200, 1, Timestamps::with_modified(now), false);

        dir2.children.push(file2);
        dir1.children.push(dir2);
        dir1.children.push(file1);
        root.children.push(dir1);

        // Single call should recursively update everything
        root.update_counts();

        assert_eq!(root.file_count(), 2); // f1 + f2
        assert_eq!(root.dir_count(), 2); // dir1 + dir2
    }

    #[test]
    fn test_update_counts_includes_symlinks() {
        let now = SystemTime::now();
        let mut root = FileNode::new_directory("root", Timestamps::with_modified(now));
        let file = FileNode::new_file("f1", 100, 1, Timestamps::with_modified(now), false);
        let symlink = FileNode {
            name: "link".into(),
            native_name: None,
            kind: NodeKind::Symlink {
                target: "target".into(),
                broken: false,
            },
            size: 0,
            len: 0,
            blocks: 0,
            timestamps: Timestamps::with_modified(now),
            inode: None,
            nlink: 0,
            git_status: None,
            children: Vec::new(),
        };
        root.children.push(file);
        root.children.push(symlink);
        root.update_counts();
        assert_eq!(root.file_count(), 2); // file + symlink
    }

    #[test]
    fn test_sort_deterministic() {
        let now = SystemTime::now();
        let mut root = FileNode::new_directory("root", Timestamps::with_modified(now));
        let f1 = FileNode::new_file("bbb", 100, 1, Timestamps::with_modified(now), false);
        let f2 = FileNode::new_file("aaa", 100, 1, Timestamps::with_modified(now), false);
        root.children.push(f1);
        root.children.push(f2);
        root.sort_children_by_size();
        // Same size => sorted by name ascending
        assert_eq!(root.children[0].name.as_str(), "aaa");
        assert_eq!(root.children[1].name.as_str(), "bbb");
    }

    #[test]
    fn test_git_status_display() {
        assert_eq!(format!("{}", GitStatus::Modified), "Modified");
        assert_eq!(format!("{}", GitStatus::Clean), "Clean");
    }

    #[test]
    fn test_node_kind_display() {
        assert_eq!(format!("{}", NodeKind::File { executable: false }), "File");
        assert_eq!(
            format!("{}", NodeKind::File { executable: true }),
            "Executable"
        );
        assert_eq!(
            format!(
                "{}",
                NodeKind::Directory {
                    file_count: 0,
                    dir_count: 0
                }
            ),
            "Directory"
        );
    }
}
