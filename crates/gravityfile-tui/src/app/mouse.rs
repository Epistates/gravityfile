//! Mouse input: clicks, scrolling and double-clicks on rows.

use super::App;
use super::state::{AppMode, LayoutMode, View};
use crate::event::MouseAction;
use crate::ui::hit::Target;

impl App {
    /// Handle a mouse action.
    pub(super) fn handle_mouse_action(&mut self, action: MouseAction) {
        match self.mode {
            AppMode::Normal => self.handle_explorer_mouse(action),
            AppMode::ThemePicker => self.handle_theme_picker_mouse(action),
            _ => {}
        }
    }

    /// The theme picker: a click previews a theme, a double click keeps it,
    /// the wheel moves through them and a click outside undoes the preview.
    fn handle_theme_picker_mouse(&mut self, action: MouseAction) {
        let Some(picker) = &self.theme_picker else {
            return;
        };
        let selected = picker.selected;
        let last = picker.names.len().saturating_sub(1);
        match action {
            MouseAction::ScrollUp { .. } => self.preview_theme(selected.saturating_sub(1)),
            MouseAction::ScrollDown { .. } => self.preview_theme((selected + 1).min(last)),
            MouseAction::Click { x, y } | MouseAction::DoubleClick { x, y } => {
                match self.hits.at(x, y) {
                    Some(Target::Item(index)) => {
                        self.preview_theme(index);
                        if matches!(action, MouseAction::DoubleClick { .. }) {
                            self.close_theme_picker(true);
                        }
                    }
                    Some(Target::Backdrop) | None => self.close_theme_picker(false),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// The explorer and the other views, with no dialog open.
    fn handle_explorer_mouse(&mut self, action: MouseAction) {
        // Store the last content area dimensions for hit testing
        // In a real implementation, we would track the rendered areas from the last frame
        // For now, we implement basic scroll wheel and click functionality

        // The wheel over the Miller preview scrolls the preview.
        if let MouseAction::ScrollUp { x, .. } | MouseAction::ScrollDown { x, .. } = action
            && self.view == View::Explorer
            && self.layout_mode == LayoutMode::Miller
            && x >= self.preview_area.get().x
        {
            let step = super::constants::PREVIEW_SCROLL_STEP;
            let delta = if matches!(action, MouseAction::ScrollUp { .. }) {
                -step
            } else {
                step
            };
            self.scroll_preview(delta);
            return;
        }

        match action {
            MouseAction::ScrollUp { .. } => {
                // Scroll up - move selection up
                match self.view {
                    View::Explorer => {
                        for _ in 0..3 {
                            self.move_up();
                        }
                    }
                    View::Duplicates => {
                        // Collect group info to avoid borrow issues
                        let group_info: Vec<usize> = self
                            .get_filtered_duplicates()
                            .map(|(filtered, _)| filtered.iter().map(|g| g.paths.len()).collect())
                            .unwrap_or_default();
                        let group_count = group_info.len();
                        for _ in 0..3 {
                            self.duplicates_state
                                .move_up(group_count, |i| group_info.get(i).copied().unwrap_or(0));
                        }
                    }
                    View::Age => {
                        for _ in 0..3 {
                            if self.selected_stale_dir > 0 {
                                self.selected_stale_dir -= 1;
                            }
                        }
                    }
                    View::Errors => {
                        for _ in 0..3 {
                            if self.selected_warning > 0 {
                                self.selected_warning -= 1;
                            }
                        }
                    }
                    View::Treemap => {
                        for _ in 0..3 {
                            self.nav.treemap_state.move_prev();
                        }
                    }
                }
            }
            MouseAction::ScrollDown { .. } => {
                // Scroll down - move selection down
                match self.view {
                    View::Explorer => {
                        for _ in 0..3 {
                            self.move_down();
                        }
                    }
                    View::Duplicates => {
                        // Collect group info to avoid borrow issues
                        let group_info: Vec<usize> = self
                            .get_filtered_duplicates()
                            .map(|(filtered, _)| filtered.iter().map(|g| g.paths.len()).collect())
                            .unwrap_or_default();
                        let group_count = group_info.len();
                        for _ in 0..3 {
                            self.duplicates_state.move_down(group_count, |i| {
                                group_info.get(i).copied().unwrap_or(0)
                            });
                        }
                    }
                    View::Age => {
                        let max = self
                            .get_filtered_stale_dirs()
                            .map(|dirs| dirs.len().saturating_sub(1))
                            .unwrap_or(0);
                        for _ in 0..3 {
                            if self.selected_stale_dir < max {
                                self.selected_stale_dir += 1;
                            }
                        }
                    }
                    View::Errors => {
                        let max = self.warning_count().saturating_sub(1);
                        for _ in 0..3 {
                            if self.selected_warning < max {
                                self.selected_warning += 1;
                            }
                        }
                    }
                    View::Treemap => {
                        for _ in 0..3 {
                            self.nav.treemap_state.move_next(self.cached_treemap_len);
                        }
                    }
                }
            }
            MouseAction::Click { x, y } if self.view == View::Explorer => {
                if let Some(index) = self.row_at(x, y) {
                    match self.layout_mode {
                        LayoutMode::Tree => self.nav.tree_state.selected = index,
                        LayoutMode::Miller => {
                            self.nav.miller_state.selected = index;
                            self.update_preview();
                        }
                    }
                }
            }
            MouseAction::DoubleClick { x, y } if self.view == View::Explorer => {
                // Double-click to enter directory
                if let Some(index) = self.row_at(x, y) {
                    match self.layout_mode {
                        LayoutMode::Tree => self.nav.tree_state.selected = index,
                        LayoutMode::Miller => self.nav.miller_state.selected = index,
                    }
                    self.enter_selected();
                }
            }
            MouseAction::RightClick { x, y } if self.view == View::Explorer => {
                // Right-click to toggle mark
                if let Some(index) = self.row_at(x, y) {
                    match self.layout_mode {
                        LayoutMode::Tree => self.nav.tree_state.selected = index,
                        LayoutMode::Miller => self.nav.miller_state.selected = index,
                    }
                    self.toggle_mark();
                }
            }
            _ => {}
        }
    }

    /// The row of the explorer's list under a screen position, if it is on a
    /// row that exists. Borders, the details panel, other columns and the
    /// footer are not rows.
    fn row_at(&self, x: u16, y: u16) -> Option<usize> {
        let rows = self.list_rows.get();
        if !rows.contains(ratatui::layout::Position::new(x, y)) {
            return None;
        }
        let (offset, len) = match self.layout_mode {
            LayoutMode::Tree => (self.nav.tree_state.offset, self.cached_tree_len),
            LayoutMode::Miller => (self.nav.miller_state.offset, self.cached_miller_len),
        };
        let index = offset + usize::from(y - rows.y);
        (index < len).then_some(index)
    }

    /// Absolute screen row of the first list item, as last drawn.
    #[cfg(test)]
    pub(super) fn estimated_list_top_row(&self) -> u16 {
        self.list_rows.get().y
    }
}
