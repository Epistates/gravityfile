//! Suggestions under or above a prompt: commands with what they do, or the
//! directories a typed path could go on to.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

/// Where the list goes relative to its anchor row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Its bottom border sits on the row above the anchor.
    Above,
    /// Its top border sits on the row below the anchor.
    Below,
}

/// A bordered list of suggestions: each a label and, for commands, what
/// they take and what they do.
pub struct SuggestionList<'a> {
    pub theme: &'a Theme,
    pub rows: Vec<(String, String, String)>,
    pub title: &'a str,
    /// The anchor: the prompt's row, and the column the list starts at.
    pub anchor: (u16, u16),
    pub placement: Placement,
    /// Rows at most; the rest are counted in the bottom border.
    pub max_rows: u16,
}

impl Widget for SuggestionList<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if self.rows.is_empty() || area.is_empty() {
            return;
        }
        let p = &self.theme.palette;
        let (x, y) = self.anchor;
        let room = match self.placement {
            Placement::Above => y.saturating_sub(area.y),
            Placement::Below => area.bottom().saturating_sub(y + 1),
        };
        let shown = (self.rows.len() as u16)
            .min(self.max_rows)
            .min(room.saturating_sub(2));
        if shown == 0 {
            return;
        }
        let label_width = self
            .rows
            .iter()
            .map(|(label, args, _)| label.width() + args.width() + usize::from(!args.is_empty()))
            .max()
            .unwrap_or(0) as u16;
        let detail_width = self
            .rows
            .iter()
            .map(|(_, _, detail)| detail.width())
            .max()
            .unwrap_or(0) as u16;
        let wanted = label_width
            + if detail_width > 0 {
                detail_width + 3
            } else {
                0
            }
            + 4;
        let x = x.clamp(area.x, area.right().saturating_sub(1));
        let width = wanted
            .min(area.right().saturating_sub(x))
            .max(12.min(area.width));
        let x = x.min(area.right().saturating_sub(width));
        let height = shown + 2;
        let top = match self.placement {
            Placement::Above => y.saturating_sub(height),
            Placement::Below => y + 1,
        };
        let rect = Rect::new(x, top, width, height).intersection(area);
        if rect.height < 3 {
            return;
        }
        Clear.render(rect, buf);
        let more = self.rows.len().saturating_sub(shown as usize);
        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(p.border))
            .style(Style::new().bg(p.base))
            .title(Span::styled(
                format!(" {} ", self.title),
                Style::new().fg(p.subtle),
            ));
        if more > 0 {
            block = block.title_bottom(
                Line::styled(format!(" +{more} more "), Style::new().fg(p.muted)).right_aligned(),
            );
        }
        let inner = block.inner(rect);
        block.render(rect, buf);
        for (row, (label, args, detail)) in self.rows.iter().take(shown as usize).enumerate() {
            let row_y = inner.y + row as u16;
            let mut spans = vec![
                Span::raw(" "),
                Span::styled(
                    label.clone(),
                    Style::new().fg(p.accent).add_modifier(Modifier::BOLD),
                ),
            ];
            if !args.is_empty() {
                spans.push(Span::styled(format!(" {args}"), Style::new().fg(p.info)));
            }
            let used: usize = spans.iter().map(Span::width).sum();
            let gap = (label_width as usize + 3).saturating_sub(used);
            if !detail.is_empty() {
                spans.push(Span::raw(" ".repeat(gap)));
                spans.push(Span::styled(detail.clone(), Style::new().fg(p.subtle)));
            }
            Line::from(spans).render(Rect::new(inner.x, row_y, inner.width, 1), buf);
        }
    }
}
