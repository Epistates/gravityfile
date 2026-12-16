//! Treemap visualization for disk usage.
//!
//! Implements a squarified treemap algorithm for displaying file system
//! sizes in a space-filling rectangular layout.

use std::collections::HashSet;
use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph, Widget};

use gravityfile_core::FileNode;

use crate::app::state::{ClipboardMode, ClipboardState};
use crate::theme::Theme;
use crate::ui::fit_to_width;

/// State for the treemap view.
#[derive(Debug, Clone, Default)]
pub struct TreemapState {
    /// Currently selected rectangle index.
    pub selected: usize,
    /// Hover highlight index (from mouse).
    pub hover: Option<usize>,
}

impl TreemapState {
    /// Move selection to next rectangle.
    pub fn move_next(&mut self, count: usize) {
        self.selected = self.selected.saturating_add(1).min(count.saturating_sub(1));
    }

    /// Move selection to previous rectangle.
    pub fn move_prev(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Reset selection.
    pub fn reset(&mut self) {
        self.selected = 0;
        self.hover = None;
    }
}

/// A rectangle in the treemap with associated data.
#[derive(Debug, Clone)]
pub struct TreemapRect {
    /// Path to the file/directory.
    pub path: PathBuf,
    /// Name for display.
    pub name: String,
    /// Size in bytes.
    pub size: u64,
    /// Whether this is a directory.
    pub is_dir: bool,
    /// Calculated rectangle.
    pub rect: Rect,
}

/// Terminal cells are about twice as tall as they are wide. Layout works in
/// units where a cell is 1 wide and this many tall, so "square" tiles look square.
const CELL_ASPECT: f64 = 2.0;
/// The smallest tile the widget can draw (border plus one more column, one row).
const MIN_TILE_WIDTH: u16 = 2;
const MIN_TILE_HEIGHT: u16 = 1;
/// Cells a tile is given at least, whatever its size.
const MIN_TILE_CELLS: f64 = 3.0;
/// The "+N more" tile is given at most this much weight per unit of what is
/// drawn, about 30% of the region.
const MAX_OVERFLOW_RATIO: f64 = 0.43;
/// Cells each unmeasured child gets in the strip they share.
const UNMEASURED_CELLS: usize = 12;
/// Rows that strip needs at least, so a tile has a label and a size line.
const UNMEASURED_MIN_ROWS: u16 = 3;
/// Shortest area that still has room for the strip.
const UNMEASURED_MIN_AREA_HEIGHT: u16 = 9;

fn drawable(rect: Rect) -> bool {
    rect.width >= MIN_TILE_WIDTH && rect.height >= MIN_TILE_HEIGHT
}

/// The treemap's order: largest first, then by name.
fn precedes(a: &FileNode, b: &FileNode) -> std::cmp::Ordering {
    b.size.cmp(&a.size).then_with(|| a.compare_name(b))
}

/// The `limit` first children in treemap order, in that order. Costs
/// `O(n + limit log limit)` rather than sorting every child.
fn largest_children(children: &[FileNode], limit: usize) -> Vec<&FileNode> {
    let mut items: Vec<&FileNode> = children.iter().collect();
    if limit < items.len() {
        items.select_nth_unstable_by(limit, |a, b| precedes(a, b));
        items.truncate(limit);
    }
    items.sort_by(|a, b| precedes(a, b));
    items
}

/// The child at position `index` in treemap order, without sorting them all.
pub(crate) fn nth_child(node: &FileNode, index: usize) -> Option<&FileNode> {
    if index >= node.children.len() {
        return None;
    }
    let mut items: Vec<&FileNode> = node.children.iter().collect();
    let (_, nth, _) = items.select_nth_unstable_by(index, |a, b| precedes(a, b));
    Some(*nth)
}

/// How many tiles are drawn, in treemap order, when `node` fills `area`.
/// Navigation is limited to these so the selection is always on screen.
/// Where each child's tile is drawn in `area`, in treemap order, so tile `i`
/// is selection index `i`.
pub(crate) fn tile_rects(node: &FileNode, area: Rect) -> Vec<Rect> {
    layout(node, area)
        .tiles
        .into_iter()
        .map(|(_, rect)| rect)
        .collect()
}

pub(crate) fn drawn_count(node: &FileNode, area: Rect) -> usize {
    layout(node, area).tiles.len()
}

/// Squarified layout of `weights` (all positive, largest first) over `area`,
/// one cell-aligned rectangle per weight. Neighbouring rectangles share their
/// edges, so together they cover the area exactly; a rectangle too small to
/// hold a cell comes back empty.
fn squarify(weights: &[f64], area: Rect) -> Vec<Rect> {
    let mut out = vec![Rect::default(); weights.len()];
    if weights.is_empty() || area.width == 0 || area.height == 0 {
        return out;
    }
    let (width, height) = (f64::from(area.width), f64::from(area.height));
    let snap = |xa: f64, ya: f64, xb: f64, yb: f64| {
        let x = |v: f64| v.round().clamp(0.0, width) as u16;
        let y = |v: f64| (v / CELL_ASPECT).round().clamp(0.0, height) as u16;
        let (xa, xb, ya, yb) = (x(xa), x(xb), y(ya), y(yb));
        Rect::new(area.x + xa, area.y + ya, xb - xa, yb - ya)
    };

    let (mut x0, mut y0) = (0.0, 0.0);
    let (x1, y1) = (width, height * CELL_ASPECT);
    let mut left: f64 = weights.iter().sum();
    let mut i = 0;
    while i < weights.len() {
        let (rw, rh) = (x1 - x0, y1 - y0);
        if rw <= 0.0 || rh <= 0.0 {
            break;
        }
        let short = rw.min(rh);
        let scale = rw * rh / left.max(f64::MIN_POSITIVE);

        // Grow the row while the worst aspect ratio in it keeps improving.
        let (mut j, mut sum, mut max, mut min, mut best) = (i, 0.0, 0.0_f64, f64::MAX, f64::MAX);
        while j < weights.len() {
            let area = weights[j] * scale;
            let (s, hi, lo) = (sum + area, max.max(area), min.min(area));
            let worst = (short * short * hi / (s * s)).max(s * s / (short * short * lo));
            if j > i && worst > best {
                break;
            }
            (sum, max, min, best) = (s, hi, lo, worst);
            j += 1;
        }

        let row = &weights[i..j];
        let row_weight: f64 = row.iter().sum();
        let last_row = j == weights.len();
        let mut cumulative = 0.0;
        if rw >= rh {
            // A strip down the left edge, its items stacked top to bottom.
            let edge = if last_row {
                x1
            } else {
                (x0 + sum / rh).min(x1)
            };
            let mut top = y0;
            for (k, weight) in row.iter().enumerate() {
                cumulative += weight;
                let bottom = if k + 1 == row.len() {
                    y1
                } else {
                    y0 + rh * cumulative / row_weight
                };
                out[i + k] = snap(x0, top, edge, bottom);
                top = bottom;
            }
            x0 = edge;
        } else {
            // A strip along the top edge, its items side by side.
            let edge = if last_row {
                y1
            } else {
                (y0 + sum / rw).min(y1)
            };
            let mut leftmost = x0;
            for (k, weight) in row.iter().enumerate() {
                cumulative += weight;
                let right = if k + 1 == row.len() {
                    x1
                } else {
                    x0 + rw * cumulative / row_weight
                };
                out[i + k] = snap(leftmost, y0, right, edge);
                leftmost = right;
            }
            y0 = edge;
        }
        left -= row_weight;
        i = j;
    }
    out
}

/// What the treemap shows for one directory.
struct Layout<'a> {
    /// Drawn tiles, in treemap order. Tile `i` is child `i` of that order, so a
    /// selection index means the same child here and in the app.
    tiles: Vec<(&'a FileNode, Rect)>,
    /// Children after the drawn ones that did not fit.
    hidden: usize,
    /// Their combined size.
    hidden_size: u64,
    /// Where the "+N more" tile sits, when it is big enough to draw.
    overflow: Option<Rect>,
}

/// Tiles for the first items of one region.
struct Fit<'a> {
    shown: Vec<(&'a FileNode, Rect)>,
    /// Items of the region (`region_count` minus these) left out.
    hidden: usize,
    overflow: Option<Rect>,
}

/// Fit as many of `items` (largest first) into `area` as can all be drawn,
/// with one more tile standing for the rest of the region's `region_count`
/// items. `total` is the weight of the whole region.
///
/// Every tile needs two cells and a tile under one cell cannot be drawn, so
/// start from the count that could fit and search down for the largest count
/// where all of them are drawable. The tiles are therefore always a prefix of
/// `items`.
fn fit<'a>(
    items: &[&'a FileNode],
    region_count: usize,
    total: f64,
    weight: impl Fn(&FileNode) -> f64,
    area: Rect,
) -> Fit<'a> {
    let mut best = Fit {
        shown: Vec::new(),
        hidden: region_count,
        overflow: None,
    };
    let cells = usize::from(area.width) * usize::from(area.height);
    if items.is_empty() || !drawable(Rect::new(0, 0, area.width, area.height)) {
        return best;
    }
    let attempt = |count: usize| {
        let sizes: Vec<f64> = items[..count].iter().map(|item| weight(item)).collect();
        let hidden = region_count - count;
        let weights = if hidden == 0 {
            sizes
        } else {
            // Not everything fits, so a long tail of small items cannot be
            // drawn to scale. Give each tile a few cells' worth, and the
            // "+N more" tile no more than its share, so the biggest items
            // stay readable.
            let rest = (total - sizes.iter().sum::<f64>()).max(0.0);
            let (mut floor, mut more) = (0.0, rest);
            for _ in 0..4 {
                let shown: f64 = sizes.iter().map(|size| size.max(floor)).sum();
                more = rest.min(MAX_OVERFLOW_RATIO * shown);
                floor = MIN_TILE_CELLS * (shown + more) / cells as f64;
            }
            let mut weights: Vec<f64> = sizes.iter().map(|size| size.max(floor)).collect();
            weights.push(more.max(floor));
            weights
        };
        let rects = squarify(&weights, area);
        rects[..count]
            .iter()
            .all(|rect| drawable(*rect))
            .then(|| Fit {
                shown: items[..count]
                    .iter()
                    .copied()
                    .zip(rects.iter().copied())
                    .collect(),
                hidden,
                overflow: (hidden > 0)
                    .then(|| rects[count])
                    .filter(|rect| drawable(*rect)),
            })
    };

