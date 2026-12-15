//! What the pointer is over: each frame records the screen regions that
//! respond to the mouse, and a click asks for the topmost one under it.
//!
//! Drawing and hit testing share the layout this way, so a click always lands
//! on what was drawn where it fell, whatever the terminal size.

use std::cell::RefCell;
use std::path::PathBuf;

use ratatui::layout::{Position, Rect};

use crate::app::state::View;
use crate::keymap::Key;

/// A list on screen whose rows can be clicked and scrolled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Tree,
    MillerParent,
    MillerCurrent,
    /// A directory's listing shown as the Miller preview.
    MillerPreview,
    /// The text, image or file listing in the preview.
    Preview,
    Duplicates,
    Age,
    Errors,
    Treemap,
    Help,
}

/// Something that responds to the pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The area behind an open dialog, which closes it.
    Backdrop,
    /// A view tab: Explorer, Duplicates and so on.
    ViewTab(View),
    /// A directory tab, by index.
    DirTab(usize),
    /// A directory in the breadcrumb.
    Crumb(PathBuf),
    /// A pane as a whole, for the wheel.
    Pane(Pane),
    /// A row of a pane, by its index in the whole list.
    Row { pane: Pane, index: usize },
    /// A row of the duplicates list: a group's header (`item` 0) or one of
    /// its files.
    DuplicateRow { group: usize, item: usize },
    /// A pane's scrollbar; `track` is the bar's area, so a click or drag
    /// position maps to a place in the list.
    Scrollbar { pane: Pane, track: Rect },
    /// A key hint: a click presses its key.
    Key(Key),
    /// A row of the open menu, picker or dialog list.
    Item(usize),
}

/// The regions drawn this frame, in drawing order.
#[derive(Debug, Default)]
pub struct HitMap {
    regions: RefCell<Vec<(Rect, Target)>>,
}

impl HitMap {
    /// Forget the last frame's regions.
    pub fn clear(&self) {
        self.regions.borrow_mut().clear();
    }

    /// Record a region. Later regions sit on top of earlier ones.
    pub fn add(&self, area: Rect, target: Target) {
        if !area.is_empty() {
            self.regions.borrow_mut().push((area, target));
        }
    }

    /// The topmost target at a screen position.
    pub fn at(&self, x: u16, y: u16) -> Option<Target> {
        self.hit(x, y).map(|(_, target)| target)
    }

    /// The topmost target at a screen position, with its region.
    pub fn hit(&self, x: u16, y: u16) -> Option<(Rect, Target)> {
        let position = Position::new(x, y);
        self.regions
            .borrow()
            .iter()
            .rev()
            .find(|(area, _)| area.contains(position))
            .cloned()
    }

    /// The topmost pane under a position, from its rows, its scrollbar or the
    /// pane itself, for the wheel.
    pub fn pane_at(&self, x: u16, y: u16) -> Option<Pane> {
        let position = Position::new(x, y);
        self.regions
            .borrow()
            .iter()
            .rev()
            .filter(|(area, _)| area.contains(position))
            .find_map(|(_, target)| match target {
                Target::Pane(pane) | Target::Row { pane, .. } | Target::Scrollbar { pane, .. } => {
                    Some(*pane)
                }
                _ => None,
            })
    }

    /// The area last recorded for a target.
    #[cfg(test)]
    pub fn area_of(&self, target: &Target) -> Option<Rect> {
        self.regions
            .borrow()
            .iter()
            .rev()
            .find(|(_, recorded)| recorded == target)
            .map(|(area, _)| *area)
    }

    /// The topmost recorded region whose target matches.
    #[cfg(test)]
    pub fn hit_where(&self, matches: impl Fn(&Target) -> bool) -> Option<(Rect, Target)> {
        self.regions
            .borrow()
            .iter()
            .rev()
            .find(|(_, target)| matches(target))
            .cloned()
    }
}

/// The list index a scrollbar position stands for: the track's top is the
/// first row and its bottom the last.
pub fn scrollbar_index(track: Rect, y: u16, len: usize) -> usize {
    if len <= 1 || track.height <= 1 {
        return 0;
    }
    let along = y.saturating_sub(track.y).min(track.height - 1);
    let fraction = f64::from(along) / f64::from(track.height - 1);
    ((fraction * (len - 1) as f64).round() as usize).min(len - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_topmost_region_wins_and_empty_regions_are_ignored() {
        let hits = HitMap::default();
        hits.add(Rect::new(0, 0, 10, 10), Target::Pane(Pane::Tree));
        hits.add(
            Rect::new(2, 2, 3, 1),
            Target::Row {
                pane: Pane::Tree,
                index: 4,
            },
        );
        hits.add(Rect::new(2, 2, 0, 0), Target::Backdrop);
        assert_eq!(
            hits.at(3, 2),
            Some(Target::Row {
                pane: Pane::Tree,
                index: 4
            })
        );
        assert_eq!(hits.at(9, 9), Some(Target::Pane(Pane::Tree)));
        assert_eq!(hits.at(10, 0), None);
        assert_eq!(hits.pane_at(3, 2), Some(Pane::Tree));
        hits.clear();
        assert_eq!(hits.at(3, 2), None);
    }

    #[test]
    fn a_scrollbar_maps_its_ends_to_the_ends_of_the_list() {
        let track = Rect::new(0, 5, 1, 11);
        assert_eq!(scrollbar_index(track, 5, 101), 0);
        assert_eq!(scrollbar_index(track, 15, 101), 100);
        assert_eq!(scrollbar_index(track, 10, 101), 50);
        assert_eq!(scrollbar_index(track, 99, 101), 100);
        assert_eq!(scrollbar_index(track, 0, 101), 0);
        assert_eq!(scrollbar_index(track, 9, 1), 0);
    }
}
