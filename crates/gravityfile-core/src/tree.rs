//! File tree container and statistics.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::config::ScanConfig;
use crate::error::ScanWarning;
use crate::node::{FileNode, NodeKind};

/// Summary statistics for a scanned tree.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TreeStats {
    /// Total size in bytes.
    pub total_size: u64,
    /// Total number of files.
    pub total_files: u64,
    /// Total number of directories.
    pub total_dirs: u64,
    /// Total number of symbolic links.
    pub total_symlinks: u64,
    /// Maximum depth reached.
    pub max_depth: u32,
    /// Largest file (path, size).
    #[serde(default, with = "crate::path_serde::optional_pair")]
    pub largest_file: Option<(PathBuf, u64)>,
    /// Oldest file (path, time).
    #[serde(default, with = "crate::time_serde::optional_pair")]
    pub oldest_file: Option<(PathBuf, SystemTime)>,
    /// Newest file (path, time).
    #[serde(default, with = "crate::time_serde::optional_pair")]
    pub newest_file: Option<(PathBuf, SystemTime)>,
}

impl TreeStats {
    /// Create new empty stats.
    pub fn new() -> Self {
        Self::default()
    }

    /// Update stats with a file entry. Only clones the path when updating a tracked field.
    /// Equal sizes/times choose the smallest native path, independent of arrival order.
    ///
    /// `modified` is `None` when the file's modification time could not be read;
    /// such files are excluded from oldest/newest tracking rather than being
    /// coerced to the Unix epoch (which would poison the "oldest file" result).
    pub fn record_file(
        &mut self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
        depth: u32,
    ) {
        self.record_file_with(size, modified, depth, || path.to_path_buf());
    }

    /// [`Self::record_file`] that builds the path only when it is needed:
    /// when this file may become the largest, oldest or newest.
    pub fn record_file_with(
        &mut self,
        size: u64,
        modified: Option<SystemTime>,
        depth: u32,
        path: impl FnOnce() -> PathBuf,
    ) {
        self.total_files += 1;
        self.total_size = self.total_size.saturating_add(size);
        self.max_depth = self.max_depth.max(depth);

        let largest = self.largest_file.as_ref().is_none_or(|(_, s)| size >= *s);
        let (oldest, newest) = match modified {
            Some(modified) => (
                self.oldest_file
                    .as_ref()
                    .is_none_or(|(_, t)| modified <= *t),
                self.newest_file
                    .as_ref()
                    .is_none_or(|(_, t)| modified >= *t),
            ),
            None => (false, false),
        };
        if !(largest || oldest || newest) {
            return;
        }
        // Ties are broken by the smaller path, independent of arrival order.
        let path = path();
        if largest
            && self
                .largest_file
                .as_ref()
                .is_none_or(|(previous, s)| size > *s || path < *previous)
        {
            self.largest_file = Some((path.clone(), size));
        }
        if let Some(modified) = modified {
            if oldest
                && self
                    .oldest_file
                    .as_ref()
                    .is_none_or(|(previous, t)| modified < *t || path < *previous)
            {
                self.oldest_file = Some((path.clone(), modified));
            }
            if newest
                && self
                    .newest_file
                    .as_ref()
                    .is_none_or(|(previous, t)| modified > *t || path < *previous)
            {
                self.newest_file = Some((path, modified));
            }
        }
    }

    /// Record a directory.
    pub fn record_dir(&mut self, depth: u32) {
        self.total_dirs += 1;
        self.max_depth = self.max_depth.max(depth);
    }

    /// Record a symlink.
    pub fn record_symlink(&mut self) {
        self.total_symlinks += 1;
    }

    /// Statistics of an existing tree whose root is at `root_path`, as a scan
    /// of it would have recorded them, for sizes measured as disk usage.
    /// See [`TreeStats::collect_measured`].
    pub fn collect(root: &FileNode, root_path: &Path) -> Self {
        Self::collect_measured(root, root_path, false)
    }