    let start = items.len().min(cells * 2 / 9).max(1);
    if let Some(all) = attempt(start) {
        return all;
    }
    let (mut low, mut high) = (0, start - 1);
    while low < high {
        let mid = (low + high).div_ceil(2);
        match attempt(mid) {
            Some(found) => {
                best = found;
                low = mid;
            }
            None => high = mid - 1,
        }
    }
    best
}

/// Lay out `node`'s children in `area`: biggest first, one tile per child
/// until the area runs out, and whatever is left over as a single tile.
///
/// Children without a measured size (size 0, as in quick scans) are not
/// squeezed to nothing: they share a strip along the bottom, after everything
/// that has a size.
fn layout(node: &FileNode, area: Rect) -> Layout<'_> {
    let children = &node.children;
    let mut result = Layout {
        tiles: Vec::new(),
        hidden: children.len(),
        hidden_size: 0,
        overflow: None,
    };
    let cells = usize::from(area.width) * usize::from(area.height);
    if children.is_empty() || !drawable(Rect::new(0, 0, area.width, area.height)) {
        return result;
    }

    let positives = children.iter().filter(|child| child.size > 0).count();
    let zeros = children.len() - positives;
    let measured: f64 = children.iter().map(|child| child.size as f64).sum();
    let total_size = children
        .iter()
        .fold(0u64, |sum, child| sum.saturating_add(child.size));
    let candidates = largest_children(children, (cells / 2).max(1));
    let (sized, unsized_) = candidates.split_at(candidates.partition_point(|c| c.size > 0));
    let by_size = |child: &FileNode| child.size as f64;

    let (shown, overflow);
    if positives == 0 {
        // Nothing measured at all: equal shares.
        let all = fit(unsized_, zeros, zeros as f64, |_| 1.0, area);
        (shown, result.hidden, overflow) = (all.shown, all.hidden, all.overflow);
    } else {
        let strip = if zeros > 0 && area.height >= UNMEASURED_MIN_AREA_HEIGHT {
            (zeros * UNMEASURED_CELLS)
                .div_ceil(usize::from(area.width))
                .clamp(
                    usize::from(UNMEASURED_MIN_ROWS),
                    usize::from(area.height / 3),
                ) as u16
        } else {
            0
        };
        let mut main = fit(
            sized,
            positives,
            measured,
            by_size,
            Rect::new(area.x, area.y, area.width, area.height - strip),
        );
        let mut strip = strip;
        if main.hidden > 0 && strip > 0 {
            // No room to spare for the strip; give its rows back.
            strip = 0;
            main = fit(sized, positives, measured, by_size, area);
        }
        let mut tiles = main.shown;
        let (mut hidden, mut flow) = (main.hidden, main.overflow);
        if main.hidden == 0 && strip > 0 {
            let band = Rect::new(area.x, area.bottom() - strip, area.width, strip);
            let rest = fit(unsized_, zeros, zeros as f64, |_| 1.0, band);
            tiles.extend(rest.shown);
            (hidden, flow) = (rest.hidden, rest.overflow);
        } else {
            // Out of room: the unmeasured children come after all of these.
            hidden += zeros;
        }
        (shown, result.hidden, overflow) = (tiles, hidden, flow);
    }
    if shown.is_empty() {
        result.hidden = children.len();
        return result;
    }
    result.hidden_size = total_size.saturating_sub(
        shown
            .iter()
            .fold(0u64, |sum, (child, _)| sum.saturating_add(child.size)),
    );
    result.overflow = overflow;
    result.tiles = shown;
    result
}

