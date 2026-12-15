//! The frame every pane and dialog shares: rounded panels, popups and key
//! hints, so they look alike and are clicked alike.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};

use crate::theme::Theme;

/// A pane's frame: rounded, in the accent colour when it has focus.
pub fn panel<'a>(theme: &Theme, title: impl Into<Line<'a>>, focused: bool) -> Block<'a> {
    let (border, title_style) = if focused {
        (
            Style::new().fg(theme.palette.accent),
            Style::new()
                .fg(theme.palette.accent)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        (theme.border, Style::new().fg(theme.palette.subtle))
    };
    Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(title.into().style(title_style))
}

/// A scrollbar on the right border of a pane drawn in `area`, when the list
/// (`len` rows, `viewport` shown from `offset`) does not fit. It can be
/// clicked and dragged.
#[allow(clippy::too_many_arguments)]
pub fn scrollbar(
    buf: &mut Buffer,
    area: Rect,
    len: usize,
    offset: usize,
    viewport: usize,
    theme: &Theme,
    hits: &super::hit::HitMap,
    pane: super::hit::Pane,
) {
    use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState, StatefulWidget};
    if len <= viewport || area.height < 4 || area.width < 3 {
        return;
    }
    let track = Rect::new(area.right() - 1, area.y + 1, 1, area.height - 2);
    let mut state = ScrollbarState::new(len.saturating_sub(viewport))
        .position(offset)
        .viewport_content_length(viewport);
    Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(Some("│"))
        .track_style(theme.border)
        .thumb_symbol("┃")
        .thumb_style(Style::new().fg(theme.palette.accent))
        .render(track, buf, &mut state);
    hits.add(track, super::hit::Target::Scrollbar { pane, track });
}

/// `width` × `height` centred in `area`, shrunk to fit with a margin.
pub fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width.saturating_sub(2));
    let height = height.min(area.height.saturating_sub(2));
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

/// Draw a dialog frame over whatever is beneath `rect`, with `title` on top
/// and `footer` (usually key hints) on the bottom border. Returns the inside.
pub fn popup(
    buf: &mut Buffer,
    rect: Rect,
    theme: &Theme,
    title: &str,
    footer: Option<Line<'_>>,
) -> Rect {
    Clear.render(rect, buf);
    buf.set_style(rect, Style::new().bg(theme.background).fg(theme.foreground));
    let mut block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme.palette.accent))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            Style::new()
                .fg(theme.palette.accent)
                .add_modifier(Modifier::BOLD),
        )));
    if let Some(footer) = footer {
        block = block.title_bottom(footer.right_aligned());
    }
    let inner = block.inner(rect);
    block.render(rect, buf);
    inner
}

/// Key hints in the form `key label · key label`, for a dialog's footer.
pub fn hints<'a>(theme: &Theme, pairs: &[(&'a str, &'a str)]) -> Line<'a> {
    let mut spans = vec![Span::raw(" ")];
    for (i, (key, label)) in pairs.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" · ", Style::new().fg(theme.muted)));
        }
        spans.push(Span::styled(
            *key,
            Style::new()
                .fg(theme.palette.accent)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::new().fg(theme.palette.subtle),
        ));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}