    /// [`TreeStats::collect`] for sizes measured as `apparent` lengths or as
    /// allocated blocks.
    ///
    /// Files without a known modification time are left out of the oldest and
    /// newest. A directory whose entries were not retained
    /// ([`FileNode::is_truncated`], from a scan with `max_depth`) contributes
    /// the counts and size it was scanned with, so the totals do not shrink;
    /// those counts include any symlinks and special files below it, which a
    /// scan would not have counted as files, and the largest, oldest and
    /// newest file are chosen among retained entries only.
    pub fn collect_measured(root: &FileNode, root_path: &Path, apparent: bool) -> Self {
        let mut stats = Self::new();
        stats.record_dir(0);
        stats.record_unretained(root, apparent);
        let mut path = root_path.to_path_buf();
        let mut stack = vec![root.children.iter()];
        while let Some(children) = stack.last_mut() {
            let Some(node) = children.next() else {
                stack.pop();
                if !stack.is_empty() {
                    path.pop();
                }
                continue;
            };
            let depth = stack.len() as u32;
            match node.kind {
                NodeKind::Directory { .. } => {
                    stats.record_dir(depth);
                    stats.record_unretained(node, apparent);
                    if !node.children.is_empty() {
                        path.push(node.file_name());
                        stack.push(node.children.iter());
                    }
                }
                NodeKind::File { .. } => {
                    stats.record_file_with(
                        node.size,
                        node.timestamps.known_modified(),
                        depth,
                        || path.join(node.file_name()),
                    );
                }
                NodeKind::Symlink { .. } => stats.record_symlink(),
                NodeKind::Other => {}
            }
        }
        stats
    }

    /// Add what a truncated directory holds below it.
    fn record_unretained(&mut self, directory: &FileNode, apparent: bool) {
        if let NodeKind::Directory {
            file_count,
            dir_count,
        } = directory.kind
            && directory.is_truncated()
        {
            self.total_files = self.total_files.saturating_add(file_count);
            self.total_dirs = self.total_dirs.saturating_add(dir_count);
            self.total_size = self
                .total_size
                .saturating_add(directory.size.saturating_sub(directory.own_size(apparent)));
        }
    }
}

/// Complete scanned file tree with metadata.
///
/// **Warning:** `Clone` performs a deep clone of the entire tree — O(n) in the number of nodes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTree {
    /// Root node of the tree.
    pub root: FileNode,

    /// Root path that was scanned.
    #[serde(with = "crate::path_serde")]
    pub root_path: PathBuf,

    /// When this scan was performed.
    #[serde(with = "crate::time_serde")]
    pub scanned_at: SystemTime,

    /// Duration of the scan.
    pub scan_duration: Duration,

    /// Scan configuration used.
    pub config: ScanConfig,

    /// Summary statistics.
    pub stats: TreeStats,

    /// Warnings encountered during scan.
    pub warnings: Vec<ScanWarning>,
}

impl FileTree {
    /// Create a new file tree.
    ///
    /// `scanned_at` is stamped at construction time, which is when the scan
    /// finished. `scan_duration` is supplied by the caller, so the scan's start
    /// time is `scanned_at - scan_duration`.
    pub fn new(
        root: FileNode,
        root_path: PathBuf,
        config: ScanConfig,
        stats: TreeStats,
        scan_duration: Duration,
        warnings: Vec<ScanWarning>,
    ) -> Self {
        Self {
            root,
            root_path,
            scanned_at: SystemTime::now(),
            scan_duration,
            config,
            stats,
            warnings,
        }
    }

    /// Get the total size of the tree.
    #[inline]
    pub fn total_size(&self) -> u64 {
        self.root.size
    }

    /// Get the total number of files.
    #[inline]
    pub fn total_files(&self) -> u64 {
        self.stats.total_files
    }

    /// Get the total number of directories.
    #[inline]
    pub fn total_dirs(&self) -> u64 {
        self.stats.total_dirs
    }