/// How to draw one tile.
#[derive(Clone, Copy)]
struct TileStyle<'a> {
    rect: Rect,
    label: &'a str,
    size: u64,
    is_dir: bool,
    style: Style,
    /// Background of the selected tile.
    selected_fill: Option<Color>,
}

/// Treemap widget.
pub struct TreemapView<'a> {
    root: &'a FileNode,
    root_path: &'a PathBuf,
    theme: &'a Theme,
    marked: &'a HashSet<PathBuf>,
    clipboard: &'a ClipboardState,
    block: Option<Block<'a>>,
    /// Selected rectangle index for highlighting.
    selected: Option<usize>,
}

impl<'a> TreemapView<'a> {
    /// Create a new treemap view.
    pub fn new(
        root: &'a FileNode,
        root_path: &'a PathBuf,
        theme: &'a Theme,
        marked: &'a HashSet<PathBuf>,
        clipboard: &'a ClipboardState,
    ) -> Self {
        Self {
            root,
            root_path,
            theme,
            marked,
            clipboard,
            block: None,
            selected: None,
        }
    }

    /// Set the block (border) for the widget.
    pub fn block(mut self, block: Block<'a>) -> Self {
        self.block = Some(block);
        self
    }

    /// Set the selected rectangle index.
    pub fn selected(mut self, index: usize) -> Self {
        self.selected = Some(index);
        self
    }

