//! The mouse. Every frame records what is clickable where (see
//! [`crate::ui::hit`]), so a click acts on whatever was drawn under it: rows
//! in any pane, tabs, the breadcrumb, key hints, scrollbars and dialogs.
//!
//! - Click selects; double click opens; Ctrl- or Alt-click marks.
//! - Right click opens the context menu for the row under the pointer.
//! - The wheel scrolls the pane under the pointer.
//! - Dragging a scrollbar scrolls its list; middle click closes a tab.

use std::path::PathBuf;

use crossterm::event::KeyModifiers;

use super::App;
use super::state::{AppMode, View};
use crate::event::{KeyAction, MouseAction};
use crate::ui::hit::{Pane, Target};

/// Rows the wheel moves per notch.
const WHEEL_ROWS: usize = 3;

impl App {
    /// Handle a mouse action with the modifier keys held at the time.
    pub(super) fn handle_mouse_action(&mut self, action: MouseAction, modifiers: KeyModifiers) {
        if let MouseAction::Hover { x, y } = action {
            self.hover_at(x, y);
            return;
        }
        // Releasing the button ends a drag, in any mode.
        if matches!(action, MouseAction::DragEnd) {
            self.dragging = None;
            return;
        }
        match self.mode {
            AppMode::Normal | AppMode::Visual => self.handle_explorer_mouse(action, modifiers),
            AppMode::ThemePicker => self.handle_theme_picker_mouse(action),
            AppMode::Menu => self.handle_menu_mouse(action),
            AppMode::Help => match action {
                MouseAction::ScrollUp { .. } => {
                    self.help_scroll = self.help_scroll.saturating_sub(WHEEL_ROWS)
                }
                MouseAction::ScrollDown { .. } => {
                    self.help_scroll =
                        (self.help_scroll + WHEEL_ROWS).min(self.help_max_scroll.get())
                }
                MouseAction::Click { .. } | MouseAction::RightClick { .. } => {
                    self.mode = AppMode::Normal
                }
                _ => {}
            },
            _ => self.handle_dialog_mouse(action),
        }
    }

    /// Remember what the pointer is over, redrawing only when that changes.
    fn hover_at(&mut self, x: u16, y: u16) {
        let hovered = self
            .hits
            .hit(x, y)
            .filter(|(_, target)| {
                !matches!(
                    target,
                    Target::Pane(_) | Target::Backdrop | Target::Scrollbar { .. }
                )
            })
            .map(|(area, _)| area);
        if hovered != self.hover.get() {
            self.hover.set(hovered);
            self.needs_redraw = true;
        }
    }