    /// Check if there were any warnings during scanning.
    #[inline]
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }

    /// Observed warning count, including explicitly omitted details.
    pub fn warning_count(&self) -> u64 {
        self.warnings.iter().fold(0u64, |count, warning| {
            count.saturating_add(warning.represented_count())
        })
    }

    /// The entry at `path`, if it is the root or below it.
    pub fn find(&self, path: &Path) -> Option<&FileNode> {
        let mut node = &self.root;
        for name in relative_names(&self.root_path, path)? {
            node = node
                .children
                .iter()
                .find(|child| child.file_name() == name)?;
        }
        Some(node)
    }

    /// Take the entry at `path` out of the tree, keeping every ancestor's size
    /// and counts consistent. The root cannot be removed. Call
    /// [`Self::recount`] after a batch of changes; for many entries use
    /// [`Self::remove_all`], which touches each directory once.
    pub fn remove(&mut self, path: &Path) -> Option<FileNode> {
        self.remove_all([path]).pop()
    }

    /// Take every entry in `paths` out of the tree, as [`Self::remove`] does
    /// for one, and return them in no particular order. Paths that are not in
    /// the tree, or are the root, are skipped. Each directory involved is
    /// rebuilt once, so removing many entries from one huge directory costs one
    /// pass over it instead of one per entry.
    pub fn remove_all<P: AsRef<Path>>(
        &mut self,
        paths: impl IntoIterator<Item = P>,
    ) -> Vec<FileNode> {
        let paths: Vec<P> = paths.into_iter().collect();
        // Entries grouped by their directory, the deepest directories first so
        // that an entry inside another removed one leaves it with the right
        // size when that one is taken out.
        let mut groups: std::collections::BTreeMap<
            Vec<&std::ffi::OsStr>,
            std::collections::HashSet<&std::ffi::OsStr>,
        > = std::collections::BTreeMap::new();
        for path in &paths {
            let Some(mut names) = relative_names(&self.root_path, path.as_ref()) else {
                continue;
            };
            if let Some(name) = names.pop() {
                groups.entry(names).or_default().insert(name);
            }
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by_key(|(a, _)| std::cmp::Reverse(a.len()));

        let mut removed_all = Vec::new();
        let mut links_changed = false;
        for (parent_names, names) in groups {
            let Some(chain) = locate(&self.root, &parent_names) else {
                continue;
            };
            let parent = node_at_mut(&mut self.root, &chain);
            let removed: Vec<FileNode> = if names.len() == 1 {
                let name = names.iter().next().expect("one name");
                match parent.children.iter().position(|c| c.file_name() == *name) {
                    Some(index) => vec![parent.children.remove(index)],
                    None => Vec::new(),
                }
            } else {
                let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut parent.children)
                    .into_iter()
                    .partition(|child| names.contains(child.file_name()));
                parent.children = kept;
                removed
            };
            let mut change = Contribution::default();
            for node in &removed {
                change.add(Contribution::of(node));
                links_changed |= holds_counted_link(node);
            }
            if !removed.is_empty() {
                adjust_chain(&mut self.root, &chain, change, false);
            }
            removed_all.extend(removed);
        }
        if links_changed && !self.config.count_hard_links {
            // The copy of a hard link that carried its size may be gone; another
            // must now carry it.
            self.root
                .remeasure(self.config.apparent_size, self.config.count_hard_links);
        }
        removed_all
    }

    /// Put `node` into the directory at `parent`, replacing any entry with
    /// the same name, and keep every ancestor's size and counts consistent.
    /// Returns false, dropping `node`, if `parent` is not a directory in the
    /// tree. Call [`Self::recount`] after a batch of changes.
    ///
    /// When `node` holds hard-linked files and links are counted once, sizes
    /// are settled across the whole tree, as the copy that counts may now be
    /// another one.
    pub fn insert(&mut self, parent: &Path, node: FileNode) -> bool {
        let Some(names) = relative_names(&self.root_path, parent) else {
            return false;
        };
        match locate(&self.root, &names) {
            Some(chain) if node_at_mut(&mut self.root, &chain).is_dir() => {}
            _ => return false,
        }
        let mut path = parent.to_path_buf();
        path.push(node.file_name());
        self.remove(&path);
        let chain = locate(&self.root, &names).expect("checked above");
        let added = Contribution::of(&node);
        let links = holds_link(&node);
        // Place the new entry among its siblings before the ancestors are
        // resized: moving the directory itself among its own siblings would
        // leave `chain` pointing elsewhere.
        let directory = node_at_mut(&mut self.root, &chain);
        directory.children.push(node);
        let last = directory.children.len() - 1;
        reposition(&mut directory.children, last);
        adjust_chain(&mut self.root, &chain, added, true);
        if links && !self.config.count_hard_links {
            self.root
                .remeasure(self.config.apparent_size, self.config.count_hard_links);
        }
        true
    }

    /// Whether some directory's entries were not retained, because the scan
    /// stopped at `max_depth`. Those directories keep sizes and counts that
    /// cover their contents, but cannot be measured another way.
    pub fn is_truncated(&self) -> bool {
        let mut pending = vec![&self.root];
        while let Some(node) = pending.pop() {
            if node.is_truncated() {
                return true;
            }
            pending.extend(node.children.iter().filter(|child| child.is_dir()));
        }
        false
    }

    /// Recompute the summary statistics from the tree, after changes.
    ///
    /// For a tree cut short by `max_depth` the totals still cover the parts not
    /// retained, see [`TreeStats::collect_measured`].
    pub fn recount(&mut self) {
        let deepest = self.stats.max_depth;
        self.stats =
            TreeStats::collect_measured(&self.root, &self.root_path, self.config.apparent_size);
        // Depth below the cut-off was seen by the scan, not kept in the tree.
        if self.config.max_depth.is_some() {
            self.stats.max_depth = self.stats.max_depth.max(deepest);
        }
    }

    /// Re-express every size in another measure without rescanning: apparent
    /// lengths or allocated blocks, with hard links counted once or each time.
    ///
    /// Directories whose entries were not retained (a scan with `max_depth`,
    /// see [`Self::is_truncated`]) keep the sizes they were scanned with, so
    /// the sizes they contribute stay in the old measure: switching measure on
    /// such a tree is only exact where the entries are retained.
    pub fn remeasure(&mut self, apparent: bool, count_hard_links: bool) {
        self.root.remeasure(apparent, count_hard_links);
        self.config.apparent_size = apparent;
        self.config.count_hard_links = count_hard_links;
        self.recount();
    }
}