    /// The rectangles drawn in `area`, in treemap order (largest first, then
    /// by name). Rectangle `i` is the `i`th child in that order, so selection
    /// indices can be used on either. Children that do not fit are left out;
    /// the widget draws them as one "+N more" tile.
    #[cfg(test)]
    pub fn calculate_rects(&self, area: Rect) -> Vec<TreemapRect> {
        layout(self.root, area)
            .tiles
            .into_iter()
            .map(|(node, rect)| self.tile(node, rect))
            .collect()
    }

    fn tile(&self, node: &FileNode, rect: Rect) -> TreemapRect {
        TreemapRect {
            path: self.root_path.join(node.file_name()),
            name: node.display_name().into_owned(),
            size: node.size,
            is_dir: node.is_dir(),
            rect,
        }
    }

    /// Draw one tile: background, border, and the label and size when they fit.
    fn draw_tile(&self, buf: &mut Buffer, tile: &TileStyle<'_>) {
        let TileStyle {
            rect,
            label,
            size,
            is_dir,
            style,
            selected_fill,
        } = *tile;
        if !drawable(rect) {
            return;
        }
        let bg_style = match selected_fill {
            Some(color) => Style::default().bg(color),
            None => Style::default().bg(self.theme.background),
        };
        buf.set_style(rect, bg_style);

        let border_char = if is_dir { '─' } else { '╌' };
        for x in rect.x..rect.right() {
            if let Some(cell) = buf.cell_mut((x, rect.y)) {
                cell.set_char(border_char);
                cell.set_style(style);
            }
        }
        for y in rect.y..rect.bottom() {
            if let Some(cell) = buf.cell_mut((rect.x, y)) {
                cell.set_char('│');
                cell.set_style(style);
            }
        }
        if let Some(cell) = buf.cell_mut((rect.x, rect.y)) {
            cell.set_char('┌');
        }
        if let Some(cell) = buf.cell_mut((rect.right() - 1, rect.y)) {
            cell.set_char('┐');
            cell.set_style(style);
        }

        // Text is written by display width: wide characters take two cells and
        // combining marks join their base instead of landing in a cell of
        // their own.
        let inner = usize::from(rect.width).saturating_sub(2);
        if rect.width >= 4 && rect.height >= 2 {
            let label = fit_to_width(label, inner);
            buf.set_stringn(
                rect.x + 1,
                rect.y + 1,
                label,
                inner,
                style.add_modifier(Modifier::BOLD),
            );
        }
        // The label is on row 1, so the size needs a third row.
        if rect.width >= 6 && rect.height >= 3 {
            buf.set_stringn(
                rect.x + 1,
                rect.y + 2,
                crate::ui::format_size(size),
                inner,
                Style::default().fg(self.theme.muted),
            );
        }
    }
}