    /// Dialogs with buttons: a click on a button presses its key, and a
    /// click outside a dialog that can be dismissed dismisses it.
    fn handle_dialog_mouse(&mut self, action: MouseAction) {
        let MouseAction::Click { x, y } = action else {
            return;
        };
        if let Some(Target::Key(key)) = self.hits.at(x, y) {
            self.dispatch_key_event(key.event());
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
                    Some(Target::Key(key)) => self.dispatch_key_event(key.event()),
                    Some(Target::Backdrop) | None => self.close_theme_picker(false),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// The views, with no dialog open.
    fn handle_explorer_mouse(&mut self, action: MouseAction, modifiers: KeyModifiers) {
        match action {
            MouseAction::ScrollUp { x, y } | MouseAction::ScrollDown { x, y } => {
                let down = matches!(action, MouseAction::ScrollDown { .. });
                self.wheel(self.hits.pane_at(x, y), down);
            }
            MouseAction::Click { x, y } => {
                let Some(target) = self.hits.at(x, y) else {
                    return;
                };
                let mark = modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
                self.click(target, y, mark);
            }
            MouseAction::DoubleClick { x, y } => match self.hits.at(x, y) {
                Some(target @ (Target::Row { .. } | Target::DuplicateRow { .. })) => {
                    self.click(target.clone(), y, false);
                    self.open_row(&target);
                }
                Some(target) => self.click(target, y, false),
                None => {}
            },
            // A right click on a row selects it and offers what can be done
            // to it; on the list's empty space, what can be done here.
            // Elsewhere (the parent column, a preview, the bars) it does
            // nothing, as there is nothing there to act on.
            MouseAction::RightClick { x, y } => match self.hits.at(x, y) {
                Some(
                    target @ (Target::Row {
                        pane: Pane::Tree | Pane::MillerCurrent | Pane::Treemap,
                        ..
                    }
                    | Target::Row {
                        pane: Pane::Duplicates | Pane::Age | Pane::Errors,
                        ..
                    }
                    | Target::DuplicateRow { .. }),
                ) => {
                    self.click(target.clone(), y, false);
                    self.open_context_menu(x, y, Some(target));
                }
                Some(target @ Target::Pane(Pane::Tree | Pane::MillerCurrent)) => {
                    self.open_context_menu(x, y, Some(target));
                }
                _ => {}
            },
            MouseAction::MiddleClick { x, y } => {
                if let Some(Target::DirTab(index)) = self.hits.at(x, y)
                    && self.tab_manager.switch(&mut self.nav, index)
                {
                    self.after_tab_switch();
                    self.handle_action(KeyAction::CloseDirTab);
                }
            }
            MouseAction::DragTo { x: _, y } => {
                if let Some(Target::Scrollbar { pane, track }) = self.dragging.clone() {
                    self.scroll_to(pane, track, y);
                }
            }
            _ => {}
        }
    }

    /// Act on a single left click on `target`, at row `y`; with `mark`, a
    /// row is marked as well as selected.
    fn click(&mut self, target: Target, y: u16, mark: bool) {
        match target {
            Target::ViewTab(view) => self.switch_view(view),
            Target::DirTab(index) => {
                if self.tab_manager.switch(&mut self.nav, index) {
                    self.after_tab_switch();
                }
            }
            Target::Crumb(dir) => self.open_crumb(dir),
            Target::Key(key) => self.dispatch_key_event(key.event()),
            Target::Scrollbar { pane, track } => {
                self.dragging = Some(Target::Scrollbar { pane, track });
                self.scroll_to(pane, track, y);
            }
            Target::Row { pane, index } => {
                match pane {
                    Pane::MillerParent => return self.open_parent_row(index),
                    Pane::MillerPreview => return self.open_preview_row(index),
                    _ => self.select_row(pane, index),
                }
                if mark {
                    self.toggle_mark();
                }
            }
            Target::DuplicateRow { group, item } => {
                self.duplicates_state.selected_group = group;
                self.duplicates_state.selected_in_group.insert(group, item);
                if mark {
                    self.toggle_mark();
                }
            }
            Target::Pane(_) | Target::Item(_) | Target::Backdrop => {}
        }
    }

    /// A double click on a row opens it: a directory is entered and a file
    /// opened; in the duplicates list a group opens or closes.
    fn open_row(&mut self, target: &Target) {
        match target {
            Target::Row {
                pane: Pane::Tree | Pane::MillerCurrent,
                ..
            } => self.enter_selected(),
            Target::Row {
                pane: Pane::Treemap | Pane::Age,
                ..
            } => self.handle_action(KeyAction::DrillDown),
            Target::DuplicateRow { item: 0, .. } => self.duplicates_state.toggle_expand(),
            _ => {}
        }
    }

    /// Show `view`, as the view keys do.
    pub(super) fn switch_view(&mut self, view: View) {
        if self.view == view {
            return;
        }
        self.view = view;
        if self.view == View::Treemap {
            self.update_cached_treemap_len();
            self.nav.treemap_state.reset();
        }
        self.maybe_start_analysis_for_view();
    }

    /// Go to a directory in the breadcrumb, selecting the entry that leads
    /// back to where the view was.
    fn open_crumb(&mut self, dir: PathBuf) {
        let here = self.nav.view_root.clone();
        if dir == here {
            return;
        }
        let child = here
            .strip_prefix(&dir)
            .ok()
            .and_then(|rest| rest.components().next())
            .map(|first| dir.join(first.as_os_str()));
        self.go_to_selecting(dir, child);
    }

    /// A click in the Miller parent column: the directory being viewed goes
    /// back; any other entry is shown selected in the parent directory.
    fn open_parent_row(&mut self, index: usize) {
        let Some(parent) = self.nav.view_root.parent().map(PathBuf::from) else {
            return;
        };
        let Some(name) = self
            .get_parent_node()
            .and_then(|node| node.children.get(index))
            .map(|child| child.file_name().to_os_string())
        else {
            return;
        };
        if self.nav.view_root.file_name() == Some(name.as_os_str()) {
            self.go_back();
        } else {
            self.navigate_to_search_result(&parent.join(name));
        }
    }

    /// A click in the Miller preview of a directory enters it with the
    /// clicked entry selected.
    fn open_preview_row(&mut self, index: usize) {
        let Some((node, path)) = self.get_view_root_node() else {
            return;
        };
        let Some(dir) = node.children.get(self.nav.miller_state.selected) else {
            return;
        };
        let Some(child) = dir.children.get(index) else {
            return;
        };
        let target = path.join(dir.file_name()).join(child.file_name());
        self.navigate_to_search_result(&target);
    }

    /// Put the cursor on row `index` of `pane`.
    fn select_row(&mut self, pane: Pane, index: usize) {
        match pane {
            Pane::Tree => {
                self.nav.tree_state.selected = index.min(self.cached_tree_len.saturating_sub(1))
            }
            Pane::MillerCurrent => {
                self.nav.miller_state.selected =
                    index.min(self.cached_miller_len.saturating_sub(1));
                self.update_preview();
            }
            Pane::Treemap => {
                self.nav.treemap_state.selected =
                    index.min(self.cached_treemap_len.saturating_sub(1))
            }
            Pane::Age => self.selected_stale_dir = index,
            Pane::Errors => {
                self.selected_warning = index.min(self.warning_count().saturating_sub(1))
            }
            _ => {}
        }
    }

    /// The number of rows a pane's scrollbar stands for.
    fn pane_len(&self, pane: Pane) -> usize {
        match pane {
            Pane::Tree => self.cached_tree_len,
            Pane::MillerCurrent => self.cached_miller_len,
            Pane::Errors => self.warning_count(),
            Pane::Age => self.get_filtered_stale_dirs().map_or(0, |dirs| dirs.len()),
            _ => 0,
        }
    }

    /// Move a pane's cursor to the place a scrollbar position stands for.
    fn scroll_to(&mut self, pane: Pane, track: ratatui::layout::Rect, y: u16) {
        let index = crate::ui::hit::scrollbar_index(track, y, self.pane_len(pane));
        self.select_row(pane, index);
    }

    /// The wheel over `pane` (or anywhere, when `None`): previews scroll,
    /// lists move their cursor.
    fn wheel(&mut self, pane: Option<Pane>, down: bool) {
        match pane {
            Some(Pane::MillerPreview | Pane::Preview) => {
                let step = super::constants::PREVIEW_SCROLL_STEP;
                self.scroll_preview(if down { step } else { -step });
            }
            // The parent column only gives context, and the bars do not
            // scroll.
            Some(Pane::MillerParent) | None => {}
            Some(_) => {
                for _ in 0..WHEEL_ROWS {
                    if down {
                        self.move_down();
                    } else {
                        self.move_up();
                    }
                }
            }
        }
    }

    /// Absolute screen row of the first list item, as last drawn.
    #[cfg(test)]
    pub(super) fn estimated_list_top_row(&self) -> u16 {
        self.list_rows.get().y
    }
}
