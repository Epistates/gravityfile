//! Fuzzy search over the scanned tree.

use std::path::PathBuf;

use gravityfile_core::{FileNode, NodeKind};

use super::App;
use super::state::AppMode;
use crate::search::{EntryKind, SearchEntry};

impl App {
    /// Start fuzzy search mode.
    pub(super) fn start_search(&mut self) {
        // Populate search paths from the current tree
        self.search_state.activate();
        self.update_search_paths();
        self.mode = AppMode::Search;
    }

    /// Update search paths from the selected subtree, preserving preorder ranking.
    pub(super) fn update_search_paths(&mut self) {
        let tree = self.tree.clone();
        let view_root = self.nav.view_root.clone();
        let key = tree
            .as_ref()
            .map(|tree| crate::search::IndexKey::new(tree, &view_root));
        // The index of this tree and directory is still good: opening search
        // again must not walk millions of nodes to rebuild what it has.
        if key
            .as_ref()
            .is_some_and(|key| self.search_state.has_index_for(key))
        {
            return;
        }
        self.search_state.build_paths_for(key, move |cancelled| {
            tree.as_ref().map_or_else(Vec::new, |tree| {
                Self::collect_search_paths(tree, &view_root, cancelled)
            })
        });
    }

    /// The index entry for `node`, found at `path`.
    fn search_entry(node: &FileNode, path: PathBuf, display: String) -> SearchEntry {
        SearchEntry {
            path,
            display,
            kind: match node.kind {
                NodeKind::File { .. } => EntryKind::File,
                NodeKind::Directory { .. } => EntryKind::Directory,
                NodeKind::Symlink { .. } => EntryKind::Symlink,
                NodeKind::Other => EntryKind::Other,
            },
            size: node.size,
            modified: node.timestamps.modified,
        }
    }

    pub(super) fn collect_search_paths(
        tree: &gravityfile_core::FileTree,
        view_root: &std::path::Path,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Vec<SearchEntry> {
        let Some(root) =
            Self::find_node_at_path_while(&tree.root, view_root, &tree.root_path, || {
                !cancelled.load(std::sync::atomic::Ordering::Relaxed)
            })
        else {
            return Vec::new();
        };
        let mut paths = Vec::new();
        let mut current_path = view_root.to_path_buf();
        paths.push(Self::search_entry(root, current_path.clone(), ".".into()));
        // One iterator per depth avoids recursive calls and a width-sized stack
        // of allocated paths for directories with millions of children.
        let mut stack = vec![root.children.iter()];
        while let Some(children) = stack.last_mut() {
            if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                return Vec::new();
            }
            if let Some(child) = children.next() {
                current_path.push(child.file_name());
                let display = gravityfile_core::escape_filename(
                    current_path
                        .strip_prefix(view_root)
                        .expect("search traversal stays inside its selected subtree")
                        .as_os_str(),
                )
                .into_owned();
                paths.push(Self::search_entry(child, current_path.clone(), display));
                stack.push(child.children.iter());
            } else {
                stack.pop();
                current_path.pop();
            }
        }
        paths
    }

    /// Handle key input during search mode.
    pub(super) fn handle_search_input(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::{KeyCode, KeyModifiers};

        match (key.code, key.modifiers) {
            // Cancel search
            (KeyCode::Esc, _) => {
                self.search_state.deactivate();
                self.mode = AppMode::Normal;
            }
            // Execute search (navigate to selected)
            (KeyCode::Enter, _) => {
                if self.search_state.is_searching() {
                    return;
                }
                if let Some(result) = self.search_state.selected_result() {
                    let target_path = result.path.clone();
                    self.navigate_to_search_result(&target_path);
                }
                self.search_state.deactivate();
                self.mode = AppMode::Normal;
            }
            // Navigation in results
            (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::CONTROL) => {
                self.search_state.move_up();
            }
            (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::CONTROL) => {
                self.search_state.move_down();
            }
            // Cycle search mode
            (KeyCode::Tab, _) => {
                self.search_state.cycle_mode();
            }
            // Cursor movement
            (KeyCode::Left, _) => {
                self.search_state.move_cursor_left();
            }
            (KeyCode::Right, _) => {
                self.search_state.move_cursor_right();
            }
            (KeyCode::Home, _) | (KeyCode::Char('a'), KeyModifiers::CONTROL) => {
                self.search_state.move_cursor_start();
            }
            (KeyCode::End, _) | (KeyCode::Char('e'), KeyModifiers::CONTROL) => {
                self.search_state.move_cursor_end();
            }
            // Delete
            (KeyCode::Backspace, _) => {
                self.search_state.delete_char_before();
            }
            (KeyCode::Delete, _) => {
                self.search_state.delete_char_at();
            }
            // Clear line
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                self.search_state.clear_query();
            }
            // Type character
            (KeyCode::Char(c), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                self.search_state.insert_char(c);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::harness::Harness;
    use crate::search::IndexKey;

    #[tokio::test]
    async fn reopening_search_reuses_the_index_until_the_tree_changes() {
        let mut harness = Harness::scanned().await;
        harness.press("/").await;
        harness.press("<esc>").await;
        let key = |harness: &Harness| {
            IndexKey::new(
                harness.app.tree.as_ref().unwrap(),
                &harness.app.nav.view_root,
            )
        };
        assert!(harness.app.search_state.has_index_for(&key(&harness)));

        // Opening again finds the index ready: nothing is rebuilt.
        harness.app.start_search();
        assert!(!harness.app.search_state.is_searching());
        harness.app.search_state.deactivate();

        // Any change to the tree, even in place, makes the index stale.
        Arc::make_mut(harness.app.tree.as_mut().unwrap()).root.size += 1;
        assert!(!harness.app.search_state.has_index_for(&key(&harness)));
        harness.app.start_search();
        assert!(harness.app.search_state.is_searching());
        harness.settle().await;
        assert!(harness.app.search_state.has_index_for(&key(&harness)));
    }

    #[tokio::test]
    async fn another_directory_is_another_index() {
        let mut harness = Harness::scanned().await;
        harness.press("/").await;
        harness.press("<esc>").await;
        harness.select("src").await;
        harness.press("<enter>").await;
        harness.app.start_search();
        assert!(harness.app.search_state.is_searching());
    }

    #[tokio::test]
    async fn the_search_list_says_when_it_is_cut_off_and_keeps_long_paths_readable() {
        let mut harness = Harness::scanned_sized(100, 30).await;
        harness.press("/e").await;
        let first = harness.app.search_state.results[0].clone();
        harness.app.search_state.results = vec![first; 1000];
        let screen = harness.draw();
        assert!(screen.contains("/1000+]"), "{screen}");

        // A path longer than the list is wide keeps the end that names the file.
        let mut long = harness.app.search_state.results[0].clone();
        long.display = format!("{}/needle.rs", "deep/".repeat(40));
        long.matched_indices = vec![long.display.chars().count() - 9];
        harness.app.search_state.results = vec![long];
        let screen = harness.draw();
        assert!(screen.contains("…eep/deep/"), "{screen}");
        assert!(screen.contains("/needle.rs"), "{screen}");
    }
}