impl Widget for TreemapView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let laid_out = layout(
            self.root,
            self.block.as_ref().map_or(area, |b| b.inner(area)),
        );
        // Handle block/border
        let inner_area = if let Some(block) = &self.block {
            let inner = block.inner(area);
            let mut block = block.clone();
            if laid_out.hidden > 0 && !laid_out.tiles.is_empty() {
                block = block.title_bottom(
                    Line::styled(
                        format!(" +{} more not shown ", laid_out.hidden),
                        Style::default().fg(self.theme.muted),
                    )
                    .right_aligned(),
                );
            }
            block.render(area, buf);
            inner
        } else {
            area
        };

        if inner_area.height == 0 || inner_area.width == 0 {
            return;
        }

        if self.root.children.is_empty() {
            let msg = Line::styled("(empty)", Style::default().fg(self.theme.muted));
            Paragraph::new(msg).render(inner_area, buf);
            return;
        }
        if laid_out.tiles.is_empty() {
            let msg = Line::styled("(too small)", Style::default().fg(self.theme.muted));
            Paragraph::new(msg).render(inner_area, buf);
            return;
        }

        // Colour by share of the directory. Quick scans can leave the
        // directory's own size at zero while its files are measured.
        let denominator = if self.root.size > 0 {
            self.root.size
        } else {
            self.root
                .children
                .iter()
                .fold(0u64, |sum, child| sum.saturating_add(child.size))
        };
        let share = |size: u64| {
            if denominator == 0 {
                0.0
            } else {
                size as f64 / denominator as f64
            }
        };

        for (idx, (node, rect)) in laid_out.tiles.iter().enumerate() {
            let tile = self.tile(node, *rect);
            let rect = tile.rect;
            let color = self.theme.size_color(share(tile.size));
            let is_marked = self.marked.contains(&tile.path);
            let is_selected = self.selected == Some(idx);

            // Base style - highlight selected with reversed colors or a distinct style
            let style = if is_selected {
                Style::default()
                    .fg(self.theme.ink_on(color))
                    .bg(color)
                    .add_modifier(Modifier::BOLD)
            } else if is_marked {
                Style::default().fg(color).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(color)
            };
            // Cut items are dimmed and copied items italic, as in the tree.
            let style = match self.clipboard.mode {
                ClipboardMode::Cut if self.clipboard.paths.contains(&tile.path) => {
                    style.add_modifier(Modifier::DIM)
                }
                ClipboardMode::Copy if self.clipboard.paths.contains(&tile.path) => {
                    style.add_modifier(Modifier::ITALIC)
                }
                _ => style,
            };
            self.draw_tile(
                buf,
                &TileStyle {
                    rect,
                    label: &tile.name,
                    size: tile.size,
                    is_dir: tile.is_dir,
                    style,
                    selected_fill: is_selected.then_some(color),
                },
            );
        }

        if let Some(rect) = laid_out.overflow {
            self.draw_tile(
                buf,
                &TileStyle {
                    rect,
                    label: &format!("+{} more", laid_out.hidden),
                    size: laid_out.hidden_size,
                    is_dir: false,
                    style: Style::default().fg(self.theme.muted),
                    selected_fill: None,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{sample_node_tree, sample_root_path};
    use ratatui::buffer::Buffer;

    fn view_over<'a>(
        root: &'a FileNode,
        root_path: &'a PathBuf,
        theme: &'a Theme,
        marked: &'a HashSet<PathBuf>,
        clipboard: &'a ClipboardState,
    ) -> TreemapView<'a> {
        TreemapView::new(root, root_path, theme, marked, clipboard)
    }

    fn rects_for(area: Rect) -> Vec<TreemapRect> {
        let root = sample_node_tree();
        let root_path = sample_root_path();
        let theme = Theme::dark();
        let marked = HashSet::new();
        let clipboard = ClipboardState::default();
        view_over(&root, &root_path, &theme, &marked, &clipboard).calculate_rects(area)
    }

    #[test]
    fn navigation_stays_within_bounds() {
        let mut state = TreemapState::default();
        state.move_prev();
        assert_eq!(state.selected, 0);
        state.move_next(4);
        state.move_next(4);
        state.move_next(4);
        state.move_next(4);
        state.move_next(4);
        assert_eq!(state.selected, 3, "clamped to the last rectangle");

        // An empty treemap must not underflow.
        let mut state = TreemapState::default();
        state.move_next(0);
        assert_eq!(state.selected, 0);
    }

    #[test]
    fn reset_clears_selection_and_hover() {
        let mut state = TreemapState {
            selected: 5,
            hover: Some(2),
        };
        state.reset();
        assert_eq!(state.selected, 0);
        assert_eq!(state.hover, None);
    }

    #[test]
    fn degenerate_inputs_produce_no_rectangles() {
        assert!(rects_for(Rect::new(0, 0, 0, 10)).is_empty());
        assert!(rects_for(Rect::new(0, 0, 10, 0)).is_empty());

        // A zero-size root has no proportions to lay out.
        let empty = FileNode::new_directory("root", crate::test_support::timestamps());
        let root_path = sample_root_path();
        let theme = Theme::dark();
        let marked = HashSet::new();
        let clipboard = ClipboardState::default();
        assert!(
            view_over(&empty, &root_path, &theme, &marked, &clipboard)
                .calculate_rects(Rect::new(0, 0, 80, 24))
                .is_empty()
        );
    }

    #[test]
    fn every_rectangle_stays_inside_the_area() {
        // A rectangle escaping the area would corrupt neighbouring widgets, or
        // panic when the buffer is indexed.
        for (x, y, width, height) in [
            (0u16, 0u16, 1u16, 1u16),
            (0, 0, 10, 4),
            (3, 2, 40, 12),
            (0, 0, 80, 24),
            (7, 5, 200, 60),
        ] {
            let area = Rect::new(x, y, width, height);
            for rect in rects_for(area) {
                assert!(
                    rect.rect.x >= area.x
                        && rect.rect.y >= area.y
                        && rect.rect.right() <= area.right()
                        && rect.rect.bottom() <= area.bottom(),
                    "{:?} escapes {area:?}",
                    rect.rect
                );
            }
        }
    }

    #[test]
    fn rectangles_within_a_row_do_not_overlap() {
        // Sibling rectangles are stacked by accumulating an offset; an
        // off-by-one there would paint one item on top of another.
        let area = Rect::new(0, 0, 80, 24);
        let rects = rects_for(area);
        for (i, a) in rects.iter().enumerate() {
            for b in rects.iter().skip(i + 1) {
                let disjoint = a.rect.right() <= b.rect.x
                    || b.rect.right() <= a.rect.x
                    || a.rect.bottom() <= b.rect.y
                    || b.rect.bottom() <= a.rect.y;
                assert!(disjoint, "{:?} overlaps {:?}", a.rect, b.rect);
            }
        }
    }

    #[test]
    fn rectangle_order_follows_size_descending() {
        let rects = rects_for(Rect::new(0, 0, 80, 24));
        let sizes: Vec<u64> = rects.iter().map(|r| r.size).collect();
        let mut sorted = sizes.clone();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(sizes, sorted, "layout must match the navigation order");
    }

    #[test]
    fn paths_are_built_under_the_root() {
        let root_path = sample_root_path();
        for rect in rects_for(Rect::new(0, 0, 80, 24)) {
            assert_eq!(rect.path.parent(), Some(root_path.as_path()));
            assert_eq!(rect.path.file_name().unwrap().to_string_lossy(), rect.name);
        }
    }

    #[test]
    fn children_whose_sizes_exceed_the_parent_do_not_hang_the_layout() {
        // Quick-scan trees report a parent size that can be smaller than the
        // sum of its children. The remaining-size subtraction must saturate
        // rather than wrap into an enormous denominator.
        let mut root = FileNode::new_directory("root", crate::test_support::timestamps());
        root.children = vec![
            crate::test_support::file("a", 1_000),
            crate::test_support::file("b", 1_000),
            crate::test_support::file("c", 1_000),
        ];
        root.size = 10; // deliberately inconsistent with the children

        let root_path = sample_root_path();
        let theme = Theme::dark();
        let marked = HashSet::new();
        let clipboard = ClipboardState::default();
        let rects = view_over(&root, &root_path, &theme, &marked, &clipboard)
            .calculate_rects(Rect::new(0, 0, 80, 24));
        assert!(!rects.is_empty());
    }

    #[test]
    fn renders_at_every_size_without_panicking() {
        let root = sample_node_tree();
        let root_path = sample_root_path();
        let theme = Theme::dark();
        let marked = HashSet::new();
        let clipboard = ClipboardState::default();

        for width in 1u16..=100 {
            for height in [1u16, 2, 3, 5, 24] {
                let area = Rect::new(0, 0, width, height);
                let mut buf = Buffer::empty(area);
                let view = view_over(&root, &root_path, &theme, &marked, &clipboard).selected(0);
                Widget::render(view, area, &mut buf);
            }
        }
    }

    #[test]
    fn an_empty_treemap_says_so() {
        let empty = FileNode::new_directory("root", crate::test_support::timestamps());
        let root_path = sample_root_path();
        let theme = Theme::dark();
        let marked = HashSet::new();
        let clipboard = ClipboardState::default();
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        Widget::render(
            view_over(&empty, &root_path, &theme, &marked, &clipboard),
            area,
            &mut buf,
        );
        let rendered: String = buf.content().iter().map(|cell| cell.symbol()).collect();
        assert!(rendered.contains("(empty)"), "{rendered}");
    }

    #[test]
    fn a_large_area_labels_its_rectangles() {
        let root = sample_node_tree();
        let root_path = sample_root_path();
        let theme = Theme::dark();
        let marked = HashSet::new();
        let clipboard = ClipboardState::default();
        let area = Rect::new(0, 0, 120, 40);
        let mut buf = Buffer::empty(area);
        Widget::render(
            view_over(&root, &root_path, &theme, &marked, &clipboard).selected(0),
            area,
            &mut buf,
        );
        let rendered: String = buf.content().iter().map(|cell| cell.symbol()).collect();
        assert!(rendered.contains("src"), "no labels drawn: {rendered}");
    }

    fn rects_of(root: &FileNode, area: Rect) -> Vec<TreemapRect> {
        let root_path = sample_root_path();
        let theme = Theme::dark();
        let marked = HashSet::new();
        let clipboard = ClipboardState::default();
        view_over(root, &root_path, &theme, &marked, &clipboard).calculate_rects(area)
    }

    fn render_text(root: &FileNode, area: Rect, selected: usize) -> String {
        let root_path = sample_root_path();
        let theme = Theme::dark();
        let marked = HashSet::new();
        let clipboard = ClipboardState::default();
        let mut buf = Buffer::empty(area);
        let view = view_over(root, &root_path, &theme, &marked, &clipboard).selected(selected);
        Widget::render(view, area, &mut buf);
        use unicode_width::UnicodeWidthStr;
        (area.y..area.bottom())
            .map(|y| {
                let mut row = String::new();
                let mut x = area.x;
                while x < area.right() {
                    let symbol = buf[(x, y)].symbol();
                    row.push_str(symbol);
                    x += symbol.width().max(1) as u16;
                }
                row
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Children sorted the way the app and the layout both order them.
    fn sorted_names(root: &FileNode) -> Vec<String> {
        let mut children: Vec<&FileNode> = root.children.iter().collect();
        children.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.compare_name(b)));
        children
            .iter()
            .map(|c| c.file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_zero_size_child_keeps_its_place_in_the_selection_order() {
        // Children [a:100, c:50, empty.txt:0]: index 2 used to be
        // `empty.txt`, which the layout dropped, so the third j highlighted nothing.
        let root = crate::test_support::directory(
            "root",
            vec![
                crate::test_support::file("a", 100),
                crate::test_support::file("c", 50),
                crate::test_support::file("empty.txt", 0),
            ],
        );
        let rects = rects_of(&root, Rect::new(0, 0, 78, 22));
        let names: Vec<_> = rects.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["a", "c", "empty.txt"]);
        assert!(rects.iter().all(|r| drawable(r.rect)));
    }

    #[test]
    fn an_unmeasured_root_still_shows_its_children() {
        // Quick scans leave directory sizes at zero; the root can be 0 too.
        let mut root = FileNode::new_directory("root", crate::test_support::timestamps());
        root.children = vec![
            FileNode::new_directory("alpha", crate::test_support::timestamps()),
            FileNode::new_directory("beta", crate::test_support::timestamps()),
            crate::test_support::file("note", 10),
        ];
        assert_eq!(root.size, 0);
        let area = Rect::new(0, 0, 60, 16);
        let rects = rects_of(&root, area);
        assert_eq!(rects.len(), 3, "{rects:?}");
        let text = render_text(&root, area, 0);
        assert!(!text.contains("(empty)"), "{text}");
        assert!(text.contains("alpha") && text.contains("beta"), "{text}");

        // All sizes zero: equal shares.
        root.children[2].size = 0;
        assert_eq!(rects_of(&root, area).len(), 3);
    }

    #[test]
    fn a_directory_without_children_is_still_empty() {
        let root = FileNode::new_directory("root", crate::test_support::timestamps());
        let text = render_text(&root, Rect::new(0, 0, 30, 5), 0);
        assert!(text.contains("(empty)"), "{text}");
    }

    #[test]
    fn rectangle_index_is_the_sorted_index_when_children_do_not_fit() {
        // A long power-law tail cannot all fit in 80x24: the layout must draw
        // a prefix of the sorted order, never skip one child and keep the next.
        let children: Vec<FileNode> = (0..400u64)
            .map(|i| crate::test_support::file(&format!("f{i:03}"), 10_000_000 / (i + 1).pow(2)))
            .chain((0..60).map(|i| crate::test_support::file(&format!("z{i:02}"), 0)))
            .collect();
        let root = crate::test_support::directory("root", children);
        let sorted = sorted_names(&root);
        for area in [Rect::new(1, 1, 78, 22), Rect::new(0, 0, 200, 50)] {
            let rects = rects_of(&root, area);
            assert!(!rects.is_empty());
            assert!(rects.len() < sorted.len(), "everything fit in {area:?}?");
            for (index, rect) in rects.iter().enumerate() {
                assert_eq!(rect.name, sorted[index], "tile {index} in {area:?}");
                assert!(drawable(rect.rect), "tile {index} is undrawable");
                assert!(rect.rect.x >= area.x && rect.rect.right() <= area.right());
                assert!(rect.rect.y >= area.y && rect.rect.bottom() <= area.bottom());
            }
            let result = layout(&root, area);
            assert_eq!(result.hidden, sorted.len() - rects.len());
        }
    }

    #[test]
    fn the_overflow_is_counted_and_shown() {
        let children: Vec<FileNode> = (0..1500u64)
            .map(|i| crate::test_support::file(&format!("f{i:04}"), 1_000 + i))
            .collect();
        let root = crate::test_support::directory("root", children);
        let area = Rect::new(0, 0, 78, 22);
        let result = layout(&root, area);
        assert_eq!(result.tiles.len() + result.hidden, 1500);
        assert!(result.hidden > 0);
        let shown: u64 = result.tiles.iter().map(|(n, _)| n.size).sum();
        assert_eq!(shown + result.hidden_size, root.size);
        let text = render_text(&root, area, 0);
        assert!(text.contains(&format!("+{} more", result.hidden)), "{text}");
    }

    #[test]
    fn tiles_cover_the_area_without_gaps_or_overlaps() {
        for (width, height) in [(78u16, 22u16), (40, 10), (200, 60), (7, 3)] {
            let area = Rect::new(3, 2, width, height);
            for weights in [
                vec![1.0],
                vec![5.0, 3.0, 2.0],
                vec![100.0, 50.0, 1.0, 1.0, 1.0, 0.5],
                (1..40).rev().map(f64::from).collect::<Vec<_>>(),
                vec![1.0; 17],
            ] {
                let rects = squarify(&weights, area);
                let covered: u32 = rects
                    .iter()
                    .map(|r| u32::from(r.width) * u32::from(r.height))
                    .sum();
                assert_eq!(
                    covered,
                    u32::from(width) * u32::from(height),
                    "{weights:?} in {area:?}"
                );
                for (i, a) in rects.iter().enumerate() {
                    assert!(a.x >= area.x && a.right() <= area.right());
                    assert!(a.y >= area.y && a.bottom() <= area.bottom());
                    for b in &rects[i + 1..] {
                        assert!(
                            a.intersection(*b).is_empty(),
                            "{a:?} overlaps {b:?} for {weights:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wide_and_decomposed_names_are_drawn_by_display_width() {
        let area = Rect::new(0, 0, 40, 6);
        // Each wide character takes two cells; the next must not be lost.
        let wide =
            crate::test_support::directory("root", vec![crate::test_support::file("日本語", 10)]);
        let text = render_text(&wide, area, 0);
        assert!(text.contains("日本語"), "{text}");

        // "é" as e + U+0301 joins its base in one cell instead of shifting the
        // rest of the name left.
        let nfd = crate::test_support::directory(
            "root",
            vec![crate::test_support::file("cafe\u{301}-menu", 10)],
        );
        let text = render_text(&nfd, area, 0);
        assert!(text.contains("cafe\u{301}-menu"), "{text:?}");
    }

    #[test]
    fn a_huge_directory_lays_out_only_what_it_can_draw() {
        let children: Vec<FileNode> = (0..100_000u64)
            .map(|i| crate::test_support::file(&format!("f{i:06}"), 1 + i * 7919 % 100_003))
            .collect();
        let root = crate::test_support::directory("root", children);
        let area = Rect::new(0, 0, 120, 40);
        let started = std::time::Instant::now();
        let result = layout(&root, area);
        eprintln!("100k layout: {:?}", started.elapsed());
        assert!(result.tiles.len() <= 120 * 40 / 2);
        assert_eq!(result.tiles.len() + result.hidden, 100_000);
        assert_eq!(
            nth_child(&root, 0).unwrap().file_name(),
            result.tiles[0].0.file_name()
        );
        let last = result.tiles.len() - 1;
        assert_eq!(
            nth_child(&root, last).unwrap().file_name(),
            result.tiles[last].0.file_name()
        );
    }
}
