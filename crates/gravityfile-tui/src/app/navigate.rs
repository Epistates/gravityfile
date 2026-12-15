//! Moving between directories.
//!
//! Every change of the viewed directory goes through [`App::enter`],
//! [`App::go_back`], [`App::go_to`] or [`App::place`]. They keep the tab's
//! history, every layout's selection and the state derived from the view in
//! step, so no caller has to remember which caches to refresh.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gravityfile_core::{FileNode, FileTree};

use super::state::{
    AppMode, Arrival, LayoutMode, Listed, ListingFor, PendingReach, ReachStage, Resolved, View,
    Visit,
};
use super::{App, quick_list_with_settings};
use crate::ui::{TreeState, TreeView};

/// Where each layout's cursor was, as entries; see [`App::capture_selection`].
pub(super) struct SelectionMemo {
    tree: Option<PathBuf>,
    miller: Option<PathBuf>,
    treemap: Option<PathBuf>,
}

impl SelectionMemo {
    /// Follow entries that were renamed (or whose directory was), so a cursor
    /// on one stays on it under its new name.
    pub(super) fn after_renames(mut self, renames: &[(PathBuf, PathBuf)]) -> Self {
        for path in [&mut self.tree, &mut self.miller, &mut self.treemap]
            .into_iter()
            .flatten()
        {
            for (from, to) in renames {
                if let Ok(rest) = path.strip_prefix(from) {
                    *path = to.join(rest);
                    break;
                }
            }
        }
        self
    }
}

/// Replace each directory in `node`'s children that has a finished scan in
/// `cache` with that scan, so its sizes and contents show at once.
fn merge_cached_scans(
    cache: &HashMap<PathBuf, Arc<FileTree>>,
    node: &mut FileNode,
    node_path: &Path,
) {
    for child in &mut node.children {
        if child.is_dir()
            && let Some(cached) = cache.get(&node_path.join(child.file_name()))
        {
            *child = cached.root.clone();
        }
    }
}

impl App {
    /// Go into `dir`, recording the current place so going back returns to
    /// it. Selects `select` there; without one, entering a place that was
    /// left by going back resumes it, and anywhere else starts at the top.
    pub(super) fn enter(&mut self, dir: PathBuf, select: Option<PathBuf>) {
        self.supersede_reach();
        let origin = self.current_visit();
        self.enter_from(origin, dir, select);
    }

    /// Go to `dir` from anywhere: a bookmark, a typed path or a search.
    /// A directory outside the current tree is listed, and scanned when
    /// scanning on startup is enabled, replacing the tree.
    pub(super) fn go_to(&mut self, dir: PathBuf) {
        self.go_to_selecting(dir, None);
    }

    /// Go to `dir` as [`App::go_to`] does, then select `select` there.
    pub(super) fn go_to_selecting(&mut self, dir: PathBuf, select: Option<PathBuf>) {
        let origin = self.current_visit();
        self.reach(dir, true, Arrival::GoTo { origin, select });
    }

    fn enter_from(&mut self, origin: Visit, dir: PathBuf, select: Option<PathBuf>) {
        if dir == origin.dir {
            if select.is_some() {
                self.place(dir, select);
            }
            return;
        }
        self.load_children(&dir);
        let resumed = match self.nav.forward.iter().rposition(|visit| visit.dir == dir) {
            Some(index) => {
                let visit = self.nav.forward.remove(index);
                self.nav.forward.truncate(index);
                Some(visit)
            }
            None => {
                self.nav.forward.clear();
                None
            }
        };
        self.nav.back.push(origin);
        let select = select.or_else(|| {
            let visit = resumed?;
            self.nav.tree_state.expanded = visit.expanded;
            visit.selected
        });
        self.place(dir, select);
    }

    /// Return to the previous place. With no history, go up to the parent
    /// directory, beyond the scan root if need be, selecting the directory
    /// just left.
    pub(super) fn go_back(&mut self) {
        let current = self.current_visit();
        if let Some(visit) = self.nav.back.last().cloned() {
            self.reach(visit.dir.clone(), false, Arrival::Back { visit, current });
            return;
        }
        let Some(parent) = self.nav.view_root.parent().map(Path::to_path_buf) else {
            return;
        };
        let left = self.nav.view_root.clone();
        self.reach(parent, false, Arrival::Up { left, current });
    }