/// The names leading from `root` to `path`, or `None` if `path` is not
/// `root` or below it.
fn relative_names<'a>(root: &Path, path: &'a Path) -> Option<Vec<&'a std::ffi::OsStr>> {
    path.strip_prefix(root)
        .ok()?
        .components()
        .map(|component| match component {
            std::path::Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect()
}

/// The child indices leading from `root` down the directories `names`.
fn locate(root: &FileNode, names: &[&std::ffi::OsStr]) -> Option<Vec<usize>> {
    let mut node = root;
    let mut chain = Vec::with_capacity(names.len());
    for name in names {
        let index = node
            .children
            .iter()
            .position(|child| child.file_name() == *name)?;
        chain.push(index);
        node = &node.children[index];
    }
    Some(chain)
}

/// The node at the end of a chain from [`locate`].
fn node_at_mut<'a>(root: &'a mut FileNode, chain: &[usize]) -> &'a mut FileNode {
    chain
        .iter()
        .fold(root, |node, &index| &mut node.children[index])
}

/// Whether `node`, or anything below it, has a hard link that carries size.
fn holds_counted_link(node: &FileNode) -> bool {
    let mut pending = vec![node];
    while let Some(node) = pending.pop() {
        if node.inode.is_some() && node.size > 0 {
            return true;
        }
        pending.extend(&node.children);
    }
    false
}

/// Whether `node`, or anything below it, may be a hard link.
fn holds_link(node: &FileNode) -> bool {
    let mut pending = vec![node];
    while let Some(node) = pending.pop() {
        if node.inode.is_some() {
            return true;
        }
        pending.extend(&node.children);
    }
    false
}

/// What an entry adds to each of its ancestors.
#[derive(Clone, Copy, Default)]
struct Contribution {
    size: u64,
    files: u64,
    dirs: u64,
}

impl Contribution {
    fn of(node: &FileNode) -> Self {
        Self {
            size: node.size,
            files: if node.is_dir() { node.file_count() } else { 1 },
            dirs: if node.is_dir() {
                node.dir_count() + 1
            } else {
                0
            },
        }
    }

    fn add(&mut self, other: Self) {
        self.size = self.size.saturating_add(other.size);
        self.files = self.files.saturating_add(other.files);
        self.dirs = self.dirs.saturating_add(other.dirs);
    }
}

/// The order children are kept in: largest first, ties by name.
fn child_order(a: &FileNode, b: &FileNode) -> std::cmp::Ordering {
    b.size.cmp(&a.size).then_with(|| a.compare_name(b))
}

/// Move the child at `index`, whose size changed, to where it belongs in a
/// list that was otherwise in order.
fn reposition(children: &mut [FileNode], index: usize) {
    use std::cmp::Ordering::Greater;
    if index > 0 && child_order(&children[index - 1], &children[index]) == Greater {
        let (before, rest) = children.split_at_mut(index);
        let target = before.partition_point(|child| child_order(child, &rest[0]).is_lt());
        children[target..=index].rotate_right(1);
    } else if index + 1 < children.len()
        && child_order(&children[index], &children[index + 1]) == Greater
    {
        let (head, after) = children.split_at_mut(index + 1);
        let target = after.partition_point(|child| child_order(child, &head[index]).is_lt());
        children[index..=index + target].rotate_left(1);
    }
}

