//! Pop-up menus: the context menu a right click opens and the copy-path
//! menu. Each item has a key that picks it at once.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use super::chrome;
use super::hit::{HitMap, Target};
use crate::event::KeyAction;
use crate::theme::Theme;

/// What copying a path copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyWhat {
    /// The absolute path.
    Path,
    /// The directory holding the entry.
    Directory,
    /// The file name.
    Name,
    /// The file name without its extension.
    Stem,
    /// The path from the directory the explorer opened on.
    Relative,
}

/// What a menu item does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    /// What a key does.
    Action(KeyAction),
    /// Copy a path or name of the selection to the clipboard.
    Copy(CopyWhat),
    /// Show the entry in the system file manager.
    Reveal,
    /// Open the copy-path menu.
    CopyMenu,
}

/// One row of a menu.
#[derive(Debug, Clone)]
pub struct MenuItem {
    /// The key that picks it in the menu.
    pub mnemonic: char,
    pub label: String,
    /// What the item shows on its right: the key that does it outside the
    /// menu, or the text it would copy.
    pub detail: String,
    pub action: MenuAction,
    /// Drawn with a rule above it, to group items.
    pub group_start: bool,
}

/// An open menu.
#[derive(Debug, Clone)]
pub struct Menu {
    pub title: String,
    pub items: Vec<MenuItem>,
    pub selected: usize,
    /// Where it opens: the pointer for a context menu, `None` to centre it.
    pub anchor: Option<(u16, u16)>,
}

impl Menu {
    /// The item that `key` picks.
    pub fn item_for(&self, key: char) -> Option<usize> {
        self.items.iter().position(|item| item.mnemonic == key)
    }

    /// Where the menu is drawn in `area`.
    pub fn rect(&self, area: Rect) -> Rect {
        let rules = self.items.iter().filter(|item| item.group_start).count();
        let label = self
            .items
            .iter()
            .map(|item| item.label.width() + 4)
            .max()
            .unwrap_or(0);
        let detail = self
            .items
            .iter()
            .map(|item| item.detail.width())
            .max()
            .unwrap_or(0)
            .min(48);
        let width = ((label + detail + 6).max(self.title.width() + 6) as u16)
            .min(area.width.saturating_sub(2));
        let height = ((self.items.len() + rules) as u16 + 2).min(area.height.saturating_sub(2));
        match self.anchor {
            Some((x, y)) => Rect::new(
                x.min(area.right().saturating_sub(width + 1)).max(area.x),
                y.min(area.bottom().saturating_sub(height + 1)).max(area.y),
                width,
                height,
            ),
            None => chrome::centered(area, width, height),
        }
    }
}

pub struct MenuView<'a> {
    pub menu: &'a Menu,
    pub theme: &'a Theme,
    pub hits: &'a HitMap,
}

impl Widget for MenuView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let p = &self.theme.palette;
        self.hits.add(area, Target::Backdrop);
        let rect = self.menu.rect(area);
        let footer = chrome::hints(self.theme, &[("Enter", "run"), ("Esc", "close")]);
        let inner = chrome::popup(buf, rect, self.theme, &self.menu.title, Some(footer));
        self.hits.add(rect, Target::Pane(super::hit::Pane::Help));
        let mut y = inner.y;
        for (index, item) in self.menu.items.iter().enumerate() {
            if item.group_start && index > 0 {
                if y >= inner.bottom() {
                    break;
                }
                buf.set_string(
                    inner.x,
                    y,
                    "─".repeat(inner.width as usize),
                    Style::new().fg(p.border),
                );
                y += 1;
            }
            if y >= inner.bottom() {
                break;
            }
            let selected = index == self.menu.selected;
            let row = Rect::new(inner.x, y, inner.width, 1);
            let base = if selected {
                Style::new()
                    .bg(p.surface)
                    .fg(p.text)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(p.text)
            };
            buf.set_style(row, base);
            let mnemonic = Span::styled(
                format!(" {} ", item.mnemonic),
                Style::new().fg(p.accent).add_modifier(Modifier::BOLD),
            );
            let label = Span::styled(item.label.clone(), base);
            let left = Line::from(vec![mnemonic, label]);
            let left_width = left.width() as u16;
            left.render(row, buf);
            let room = inner.width.saturating_sub(left_width + 2) as usize;
            let detail = crate::ui::fit_left_to_width(&item.detail, room);
            let detail_width = detail.width() as u16;
            buf.set_string(
                row.right().saturating_sub(detail_width + 1),
                y,
                detail,
                Style::new().fg(p.muted),
            );
            self.hits.add(row, Target::Item(index));
            y += 1;
        }
    }
}