    /// Finish a navigation whose destination `dir` is now in the tree.
    fn arrive(&mut self, dir: PathBuf, then: Arrival) {
        match then {
            Arrival::GoTo { origin, select } => self.enter_from(origin, dir, select),
            Arrival::Back { visit, current } => {
                if self
                    .nav
                    .back
                    .last()
                    .is_some_and(|last| last.dir == visit.dir)
                {
                    self.nav.back.pop();
                }
                self.nav.forward.push(current);
                self.nav.tree_state.expanded = visit.expanded;
                self.place(dir, visit.selected);
            }
            Arrival::Up { left, current } => {
                self.nav.tree_state.collapse(&left);
                self.nav.forward.push(current);
                self.place(dir, Some(left));
            }
            Arrival::Tab => self.place(dir, None),
        }
    }

    /// Return to the scan root, forgetting the history.
    pub(super) fn go_to_root(&mut self) {
        self.supersede_reach();
        self.nav.back.clear();
        self.nav.forward.clear();
        self.place(self.path.clone(), None);
    }

    /// Enter the selected directory in the active layout or the treemap.
    pub(super) fn enter_selected(&mut self) {
        let Some(path) = self.get_selected_path() else {
            return;
        };
        let is_dir = self
            .tree
            .as_ref()
            .and_then(|tree| tree.find(&path))
            .is_some_and(FileNode::is_dir);
        if !is_dir {
            return;
        }
        if path == self.nav.view_root {
            self.nav.tree_state.expand(&path);
            self.update_cached_tree_len();
            return;
        }
        self.enter(path, None);
    }

    /// Go to a search result: into a directory, or to a file's directory
    /// with the file selected.
    pub(super) fn navigate_to_search_result(&mut self, target: &Path) {
        let is_dir = self
            .tree
            .as_ref()
            .and_then(|tree| tree.find(target))
            .is_some_and(FileNode::is_dir);
        if is_dir {
            self.enter(target.to_path_buf(), None);
        } else if let Some(parent) = target.parent() {
            self.enter(parent.to_path_buf(), Some(target.to_path_buf()));
        }
    }

    /// Switch between the tree and Miller layouts, keeping the selected
    /// entry selected. Miller lists one directory's children, so an entry
    /// deeper in the tree moves the view to its directory.
    pub(super) fn toggle_layout(&mut self) {
        let selected = self.get_selected_path();
        self.layout_mode = self.layout_mode.toggle();
        if self.layout_mode == LayoutMode::Miller
            && let Some(parent) = selected.as_deref().and_then(Path::parent)
            && parent != self.nav.view_root
            && parent.starts_with(&self.nav.view_root)
        {
            self.nav.view_root = parent.to_path_buf();
        }
        self.select_entry(selected.as_deref());
        self.view_changed();
    }

    /// Bring everything up to date after another tab became active. A tab
    /// whose directory has since been removed moves to its nearest surviving
    /// ancestor; one outside the current scan has its directory listed and
    /// scanned, as going there would.
    pub(super) fn after_tab_switch(&mut self) {
        let outside_scan = self
            .tree
            .as_ref()
            .is_some_and(|tree| !self.nav.view_root.starts_with(&tree.root_path));
        self.supersede_reach();
        if outside_scan {
            let dir = self.nav.view_root.clone();
            self.reach(dir, true, Arrival::Tab);
        } else {
            self.leave_vanished_view();
        }
        self.view_changed();
    }

    /// Move off a viewed directory that no longer exists in the tree, to its
    /// nearest surviving ancestor.
    pub(super) fn leave_vanished_view(&mut self) {
        let Some(tree) = &self.tree else {
            return;
        };
        let mut view = self.nav.view_root.clone();
        while !tree.find(&view).is_some_and(FileNode::is_dir) {
            if !view.pop() || !view.starts_with(&tree.root_path) {
                view = tree.root_path.clone();
                break;
            }
        }
        if view != self.nav.view_root {
            self.place(view, None);
        }
    }

    /// Show `dir` without touching the history, selecting `select` there or
    /// the first entry.
    pub(super) fn place(&mut self, dir: PathBuf, select: Option<PathBuf>) {
        self.supersede_reach();
        self.nav.view_root = dir;
        self.nav.tree_state.expand(&self.nav.view_root);
        self.select_entry(select.as_deref());
        self.view_changed();
    }

