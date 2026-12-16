//! The theme picker: every theme with a swatch of its colours. The theme
//! under the cursor is applied at once, so the screen behind is the preview.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

use super::chrome;
use super::hit::{HitMap, Target};
use crate::theme::{AUTO, Palette, Theme};

pub struct ThemePickerView<'a> {
    pub theme: &'a Theme,
    pub names: &'a [String],
    pub selected: usize,
    pub hits: &'a HitMap,
}

impl ThemePickerView<'_> {
    /// Where the picker sits: down the right-hand side, clear of the header,
    /// so most of the screen shows the theme being tried.
    pub fn area(area: Rect, count: usize) -> Rect {
        let width = 38.min(area.width.saturating_sub(2));
        let height = (count as u16 + 2).min(area.height.saturating_sub(3)).max(3);
        Rect::new(
            area.right().saturating_sub(width + 1),
            area.y + 2.min(area.height.saturating_sub(height)),
            width,
            height,
        )
        .intersection(area)
    }
}

impl Widget for ThemePickerView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.hits.add(area, Target::Backdrop);
        let rect = Self::area(area, self.names.len());
        let footer = chrome::hints(self.theme, &[("Enter", "keep"), ("Esc", "undo")]);
        let inner = chrome::popup(buf, rect, self.theme, "Theme", Some(footer));
        self.hits.add(rect, Target::Pane(super::hit::Pane::Help));
        let rows = inner.height as usize;
        if rows == 0 {
            return;
        }
        let offset = self
            .selected
            .saturating_sub(rows.saturating_sub(1))
            .min(self.names.len().saturating_sub(rows));
        let swatch_width = 12;
        let name_width = (inner.width as usize).saturating_sub(swatch_width + 4);
        let mut lines = Vec::with_capacity(rows);
        for (row, name) in self.names.iter().enumerate().skip(offset).take(rows) {
            let selected = row == self.selected;
            let palette = palette_for(name);
            let marker = if selected { "▌ " } else { "  " };
            let mut label = name.clone();
            if name == AUTO {
                label.push_str(if crate::theme::terminal_is_light() {
                    " (light)"
                } else {
                    " (dark)"
                });
            } else if palette.as_ref().is_some_and(Palette::is_light) {
                label.push_str(" ☀");
            }
            let label = crate::ui::fit_to_width(&label, name_width);
            let pad =
                name_width.saturating_sub(unicode_width::UnicodeWidthStr::width(label.as_str()));
            let row_style = if selected {
                self.theme.selected
            } else {
                Style::new().fg(self.theme.foreground)
            };
            let mut spans = vec![
                Span::styled(marker, Style::new().fg(self.theme.palette.accent)),
                Span::styled(label, row_style),
                Span::styled(" ".repeat(pad + 1), row_style),
            ];
            if let Some(palette) = palette {
                for colour in [
                    palette.accent,
                    palette.accent2,
                    palette.info,
                    palette.success,
                    palette.warning,
                    palette.error,
                ] {
                    spans.push(Span::styled("■ ", Style::new().fg(colour)));
                }
            }
            let line = Line::from(spans);
            lines.push(if selected {
                line.style(Style::new().bg(self.theme.palette.surface))
                    .patch_style(Style::new().add_modifier(Modifier::BOLD))
            } else {
                line
            });
            let y = inner.y + (row - offset) as u16;
            self.hits
                .add(Rect::new(inner.x, y, inner.width, 1), Target::Item(row));
        }
        Paragraph::new(lines).render(inner, buf);
    }
}

/// The palette a picker entry shows: for `auto`, the one it resolves to.
fn palette_for(name: &str) -> Option<Palette> {
    if name == AUTO {
        Theme::named(AUTO).map(|theme| theme.palette)
    } else {
        Palette::named(name)
    }
}
