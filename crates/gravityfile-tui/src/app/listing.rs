//! The tree as the explorer lists it: finding nodes, sorting, and the
//! row counts each layout navigates over.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gravityfile_core::FileNode;

use super::App;
use super::state::SortMode;
use crate::ui::TreeView;

impl App {
    /// Update cached tree item count.
    pub(super) fn update_cached_tree_len(&mut self) {
        if let Some((node, root_path)) = self.get_view_root_node() {
            // Use flatten_count to avoid allocating a full Vec just for the length.
            self.cached_tree_len =
                TreeView::new(node, &root_path, &self.theme, &self.marked, &self.clipboard)
                    .flatten_count(&self.nav.tree_state);
        } else {
            self.cached_tree_len = 0;
        }
    }

    /// Update cached miller entry count.
    pub(super) fn update_cached_miller_len(&mut self) {
        if let Some((node, _)) = self.get_view_root_node() {
            self.cached_miller_len = node.children.len();
        } else {
            self.cached_miller_len = 0;
        }
    }

    /// Update the number of treemap tiles navigation can reach: the ones the
    /// last frame had room to draw, so the selection is always on screen. Until
    /// a frame has been drawn the treemap's size is unknown and every child
    /// counts.
    pub(super) fn update_cached_treemap_len(&mut self) {
        let area = self.treemap_area.get();
        self.treemap_len_area = area;
        let len = self.get_view_root_node().map(|(node, _)| {
            let drawn = crate::ui::treemap_drawn_count(node, area);
            if drawn == 0 {
                node.children.len()
            } else {
                drawn
            }
        });
        self.cached_treemap_len = len.unwrap_or(0);
    }

    /// Get the selected treemap item (child node) if any.
    pub(super) fn get_selected_treemap_child(&self) -> Option<(&FileNode, PathBuf)> {
        let (node, root_path) = self.get_view_root_node()?;

        // Same order as the treemap layout: largest first, then by name.
        let child = crate::ui::treemap_nth_child(node, self.nav.treemap_state.selected)?;
        let path = root_path.join(child.file_name());
        Some((child, path))
    }