    /// The current place, to come back to.
    fn current_visit(&self) -> Visit {
        let selected = matches!(self.view, View::Explorer | View::Treemap)
            .then(|| self.get_selected_path())
            .flatten();
        Visit {
            dir: self.nav.view_root.clone(),
            selected,
            expanded: self.nav.tree_state.expanded.clone(),
        }
    }

    /// The tree layout's row showing `target`, if it is visible.
    pub(super) fn tree_row_of(&self, target: &Path) -> Option<usize> {
        let (node, root) = self.get_view_root_node()?;
        TreeView::new(node, &root, &self.theme, &self.marked, &self.clipboard)
            .position(&self.nav.tree_state, target)
    }

    /// The name of the viewed directory's child that is or contains `target`.
    fn child_name_of<'a>(&self, target: &'a Path) -> Option<&'a std::ffi::OsStr> {
        target
            .strip_prefix(&self.nav.view_root)
            .ok()?
            .components()
            .next()
            .map(|component| component.as_os_str())
    }

    /// Miller's index of the viewed directory's child that is or contains
    /// `target`.
    pub(super) fn child_index_of(&self, target: &Path) -> Option<usize> {
        let (node, _) = self.get_view_root_node()?;
        let name = self.child_name_of(target)?;
        node.children
            .iter()
            .position(|child| child.file_name() == name)
    }

    /// The treemap's index of the viewed directory's child that is or
    /// contains `target`.
    pub(super) fn treemap_index_of(&self, target: &Path) -> Option<usize> {
        let (node, _) = self.get_view_root_node()?;
        let name = self.child_name_of(target)?;
        Self::treemap_order(node)
            .iter()
            .position(|child| child.file_name() == name)
    }

    /// Select `target` in every layout, or the first entry where it is not
    /// shown. The tree selects its row; Miller and the treemap select the
    /// viewed directory's child that is or contains it.
    pub(super) fn select_entry(&mut self, target: Option<&Path>) {
        let (row, child, area) = match target {
            Some(target) => (
                self.tree_row_of(target),
                self.child_index_of(target),
                self.treemap_index_of(target),
            ),
            None => (None, None, None),
        };
        self.nav.tree_state.selected = row.unwrap_or(0);
        self.nav.tree_state.offset = 0;
        self.nav.miller_state.selected = child.unwrap_or(0);
        self.nav.miller_state.offset = 0;
        self.nav.treemap_state.selected = area.unwrap_or(0);
    }

    /// What each layout's cursor is on, as entries rather than rows. Rows
    /// move when the listing changes (a scan finishing, a rename, a re-sort);
    /// the entry is what the person was pointing at.
    pub(super) fn capture_selection(&self) -> SelectionMemo {
        SelectionMemo {
            tree: self.tree_cursor_path(),
            miller: self.miller_cursor_path(),
            treemap: self.get_selected_treemap_child().map(|(_, path)| path),
        }
    }

    /// Put each layout's cursor back on the entry it was on, or leave it at
    /// its row (kept in range) where that entry is gone. Keeps visual
    /// selection anchored to the same entry and brings the preview and the
    /// derived state up to date.
    pub(super) fn restore_selection(&mut self, memo: SelectionMemo) {
        if let Some(row) = memo.tree.as_deref().and_then(|path| self.tree_row_of(path)) {
            self.nav.tree_state.selected = row;
        }
        if let Some(index) = memo
            .miller
            .as_deref()
            .and_then(|path| self.child_index_of(path))
        {
            self.nav.miller_state.selected = index;
        }
        if let Some(index) = memo
            .treemap
            .as_deref()
            .and_then(|path| self.treemap_index_of(path))
        {
            self.nav.treemap_state.selected = index;
        }
        self.view_changed();
        self.reanchor_visual();
    }

    /// Find a visual selection's anchor again after the rows moved, and end
    /// the selection if its anchor is gone: marking whichever entries now sit
    /// between the old row numbers would mark files that were never shown as
    /// selected.
    fn reanchor_visual(&mut self) {
        let Some(anchor) = self
            .visual_state
            .as_ref()
            .and_then(|state| state.anchor_path.clone())
        else {
            return;
        };
        let (index, cursor) = match self.layout_mode {
            LayoutMode::Tree => (self.tree_row_of(&anchor), self.nav.tree_state.selected),
            LayoutMode::Miller => (
                self.child_index_of(&anchor).filter(|_| {
                    // Miller anchors are the viewed directory's own children.
                    anchor.parent() == Some(self.nav.view_root.as_path())
                }),
                self.nav.miller_state.selected,
            ),
        };
        match (index, &mut self.visual_state) {
            (Some(index), Some(state)) => {
                state.anchor = index;
                state.cursor = cursor;
            }
            _ => {
                self.visual_state = None;
                if self.mode == AppMode::Visual {
                    self.mode = AppMode::Normal;
                }
                self.operation_message = Some((
                    false,
                    "Visual selection ended: its start was removed".into(),
                ));
            }
        }
    }

    /// Bring what depends on the view up to date: row counts, selections
    /// kept in range and on screen, the Miller parent column and the preview.
    pub(super) fn view_changed(&mut self) {
        self.nav.tree_state.expand(&self.nav.view_root);
        self.update_cached_tree_len();
        self.update_cached_miller_len();
        self.update_cached_treemap_len();
        let clamp =
            |selected: &mut usize, len: usize| *selected = (*selected).min(len.saturating_sub(1));
        clamp(&mut self.nav.tree_state.selected, self.cached_tree_len);
        clamp(&mut self.nav.miller_state.selected, self.cached_miller_len);
        clamp(
            &mut self.nav.treemap_state.selected,
            self.cached_treemap_len,
        );
        // A list that shrank can leave its scroll position past the new end,
        // which would draw nothing.
        let height = self.viewport_height.max(1);
        let scroll =
            |offset: &mut usize, len: usize| *offset = (*offset).min(len.saturating_sub(height));
        scroll(&mut self.nav.tree_state.offset, self.cached_tree_len);
        scroll(&mut self.nav.miller_state.offset, self.cached_miller_len);
        self.nav.tree_state.ensure_visible(self.viewport_height);
        self.nav.miller_state.ensure_visible(self.viewport_height);
        // Duplicate groups and stale directories are indexed by position, and
        // another directory (or a new analysis) lists different ones.
        if self.duplicates_state.scope.as_deref() != Some(self.nav.view_root.as_path()) {
            self.duplicates_state.reset();
            self.duplicates_state.scope = Some(self.nav.view_root.clone());
            self.selected_stale_dir = 0;
        }
        if self.layout_mode == LayoutMode::Miller {
            self.update_cached_parent();
        }
        self.update_preview();
        self.needs_redraw = true;
    }

    /// The treemap's order: largest first, then by name.
    pub(super) fn treemap_order(node: &FileNode) -> Vec<&FileNode> {
        let mut children: Vec<&FileNode> = node.children.iter().collect();
        children.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.compare_name(b)));
        children
    }

    /// Load `dir`'s entries if the tree has it without them, as a quick
    /// listing does for directories it has not opened yet.
    pub(super) fn load_children(&mut self, dir: &Path) {
        // A snapshot is the whole record; the filesystem is not consulted.
        if self.snapshot.is_some() {
            return;
        }
        let unloaded = self
            .tree
            .as_ref()
            .and_then(|tree| tree.find(dir))
            .is_some_and(|node| node.is_dir() && node.children.is_empty());
        if unloaded {
            self.lazy_load_directory(dir);
        }
    }

    /// Make sure `dir` is in the tree, then finish the navigation with
    /// `then`. When it is not, the tree is replaced with a listing of `dir`,
    /// keeping a finished scan so its sizes show when coming back, and `scan`
    /// starts scanning it if scanning on startup is enabled. The listing runs
    /// on the blocking pool, so a stalled mount cannot freeze the interface:
    /// the navigation is pending until it arrives, and a newer one (or Esc)
    /// replaces it. A directory that cannot be listed changes nothing.
    fn reach(&mut self, dir: PathBuf, scan: bool, then: Arrival) {
        self.supersede_reach();
        let loaded = self
            .tree
            .as_ref()
            .and_then(|tree| tree.find(&dir))
            .is_some_and(FileNode::is_dir);
        if loaded {
            self.arrive(dir, then);
            return;
        }
        if self.snapshot.is_some() {
            self.operation_message = Some((
                false,
                format!(
                    "{} is outside the snapshot",
                    gravityfile_core::escape_filename(dir.as_os_str())
                ),
            ));
            self.needs_redraw = true;
            self.abandon_arrival(&then);
            return;
        }
        // A finished scan of this very directory needs no listing.
        let cached = self
            .scanned_cache
            .as_mut()
            .and_then(|cache| cache.remove(&dir));
        if let Some(cached) = cached {
            let root = self.replace_tree(cached, true, false);
            self.arrive(root, then);
            return;
        }
        self.reach_seq += 1;
        let id = self.reach_seq;
        self.pending_reach = Some(PendingReach {
            id,
            dir: dir.clone(),
            stage: ReachStage::Listing {
                scan,
                then: Box::new(then),
            },
        });
        self.needs_redraw = true;
        self.request_listing(dir, ListingFor::Reach(id));
    }

    /// Drop the navigation that is waiting on the filesystem, because
    /// another has taken its place.
    pub(super) fn supersede_reach(&mut self) {
        if self.pending_reach.take().is_some() {
            self.needs_redraw = true;
        }
    }

    /// Esc: stop waiting for the navigation in progress.
    pub(super) fn cancel_reach(&mut self) {
        let Some(pending) = self.pending_reach.take() else {
            return;
        };
        if let ReachStage::Listing { then, .. } = &pending.stage {
            self.abandon_arrival(then);
        }
        self.operation_message = Some((
            true,
            format!(
                "Cancelled opening {}",
                gravityfile_core::escape_filename(pending.dir.as_os_str())
            ),
        ));
        self.needs_redraw = true;
    }

    /// A tab was activated before its place could be shown: until it can,
    /// it shows the scan root rather than a directory the tree lacks.
    fn abandon_arrival(&mut self, then: &Arrival) {
        if matches!(then, Arrival::Tab) {
            self.place(self.path.clone(), None);
        }
    }

    /// Put the finished navigation request `id` in place, or report why it
    /// failed. A request that was replaced or cancelled is ignored.
    fn finish_reach(&mut self, id: u64, listing: Result<Box<gravityfile_core::FileTree>, String>) {
        let Some(pending) = self.pending_reach.take_if(|pending| pending.id == id) else {
            return;
        };
        let ReachStage::Listing { scan, then } = pending.stage else {
            return;
        };
        self.needs_redraw = true;
        match listing {
            Ok(listing) => {
                let root = self.replace_tree(Arc::new(*listing), false, scan);
                self.arrive(root, *then);
            }
            Err(error) => {
                self.error = Some(error);
                self.abandon_arrival(&then);
            }
        }
    }

    /// Make `tree`, which is a full scan when `full`, the tree shown. The
    /// old one is kept for coming back if it was a full scan, and a scan
    /// under way for it carries on in the background. Returns the new root.
    fn replace_tree(
        &mut self,
        tree: Arc<gravityfile_core::FileTree>,
        full: bool,
        scan: bool,
    ) -> PathBuf {
        if let Some(tree) = &self.tree
            && self.has_full_scan
            && let Some(cache) = &mut self.scanned_cache
        {
            cache.insert(tree.root_path.clone(), Arc::clone(tree));
        }
        let root = tree.root_path.clone();
        let resumed = self.move_scan_aside(&root);
        self.path = root.clone();
        self.install_shared_tree(tree);
        self.nav.tree_state = TreeState::new(root.clone());
        self.duplicates = None;
        self.age_report = None;
        self.has_full_scan = full;
        if scan && self.scan_on_startup && !resumed {
            self.start_scan();
        }
        root
    }

    /// Resolve `work` (which turns what the user typed into a directory)
    /// on the blocking pool, then go there. Like a listing, it is pending
    /// until it answers, and a newer navigation or Esc replaces it.
    pub(super) fn resolve_then_go(
        &mut self,
        shown: PathBuf,
        work: impl FnOnce() -> Result<PathBuf, String> + Send + 'static,
    ) {
        self.reach_seq += 1;
        let id = self.reach_seq;
        self.pending_reach = Some(PendingReach {
            id,
            dir: shown,
            stage: ReachStage::Resolving,
        });
        self.needs_redraw = true;
        let run = move || Resolved { id, result: work() };
        // Without a runtime there is no loop to report to; resolve in place.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.finish_resolve(run());
            return;
        };
        self.resolves_in_flight += 1;
        let sender = self.resolve_tx.clone();
        runtime.spawn_blocking(move || {
            let _ = sender.send(run());
        });
    }

    /// Go to a resolved path, unless the request was replaced meanwhile.
    pub(super) fn finish_resolve(&mut self, resolved: Resolved) {
        let current = self.pending_reach.take_if(|pending| {
            pending.id == resolved.id && matches!(pending.stage, ReachStage::Resolving)
        });
        if current.is_none() {
            return;
        }
        self.needs_redraw = true;
        match resolved.result {
            Ok(path) => self.go_to(path),
            Err(error) => self.error = Some(error),
        }
    }

    /// Load the entries of a directory the tree has without them, off the UI
    /// thread: a finished scan of it that is kept is copied in (with its
    /// sizes), otherwise it is listed. A full scan replaces either with
    /// accurate data.
    pub(super) fn lazy_load_directory(&mut self, path: &Path) {
        if self.tree.is_none() {
            return;
        }
        // The directory shows as loading until the result arrives, and a
        // result that no longer applies is dropped: see `finish_listing`.
        self.request_listing(path.to_path_buf(), ListingFor::Children);
    }

    /// List `dir` on the blocking pool, unless that listing is already
    /// running; the result arrives through the run loop.
    pub(super) fn request_listing(&mut self, dir: PathBuf, purpose: ListingFor) {
        if !self.listings.insert((purpose, dir.clone())) {
            return;
        }
        let settings = self.user_settings.clone();
        let apparent = self.apparent_size;
        // Cached scans replace the listing's directories with copies of the
        // scanned subtrees, which is as slow as the tree is big: done here,
        // on the blocking pool, rather than when the listing arrives.
        let mut cache = (purpose != ListingFor::Children)
            .then(|| self.scanned_cache.clone())
            .flatten();
        // Replacing the tree keeps a finished scan of it, which the new
        // listing shows if it lists the directory that holds it.
        if matches!(purpose, ListingFor::Reach(_))
            && self.has_full_scan
            && let (Some(cache), Some(tree)) = (&mut cache, &self.tree)
        {
            cache.insert(tree.root_path.clone(), Arc::clone(tree));
        }
        // A finished scan of the directory itself is copied rather than
        // listed, ordered as the explorer shows it.
        let sort_mode = self.sort_mode;
        let scanned = (purpose == ListingFor::Children)
            .then(|| self.scanned_cache.as_ref().and_then(|c| c.get(&dir)))
            .flatten()
            .map(Arc::clone);
        let list = move || {
            if let Some(scanned) = scanned {
                // The nodes own their children, so this is a deep copy.
                let mut copy = FileTree::clone(&scanned);
                Self::sort_node_tree(&mut copy.root, sort_mode);
                return Listed {
                    dir,
                    purpose,
                    result: Ok(Box::new(copy)),
                    scanned: Some(sort_mode),
                    apparent,
                };
            }
            let result = quick_list_with_settings(&dir, &settings, apparent)
                .map(|mut listing| {
                    if let Some(cache) = &cache {
                        let root = listing.root_path.clone();
                        merge_cached_scans(cache, &mut listing.root, &root);
                    }
                    Box::new(listing)
                })
                .map_err(|error| format!("Cannot list {}: {error}", dir.display()));
            Listed {
                dir,
                purpose,
                result,
                scanned: None,
                apparent,
            }
        };
        // Without a runtime there is no loop to report to; list in place.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.finish_listing(list());
            return;
        };
        let sender = self.listing_tx.clone();
        runtime.spawn_blocking(move || {
            let _ = sender.send(list());
        });
    }

    /// Put a finished listing in place if it still applies: the directory is
    /// still unread, or the scan root still has that parent. A scan that
    /// finished meanwhile has newer data, so a stale listing is dropped.
    pub(super) fn finish_listing(&mut self, mut listed: Listed) {
        self.listings.remove(&(listed.purpose, listed.dir.clone()));
        // The measure was toggled while this ran: bring the listing along.
        if listed.apparent != self.apparent_size
            && let Ok(listing) = &mut listed.result
        {
            let count_hard_links = listing.config.count_hard_links;
            listing.remeasure(self.apparent_size, count_hard_links);
        }
        if let ListingFor::Reach(id) = listed.purpose {
            self.finish_reach(id, listed.result);
            return;
        }
        let mut listing = match listed.result {
            Ok(listing) => *listing,
            Err(error) => {
                match listed.purpose {
                    ListingFor::Children => self.error = Some(error),
                    ListingFor::Parent | ListingFor::Reach(_) => {}
                }
                return;
            }
        };
        match listed.purpose {
            ListingFor::Reach(_) => {}
            ListingFor::Children => {
                let sort_mode = self.sort_mode;
                let memo = self.capture_selection();
                let Some(tree) = &mut self.tree else {
                    return;
                };
                let root_path = tree.root_path.clone();
                let tree = Arc::make_mut(tree);
                let Some(node) = Self::find_node_mut(&mut tree.root, &listed.dir, &root_path)
                else {
                    return;
                };
                if !node.is_dir() || !node.children.is_empty() {
                    return;
                }
                if let Some(ordered) = listed.scanned {
                    // Replace the node (preserves all scan data), in the
                    // order chosen since the copy was ordered, if it changed.
                    *node = listing.root;
                    if ordered != sort_mode {
                        Self::sort_node_tree(node, sort_mode);
                    }
                } else {
                    node.children = std::mem::take(&mut listing.root.children);
                    Self::order_new_subtree(node, sort_mode);
                }
                // New rows can shift the selection; keep the same entry.
                self.restore_selection(memo);
            }
            ListingFor::Parent => {
                let current = self.tree.as_ref().is_some_and(|tree| {
                    self.nav.view_root == tree.root_path
                        && tree.root_path.parent() == Some(listed.dir.as_path())
                });
                if current {
                    self.cached_parent_tree = Some(listing);
                    self.needs_redraw = true;
                }
            }
        }
    }

    /// Find a mutable reference to a node by path.
    pub(super) fn find_node_mut<'a>(
        node: &'a mut gravityfile_core::FileNode,
        target: &Path,
        current_path: &Path,
    ) -> Option<&'a mut gravityfile_core::FileNode> {
        let relative = target.strip_prefix(current_path).ok()?;
        let mut found = node;
        for component in relative.components() {
            let std::path::Component::Normal(name) = component else {
                return None;
            };
            found = found
                .children
                .iter_mut()
                .find(|child| child.file_name() == name)?;
        }
        Some(found)
    }

    /// Update the cached parent tree for Miller columns display.
    /// Called when navigating to ensure the parent column can be shown.
    pub(super) fn update_cached_parent(&mut self) {
        // Only the scan root needs a parent from outside the tree, and a
        // snapshot has nothing outside it.
        let parent = self
            .tree
            .as_ref()
            .filter(|tree| self.snapshot.is_none() && self.nav.view_root == tree.root_path)
            .and_then(|tree| tree.root_path.parent())
            .map(Path::to_path_buf);
        let Some(parent) = parent else {
            self.cached_parent_tree = None;
            return;
        };
        // Keep showing the same parent while it is listed again, but never a
        // previous location's.
        if !self
            .cached_parent_tree
            .as_ref()
            .is_some_and(|cached| cached.root_path == parent)
        {
            self.cached_parent_tree = None;
        }
        self.request_listing(parent, ListingFor::Parent);
    }

    /// Change directory within the loaded scan tree. Leading `/` is scan-root relative.
    pub(super) fn cd_to_path(&mut self, target: &str) {
        if target == "/" || target == "~" {
            self.go_to_root();
            return;
        }
        if target == ".." {
            self.go_back();
            return;
        }
        let Some(tree) = &self.tree else {
            self.error = Some("Cannot change directory: no directory tree is loaded".into());
            return;
        };
        let mut target_path = if target.starts_with('/') {
            self.path.clone()
        } else {
            self.nav.view_root.clone()
        };
        for component in Path::new(target.trim_start_matches('/')).components() {
            match component {
                std::path::Component::CurDir => {}
                std::path::Component::Normal(name) => target_path.push(name),
                std::path::Component::ParentDir => {
                    if target_path == self.path || !target_path.starts_with(&self.path) {
                        self.error =
                            Some("Cannot change directory: path leaves the scan root".into());
                        return;
                    }
                    target_path.pop();
                }
                _ => {
                    self.error = Some("Cannot change directory: unsupported path prefix".into());
                    return;
                }
            }
        }
        let Some(node) = Self::find_node_at_path(&tree.root, &target_path, &tree.root_path) else {
            self.error = Some(format!(
                "Directory is not in the loaded tree: {}",
                target_path.display()
            ));
            return;
        };
        if !node.is_dir() {
            self.error = Some(format!("Not a directory: {}", target_path.display()));
            return;
        }
        self.enter(target_path, None);
    }
}