/// Add or subtract `change` along the root and the directories down `chain`,
/// then put each of them back in order among its siblings. The entries of the
/// last directory are left as they are, in order or not.
fn adjust_chain(root: &mut FileNode, chain: &[usize], change: Contribution, add: bool) {
    let apply = |node: &mut FileNode| {
        let step = |value: u64, by: u64| {
            if add {
                value.saturating_add(by)
            } else {
                value.saturating_sub(by)
            }
        };
        node.size = step(node.size, change.size);
        if let NodeKind::Directory {
            file_count,
            dir_count,
        } = &mut node.kind
        {
            *file_count = step(*file_count, change.files);
            *dir_count = step(*dir_count, change.dirs);
        }
    };
    let mut node = &mut *root;
    apply(node);
    for &index in chain {
        node = &mut node.children[index];
        apply(node);
    }
    // Deepest first: moving a directory among its siblings does not change
    // where its own ancestors are.
    for depth in (0..chain.len()).rev() {
        let parent = node_at_mut(root, &chain[..depth]);
        reposition(&mut parent.children, chain[depth]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::node::InodeInfo;
    use crate::node::Timestamps;

    fn sample() -> FileTree {
        let time = Timestamps::with_modified(SystemTime::UNIX_EPOCH);
        let file = |name: &str, size| FileNode::new_file(name, size, 0, time, false);
        let mut sub = FileNode::new_directory("sub", time);
        sub.children = vec![file("a", 300), file("b", 100)];
        let mut root = FileNode::new_directory("root", time);
        root.children = vec![sub, file("c", 200)];
        root.update_counts();
        root.size = 600;
        root.children[0].size = 400;
        let mut tree = FileTree::new(
            root,
            PathBuf::from("/root"),
            ScanConfig::new("/root"),
            TreeStats::new(),
            Duration::ZERO,
            Vec::new(),
        );
        tree.recount();
        tree
    }

    #[test]
    fn removing_an_entry_updates_every_ancestor_and_order() {
        let mut tree = sample();
        let removed = tree.remove(Path::new("/root/sub/a")).unwrap();
        assert_eq!(removed.name, "a");
        assert_eq!(tree.root.size, 300);
        let sub = tree.find(Path::new("/root/sub")).unwrap();
        assert_eq!((sub.size, sub.file_count()), (100, 1));
        assert_eq!(tree.root.file_count(), 2);
        assert_eq!(
            tree.root.children[0].name, "c",
            "c (200) now outranks sub (100)"
        );
        tree.recount();
        assert_eq!(tree.stats.total_files, 2);
        assert_eq!(tree.stats.total_size, 300);
        // A directory takes its whole subtree with it.
        tree.remove(Path::new("/root/sub")).unwrap();
        assert_eq!(
            (
                tree.root.size,
                tree.root.file_count(),
                tree.root.dir_count()
            ),
            (200, 1, 0)
        );
        assert!(tree.remove(Path::new("/root")).is_none());
        assert!(tree.remove(Path::new("/elsewhere/c")).is_none());
        assert!(tree.remove(Path::new("/root/missing")).is_none());
    }

    #[test]
    fn inserting_into_a_directory_that_then_outgrows_its_siblings_keeps_everything_in_order() {
        let time = Timestamps::with_modified(SystemTime::UNIX_EPOCH);
        let file = |name: &str, size| FileNode::new_file(name, size, 0, time, false);
        let mut small = FileNode::new_directory("small", time);
        small.children = vec![file("a", 100), file("b", 90)];
        let mut other = FileNode::new_directory("other", time);
        other.children = vec![file("c", 250)];
        let mut root = FileNode::new_directory("root", time);
        root.children = vec![other, small];
        let mut tree = FileTree::new(
            root,
            PathBuf::from("/root"),
            ScanConfig::new("/root"),
            TreeStats::new(),
            Duration::ZERO,
            Vec::new(),
        );
        tree.root.update_counts();
        tree.root.size = 440;
        tree.root.children[0].size = 250;
        tree.root.children[1].size = 190;
        tree.recount();
        // Large enough that `small` (190) overtakes `other` (250).
        assert!(tree.insert(Path::new("/root/small"), file("big", 200)));
        let names: Vec<_> = tree.root.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["small", "other"]);
        assert_eq!(tree.root.children[0].size, 390);
        let inner: Vec<_> = tree.root.children[0]
            .children
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(inner, ["big", "a", "b"]);
        assert_eq!(tree.root.size, 640);
        assert_eq!(tree.root.children[0].file_count(), 3);
    }

    #[test]
    fn inserting_an_entry_replaces_one_of_the_same_name() {
        let mut tree = sample();
        let time = Timestamps::with_modified(SystemTime::UNIX_EPOCH);
        let mut grown = FileNode::new_directory("sub", time);
        grown.children = vec![FileNode::new_file("x", 1000, 0, time, false)];
        grown.update_counts();
        grown.size = 1000;
        assert!(tree.insert(Path::new("/root"), grown));
        assert_eq!(tree.root.size, 1200);
        assert_eq!(tree.root.file_count(), 2);
        assert_eq!(tree.find(Path::new("/root/sub/x")).unwrap().size, 1000);
        assert!(tree.find(Path::new("/root/sub/a")).is_none());

        let new = FileNode::new_file("d", 50, 0, time, false);
        assert!(tree.insert(Path::new("/root/sub"), new));
        assert_eq!(tree.root.size, 1250);
        assert_eq!(tree.find(Path::new("/root/sub")).unwrap().file_count(), 2);
        let file = FileNode::new_file("e", 1, 0, time, false);
        assert!(!tree.insert(Path::new("/root/c"), file), "c is a file");
    }

    /// A tree scanned with `max_depth = 1`: `deep` holds 40 files and 3
    /// directories that were not retained.
    fn depth_limited() -> FileTree {
        let time = Timestamps::with_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(10));
        let mut deep = FileNode::new_directory("deep", time);
        deep.kind = NodeKind::Directory {
            file_count: 40,
            dir_count: 3,
        };
        deep.blocks = 1;
        deep.len = 100;
        deep.size = 512 + 8_000;
        let mut kept = FileNode::new_directory("kept", time);
        kept.blocks = 1;
        kept.children = vec![FileNode::new_file("f", 700, 2, time, false)];
        kept.update_counts();
        let mut root = FileNode::new_directory("root", time);
        root.blocks = 1;
        root.children = vec![deep, kept];
        root.update_counts_with_retained_depth(Some(1));
        let mut config = ScanConfig::new("/root");
        config.max_depth = Some(1);
        let mut tree = FileTree::new(
            root,
            PathBuf::from("/root"),
            config,
            TreeStats::new(),
            Duration::ZERO,
            Vec::new(),
        );
        tree.remeasure(false, false);
        tree
    }

    #[test]
    fn recounting_and_remeasuring_a_depth_limited_tree_keeps_the_unretained_part() {
        let mut tree = depth_limited();
        assert!(tree.is_truncated());
        let size = tree.root.size;
        assert_eq!(size, 512 * 3 + 8_000 + 1024);
        tree.stats.max_depth = 6;
        for _ in 0..2 {
            tree.recount();
            tree.remeasure(false, false);
            assert_eq!(tree.root.size, size, "the bytes below the cut-off stay");
            assert_eq!(tree.root.file_count(), 41);
            assert_eq!(tree.root.dir_count(), 5);
            // 1 retained + 40 hidden files; the root, `kept`, `deep` and 3 hidden.
            assert_eq!(tree.stats.total_files, 41);
            assert_eq!(tree.stats.total_dirs, 6);
            assert_eq!(tree.stats.max_depth, 6, "depth the scan saw is kept");
        }
        // Removing a retained entry still adjusts the totals.
        tree.remove(Path::new("/root/kept/f")).unwrap();
        tree.recount();
        assert_eq!(tree.stats.total_files, 40);
        assert_eq!(tree.root.size, size - 1024);
    }

    #[test]
    fn removing_many_entries_matches_removing_them_one_at_a_time() {
        let time = Timestamps::with_modified(SystemTime::UNIX_EPOCH);
        let build = || {
            let mut root = FileNode::new_directory("root", time);
            let mut big = FileNode::new_directory("big", time);
            big.children = (0..500u64)
                .map(|n| FileNode::new_file(format!("f{n:03}"), 1000 + n % 7, 0, time, false))
                .collect();
            let mut inner = FileNode::new_directory("inner", time);
            inner.children = vec![FileNode::new_file("x", 40_000, 0, time, false)];
            big.children.push(inner);
            root.children = vec![big, FileNode::new_file("top", 90_000, 0, time, false)];
            root.update_counts();
            root.sort_children_by_size();
            let mut tree = FileTree::new(
                root,
                PathBuf::from("/root"),
                ScanConfig::new("/root"),
                TreeStats::new(),
                Duration::ZERO,
                Vec::new(),
            );
            tree.root.remeasure(true, false);
            tree.recount();
            tree
        };
        let doomed: Vec<PathBuf> = (0..500u64)
            .step_by(3)
            .map(|n| PathBuf::from(format!("/root/big/f{n:03}")))
            .chain([
                PathBuf::from("/root/big/inner/x"),
                PathBuf::from("/root/big/inner"),
                PathBuf::from("/root/missing"),
                PathBuf::from("/root"),
                PathBuf::from("/elsewhere"),
            ])
            .collect();
        let mut one_by_one = build();
        let mut taken = 0;
        for path in &doomed {
            taken += usize::from(one_by_one.remove(path).is_some());
        }
        let mut batch = build();
        let removed = batch.remove_all(&doomed);
        assert_eq!(removed.len(), taken);
        assert_eq!(removed.len(), 167 + 2);
        for tree in [&mut one_by_one, &mut batch] {
            tree.recount();
        }
        let names = |tree: &FileTree| -> Vec<(String, u64)> {
            tree.find(Path::new("/root/big"))
                .unwrap()
                .children
                .iter()
                .map(|child| (child.name.to_string(), child.size))
                .collect()
        };
        assert_eq!(names(&batch), names(&one_by_one));
        assert_eq!(batch.root.size, one_by_one.root.size);
        assert_eq!(batch.root.file_count(), one_by_one.root.file_count());
        assert_eq!(batch.root.dir_count(), one_by_one.root.dir_count());
        // Same totals as measuring what is left.
        let mut fresh = batch.clone();
        fresh.remeasure(true, false);
        assert_eq!(batch.root.size, fresh.root.size);
        for pair in batch
            .find(Path::new("/root/big"))
            .unwrap()
            .children
            .windows(2)
        {
            assert!(pair[0].size >= pair[1].size);
        }
    }

    #[test]
    fn removing_many_entries_from_one_large_directory_is_not_quadratic() {
        let time = Timestamps::with_modified(SystemTime::UNIX_EPOCH);
        let mut root = FileNode::new_directory("root", time);
        root.children = (0..300_000u64)
            .map(|n| FileNode::new_file(format!("{n:06}"), 1 + n % 1000, 0, time, false))
            .collect();
        root.update_counts();
        root.sort_children_by_size();
        let mut tree = FileTree::new(
            root,
            PathBuf::from("/root"),
            ScanConfig::new("/root"),
            TreeStats::new(),
            Duration::ZERO,
            Vec::new(),
        );
        tree.root.remeasure(true, false);
        let before = tree.root.size;
        let doomed: Vec<PathBuf> = (0..300_000u64)
            .step_by(2)
            .map(|n| PathBuf::from(format!("/root/{n:06}")))
            .collect();
        let started = std::time::Instant::now();
        let removed = tree.remove_all(&doomed);
        assert_eq!(removed.len(), 150_000);
        // Removing them one by one scans the directory for each: tens of
        // seconds in a debug build.
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(tree.root.file_count(), 150_000);
        assert_eq!(
            tree.root.size,
            before - removed.iter().map(|node| node.size).sum::<u64>()
        );
    }

    #[cfg(unix)]
    #[test]
    fn removing_the_counted_hard_link_hands_its_size_to_another() {
        let time = Timestamps::with_modified(SystemTime::UNIX_EPOCH);
        let mut link = FileNode::new_file("data", 5_000, 10, time, false);
        link.inode = Some(InodeInfo::new(9, 1));
        let dir = |name: &str, children: Vec<FileNode>| {
            let mut node = FileNode::new_directory(name, time);
            node.children = children;
            node
        };
        let mut root = dir(
            "root",
            vec![dir("a", vec![link.clone()]), dir("b", vec![link])],
        );
        root.update_counts();
        let mut tree = FileTree::new(
            root,
            PathBuf::from("/root"),
            ScanConfig::new("/root"),
            TreeStats::new(),
            Duration::ZERO,
            Vec::new(),
        );
        tree.remeasure(true, false);
        assert_eq!(tree.root.size, 5_000, "counted once, in a");
        assert_eq!(tree.find(Path::new("/root/b/data")).unwrap().size, 0);
        tree.remove(Path::new("/root/a/data")).unwrap();
        assert_eq!(tree.root.size, 5_000, "b's link now carries it");
        assert_eq!(tree.find(Path::new("/root/b/data")).unwrap().size, 5_000);
        assert_eq!(tree.find(Path::new("/root/b")).unwrap().size, 5_000);
        // A new link to a file already counted is not counted again; the copy
        // that counts is the first by name.
        let mut again = tree.clone();
        let mut extra = FileNode::new_file("data", 5_000, 10, time, false);
        extra.inode = Some(InodeInfo::new(9, 1));
        assert!(again.insert(Path::new("/root/a"), extra));
        assert_eq!(again.root.size, 5_000, "the new link is not counted twice");
        assert_eq!(again.find(Path::new("/root/a/data")).unwrap().size, 5_000);
        assert_eq!(again.find(Path::new("/root/b/data")).unwrap().size, 0);
    }

    #[test]
    fn collected_statistics_skip_unknown_times_and_survive_times_before_1970() {
        let mut tree = sample();
        let before = SystemTime::UNIX_EPOCH - Duration::from_secs(86_400 * 365);
        let later = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mut root = tree.root.clone();
        root.children[0].children[0].timestamps = Timestamps::with_modified(before); // sub/a
        root.children[0].children[1].timestamps = Timestamps::unknown(); // sub/b
        root.children[1].timestamps = Timestamps::with_modified(later); // c
        tree.root = root;
        tree.recount();
        assert_eq!(
            tree.stats.oldest_file,
            Some((PathBuf::from("/root/sub/a"), before))
        );
        assert_eq!(
            tree.stats.newest_file,
            Some((PathBuf::from("/root/c"), later))
        );
        assert_eq!(tree.stats.total_files, 3);
        // Nothing here fails to serialize, and it reads back the same.
        let json = serde_json::to_string(&tree).unwrap();
        let read: FileTree = serde_json::from_str(&json).unwrap();
        assert_eq!(read.stats.oldest_file, tree.stats.oldest_file);
        assert_eq!(
            read.root.children[0].children[0].timestamps.modified,
            before
        );
        // Only unknown times: no oldest file at all, not one from 1970.
        let mut unknown = tree.clone();
        for node in unknown.root.children[0].children.iter_mut() {
            node.timestamps = Timestamps::unknown();
        }
        unknown.root.children[1].timestamps = Timestamps::unknown();
        unknown.recount();
        assert_eq!(unknown.stats.oldest_file, None);
        assert_eq!(unknown.stats.newest_file, None);
    }

    #[test]
    fn tied_extremes_are_independent_of_arrival_order() {
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        for order in [["c", "b", "a"], ["a", "c", "b"], ["b", "a", "c"]] {
            let mut stats = TreeStats::new();
            for path in order {
                stats.record_file(Path::new(path), 42, Some(time), 1);
            }
            assert_eq!(stats.largest_file, Some((PathBuf::from("a"), 42)));
            assert_eq!(stats.oldest_file, Some((PathBuf::from("a"), time)));
            assert_eq!(stats.newest_file, Some((PathBuf::from("a"), time)));
            assert_eq!(stats.total_files, 3);
            assert_eq!(stats.total_size, 126);
        }
    }

    #[cfg(unix)]
    #[test]
    fn tied_extremes_compare_native_paths_not_lossy_labels() {
        use std::os::unix::ffi::OsStrExt;
        let paths = [b"/file-\xfe".as_slice(), b"/file-\xff".as_slice()]
            .map(|bytes| PathBuf::from(std::ffi::OsStr::from_bytes(bytes)));
        assert_eq!(paths[0].to_string_lossy(), paths[1].to_string_lossy());
        for order in [[0, 1], [1, 0]] {
            let mut stats = TreeStats::new();
            for index in order {
                stats.record_file(&paths[index], 10, Some(SystemTime::UNIX_EPOCH), 1);
            }
            assert_eq!(stats.largest_file.unwrap().0, paths[0]);
            assert_eq!(stats.oldest_file.unwrap().0, paths[0]);
            assert_eq!(stats.newest_file.unwrap().0, paths[0]);
        }
    }

    #[test]
    fn test_tree_stats_default() {
        let stats = TreeStats::default();
        assert_eq!(stats.total_size, 0);
        assert_eq!(stats.total_files, 0);
        assert_eq!(stats.total_dirs, 0);
    }

    #[test]
    fn test_tree_stats_record_file() {
        let mut stats = TreeStats::new();
        let now = SystemTime::now();

        stats.record_file(Path::new("/test/file.txt"), 1024, Some(now), 2);

        assert_eq!(stats.total_files, 1);
        assert_eq!(stats.total_size, 1024);
        assert_eq!(stats.max_depth, 2);
        assert!(stats.largest_file.is_some());
    }

    #[test]
    fn test_tree_stats_record_file_tracks_extremes() {
        let mut stats = TreeStats::new();
        let t1 = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let t2 = SystemTime::UNIX_EPOCH + Duration::from_secs(2000);

        stats.record_file(Path::new("/small_old"), 100, Some(t1), 1);
        stats.record_file(Path::new("/big_new"), 999, Some(t2), 2);

        assert_eq!(stats.largest_file.as_ref().unwrap().1, 999);
        assert_eq!(stats.oldest_file.as_ref().unwrap().1, t1);
        assert_eq!(stats.newest_file.as_ref().unwrap().1, t2);
    }

    #[test]
    fn test_record_file_unknown_mtime_does_not_poison_extremes() {
        let mut stats = TreeStats::new();
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

        // A file with a real mtime, then one with an unreadable mtime (None).
        stats.record_file(Path::new("/has_time"), 10, Some(t), 1);
        stats.record_file(Path::new("/no_time"), 20, None, 1);

        // Both files counted, but the unknown-mtime file must not become the
        // oldest/newest (which previously happened via a Unix-epoch fallback).
        assert_eq!(stats.total_files, 2);
        assert_eq!(stats.total_size, 30);
        assert_eq!(
            stats.oldest_file.as_ref().unwrap().0,
            Path::new("/has_time")
        );
        assert_eq!(
            stats.newest_file.as_ref().unwrap().0,
            Path::new("/has_time")
        );
    }
}