    /// Find a node by path in the tree.
    pub(super) fn find_node_at_path<'a>(
        node: &'a gravityfile_core::FileNode,
        target_path: &Path,
        current_path: &Path,
    ) -> Option<&'a gravityfile_core::FileNode> {
        Self::find_node_at_path_while(node, target_path, current_path, || true)
    }

    pub(super) fn find_node_at_path_while<'a>(
        node: &'a gravityfile_core::FileNode,
        target_path: &Path,
        current_path: &Path,
        mut keep_going: impl FnMut() -> bool,
    ) -> Option<&'a gravityfile_core::FileNode> {
        if !keep_going() {
            return None;
        }
        let relative = target_path.strip_prefix(current_path).ok()?;
        let mut found = node;
        for component in relative.components() {
            let std::path::Component::Normal(name) = component else {
                return None;
            };
            let mut matched = None;
            for child in &found.children {
                if !keep_going() {
                    return None;
                }
                if child.file_name() == name {
                    matched = Some(child);
                    break;
                }
            }
            found = matched?;
        }
        Some(found)
    }

    /// Get the current view root node.
    pub(super) fn get_view_root_node(&self) -> Option<(&gravityfile_core::FileNode, PathBuf)> {
        let tree = self.tree.as_ref()?;
        let node = Self::find_node_at_path(&tree.root, &self.nav.view_root, &tree.root_path)?;
        Some((node, self.nav.view_root.clone()))
    }

    /// Get the parent node of the current view root (for Miller columns).
    pub(super) fn get_parent_node(&self) -> Option<&gravityfile_core::FileNode> {
        let tree = self.tree.as_ref()?;
        let parent_path = self.nav.view_root.parent()?.to_path_buf();

        // First, check if parent is within the main tree
        if parent_path.starts_with(&tree.root_path) || parent_path == tree.root_path {
            return Self::find_node_at_path(&tree.root, &parent_path, &tree.root_path);
        }

        // If we're at the tree root and have a cached parent, use that
        if self.nav.view_root == tree.root_path
            && let Some(cached) = &self.cached_parent_tree
        {
            return Some(&cached.root);
        }

        None
    }

    /// Get the current directory name for highlighting in parent column.
    pub(super) fn get_current_dir_name(&self) -> Option<String> {
        self.nav
            .view_root
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
    }

    /// Cycle to the next sort mode and apply sorting.
    pub(super) fn cycle_sort_mode(&mut self) {
        self.sort_mode = self.sort_mode.next();
        self.apply_sort();
    }

    /// Reverse the current sort direction.
    pub(super) fn reverse_sort_mode(&mut self) {
        self.sort_mode = self.sort_mode.reverse();
        self.apply_sort();
    }

    /// Display `tree`, ordered by the current sort mode. Every new tree goes
    /// through here so a chosen order survives rescans and navigation.
    pub(super) fn install_tree(&mut self, tree: gravityfile_core::FileTree) {
        self.install_shared_tree(Arc::new(tree));
    }

    /// [`Self::install_tree`] for a tree that is already shared, such as a
    /// cached scan. It is only copied when the sort order has to change.
    pub(super) fn install_shared_tree(&mut self, mut tree: Arc<gravityfile_core::FileTree>) {
        if self.sort_mode != SortMode::SizeDescending {
            Self::sort_node_tree(&mut Arc::make_mut(&mut tree).root, self.sort_mode);
        }
        self.tree = Some(tree);
    }

    /// Order a subtree that just arrived from a scan, listing or cache.
    pub(super) fn order_new_subtree(node: &mut gravityfile_core::FileNode, mode: SortMode) {
        // Scans and listings already arrive in the default order.
        if mode != SortMode::SizeDescending {
            Self::sort_node_tree(node, mode);
        }
    }

    /// Switch every size between disk usage and file lengths. The tree keeps
    /// both measures, so this re-totals it in place without rescanning, and
    /// later scans and listings use the same measure.
    pub(super) fn toggle_size_mode(&mut self) {
        self.apparent_size = !self.apparent_size;
        let apparent = self.apparent_size;
        let remeasure = |tree: &mut gravityfile_core::FileTree| {
            let count_hard_links = tree.config.count_hard_links;
            tree.remeasure(apparent, count_hard_links);
        };
        if let Some(tree) = &mut self.tree {
            remeasure(Arc::make_mut(tree));
        }
        for tree in self
            .scanned_cache
            .iter_mut()
            .flat_map(|cache| cache.values_mut())
        {
            remeasure(Arc::make_mut(tree));
        }
        if let Some(parent) = &mut self.cached_parent_tree {
            remeasure(parent);
        }
        self.apply_sort();
        let measure = if apparent {
            "apparent sizes"
        } else {
            "disk usage"
        };
        self.operation_message = Some((true, format!("Showing {measure}")));
    }

    /// Apply the current sort mode to the file tree.
    ///
    /// Sorting moves rows, so each layout's cursor follows its entry, and the
    /// preview is shown for the entry the cursor is on now.
    pub(super) fn apply_sort(&mut self) {
        let memo = self.capture_selection();
        if let Some(ref mut tree) = self.tree {
            Self::sort_node_tree(&mut Arc::make_mut(tree).root, self.sort_mode);
        }
        self.restore_selection(memo);
    }

    /// Compare two entries as `mode` orders them.
    pub(super) fn compare_entries(
        mode: SortMode,
        a: &gravityfile_core::FileNode,
        b: &gravityfile_core::FileNode,
    ) -> std::cmp::Ordering {
        (match mode {
            SortMode::SizeDescending => b.size.cmp(&a.size),
            SortMode::SizeAscending => a.size.cmp(&b.size),
            SortMode::NameAscending => a.compare_name(b),
            SortMode::NameDescending => b.compare_name(a),
            SortMode::ModifiedDescending => b.timestamps.modified.cmp(&a.timestamps.modified),
            SortMode::ModifiedAscending => a.timestamps.modified.cmp(&b.timestamps.modified),
            SortMode::CountDescending => b.children.len().cmp(&a.children.len()),
            SortMode::CountAscending => a.children.len().cmp(&b.children.len()),
        })
        .then_with(|| a.compare_name(b))
    }

    /// Put the directories on the way down to `target`'s parent back in
    /// `mode`'s order, after a change re-sorted them by size.
    pub(super) fn resort_ancestors(
        root: &mut gravityfile_core::FileNode,
        root_path: &Path,
        target: &Path,
        mode: SortMode,
    ) {
        let Some(parent) = target.parent() else {
            return;
        };
        let Ok(relative) = parent.strip_prefix(root_path) else {
            return;
        };
        let mut node = root;
        node.children
            .sort_by(|a, b| Self::compare_entries(mode, a, b));
        for component in relative.components() {
            let std::path::Component::Normal(name) = component else {
                return;
            };
            let Some(child) = node
                .children
                .iter_mut()
                .find(|child| child.file_name() == name)
            else {
                return;
            };
            child
                .children
                .sort_by(|a, b| Self::compare_entries(mode, a, b));
            node = child;
        }
    }

    /// Sort a tree using one child iterator per depth instead of recursive calls.
    pub(super) fn sort_node_tree(node: &mut gravityfile_core::FileNode, mode: SortMode) {
        let compare = |a: &gravityfile_core::FileNode, b: &gravityfile_core::FileNode| {
            Self::compare_entries(mode, a, b)
        };
        node.children.sort_by(compare);
        let mut stack = vec![node.children.iter_mut()];
        while let Some(children) = stack.last_mut() {
            let Some(child) = children.next() else {
                stack.pop();
                continue;
            };
            child.children.sort_by(compare);
            stack.push(child.children.iter_mut());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::harness::Harness;
    use super::super::state::View;
    use crate::test_support::{directory, file};
    use crate::ui::TreemapView;

    /// A treemap over `children` in an 80x24 terminal, drawn once.
    async fn treemap_over(children: Vec<gravityfile_core::FileNode>) -> Harness {
        let mut harness = Harness::scanned_sized(80, 24).await;
        let root_path = harness.root().to_path_buf();
        let tree = Arc::make_mut(harness.app.tree.as_mut().unwrap());
        tree.root = directory("root", children);
        harness.app.nav.view_root = root_path;
        harness.app.view = View::Treemap;
        harness.app.view_changed();
        harness.draw();
        harness
    }

    /// The rectangles the last frame drew.
    fn drawn(harness: &Harness) -> Vec<crate::ui::TreemapRect> {
        let app = &harness.app;
        let (node, path) = app.get_view_root_node().unwrap();
        TreemapView::new(node, &path, &app.theme, &app.marked, &app.clipboard)
            .calculate_rects(app.treemap_area.get())
    }

    #[tokio::test]
    async fn every_selectable_treemap_item_is_on_screen() {
        // Children [a:100, c:50, empty.txt:0]: j j used to land on a child the
        // layout dropped, and Space marked it without highlighting anything.
        let mut harness =
            treemap_over(vec![file("a", 100), file("c", 50), file("empty.txt", 0)]).await;
        assert_eq!(harness.app.cached_treemap_len, 3);
        harness.press("jj").await;
        let selected = harness.selected().unwrap();
        assert_eq!(selected, harness.path("empty.txt"));
        let tiles = drawn(&harness);
        assert_eq!(tiles[harness.app.nav.treemap_state.selected].path, selected);
        let area = tiles[2].rect;
        assert!(area.width >= 2 && area.height >= 1);
    }

    #[tokio::test]
    async fn treemap_selection_stays_on_drawn_tiles_when_children_do_not_fit() {
        let children: Vec<_> = (0..400u64)
            .map(|i| file(&format!("f{i:03}"), 5_000_000 / (i + 1).pow(2)))
            .chain((0..30).map(|i| file(&format!("z{i:02}"), 0)))
            .collect();
        let total = children.len();
        let mut harness = treemap_over(children).await;
        let tiles = drawn(&harness);
        assert!(tiles.len() < total);
        assert_eq!(harness.app.cached_treemap_len, tiles.len());

        // Walking to the end, and jumping there, never leaves the drawn tiles,
        // and the selected path is the tile that is highlighted.
        harness.press("G").await;
        let last = harness.app.nav.treemap_state.selected;
        assert_eq!(last, tiles.len() - 1);
        harness.press("jjjj<pagedown>").await;
        assert_eq!(harness.app.nav.treemap_state.selected, last);
        for (index, tile) in tiles.iter().enumerate() {
            harness.app.nav.treemap_state.selected = index;
            assert_eq!(harness.selected(), Some(tile.path.clone()));
        }
        let area = harness.app.treemap_area.get();
        assert!(tiles.iter().all(|t| area.intersection(t.rect) == t.rect));
    }

    #[tokio::test]
    async fn a_resize_keeps_the_treemap_selection_on_a_drawn_tile() {
        let children: Vec<_> = (0..300u64)
            .map(|i| file(&format!("f{i:03}"), 5_000_000 / (i + 1).pow(2)))
            .collect();
        let mut harness = treemap_over(children).await;
        harness.press("G").await;
        let wide = harness.app.nav.treemap_state.selected;
        harness.terminal.backend_mut().resize(40, 12);
        harness.draw();
        let narrow = drawn(&harness).len();
        assert!(narrow < wide + 1);
        assert_eq!(harness.app.cached_treemap_len, narrow);
        assert!(harness.app.nav.treemap_state.selected < narrow);
    }
}
