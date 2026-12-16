//! The frame around the views: the title bar (breadcrumb, totals, free
//! space), the tab bar (views and directory tabs) and the status bar (mode,
//! messages, key hints, position). Everything in them can be clicked.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use strum::IntoEnumIterator;
use unicode_width::UnicodeWidthStr;

use super::App;
use super::state::{AppMode, ClipboardMode, LayoutMode, View};
use crate::event::KeyAction;
use crate::keymap::Key;
use crate::ui::format_size;
use crate::ui::hit::Target;

/// How long a free-space reading is reused before asking again.
const DISK_SPACE_TTL: Duration = Duration::from_secs(3);

/// Braille spinner frames for work in progress.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// A cached free-space reading for one directory.
#[derive(Debug, Clone)]
pub(super) struct DiskSpaceReading {
    dir: PathBuf,
    at: Instant,
    space: Option<gravityfile_ops::DiskSpace>,
}

/// A key hint in the status bar: the key as shown, what it does, and the
/// key a click presses.
pub(super) struct Hint {
    pub key: String,
    pub label: &'static str,
    pub press: Option<Key>,
}

/// The help hint's label.
const HELP: &str = "help";

/// Write `spans` from `x` on row `y`, up to `right`; returns where it stopped.
fn put(buf: &mut Buffer, x: u16, y: u16, right: u16, spans: &[Span<'_>]) -> u16 {
    let mut x = x;
    for span in spans {
        if x >= right {
            break;
        }
        let (next, _) = buf.set_span(x, y, span, right - x);
        x = next;
    }
    x
}

fn spans_width(spans: &[Span<'_>]) -> u16 {
    spans.iter().map(|span| span.width() as u16).sum()
}

/// A path for the breadcrumb, with the home directory as `~`: each crumb's
/// label and the directory it opens.
fn crumbs(path: &Path, home: Option<&Path>) -> Vec<(String, PathBuf)> {
    use std::path::Component;
    let mut crumbs: Vec<(String, PathBuf)> = Vec::new();
    let mut prefix = PathBuf::new();
    let rest = match home.and_then(|home| Some((home, path.strip_prefix(home).ok()?))) {
        Some((home, rest)) => {
            crumbs.push(("~".to_string(), home.to_path_buf()));
            prefix = home.to_path_buf();
            rest
        }
        None => path,
    };
    for component in rest.components() {
        prefix.push(component.as_os_str());
        match component {
            // A drive and its root are one crumb, which opens the root.
            Component::RootDir => {
                if crumbs.is_empty() {
                    crumbs.push(("/".to_string(), prefix.clone()));
                } else if let [(_, drive)] = crumbs.as_mut_slice()
                    && drive.as_os_str().len() < 4
                {
                    *drive = prefix.clone();
                }
            }
            other => crumbs.push((
                gravityfile_core::escape_filename(other.as_os_str()).to_string(),
                prefix.clone(),
            )),
        }
    }
    crumbs
}

impl App {
    /// Free space on the filesystem being viewed, read at most every few
    /// seconds.
    fn disk_space(&self) -> Option<gravityfile_ops::DiskSpace> {
        if self.snapshot.is_some() {
            return None;
        }
        let dir = &self.nav.view_root;
        let mut cache = self.disk_space.borrow_mut();
        let fresh = cache
            .as_ref()
            .is_some_and(|reading| reading.dir == *dir && reading.at.elapsed() < DISK_SPACE_TTL);
        if !fresh {
            *cache = Some(DiskSpaceReading {
                dir: dir.clone(),
                at: Instant::now(),
                space: gravityfile_ops::disk_space(dir).ok(),
            });
        }
        cache.as_ref().and_then(|reading| reading.space)
    }

    fn spinner(&self) -> &'static str {
        let frame = self.started.elapsed().as_millis() / 80;
        SPINNER[(frame % SPINNER.len() as u128) as usize]
    }

    /// The top row: the app badge, the breadcrumb of the directory being
    /// viewed, the totals and the room left on its filesystem.
    pub(super) fn render_title_bar(&self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let p = &self.theme.palette;
        buf.set_style(area, self.theme.header);
        let y = area.y;

        // Right side first, so the breadcrumb knows how much room it has.
        // Each part has a priority; the least important go first when the
        // terminal is narrow.
        let mut parts: Vec<(u8, Vec<Span>)> = Vec::new();
        if let Some(progress) = &self.scan_progress {
            parts.push((
                5,
                vec![Span::styled(
                    format!(
                        "{} scanning {} items, {} ",
                        self.spinner(),
                        progress.total_items(),
                        format_size(progress.bytes_scanned)
                    ),
                    Style::new().fg(p.info).add_modifier(Modifier::BOLD),
                )],
            ));
        } else if self.analyzing {
            parts.push((
                5,
                vec![Span::styled(
                    format!("{} analyzing ", self.spinner()),
                    Style::new().fg(p.info).add_modifier(Modifier::BOLD),
                )],
            ));
        }
        if let Some(tree) = &self.tree {
            let measure = if tree.config.apparent_size {
                " apparent"
            } else {
                ""
            };
            parts.push((
                4,
                vec![Span::styled(
                    format!("{}{measure}", format_size(tree.stats.total_size)),
                    Style::new().fg(p.text).add_modifier(Modifier::BOLD),
                )],
            ));
            parts.push((
                2,
                vec![Span::styled(
                    format!(
                        " · {} files · {} dirs",
                        tree.stats.total_files, tree.stats.total_dirs
                    ),
                    Style::new().fg(p.subtle),
                )],
            ));
            let note = if let Some(source) = &self.snapshot {
                let name = source.file_name().unwrap_or(source.as_os_str());
                Some((
                    format!(
                        " · snapshot {}, read-only",
                        gravityfile_core::escape_filename(name)
                    ),
                    p.warning,
                    4,
                ))
            } else if !self.has_full_scan && self.scan_progress.is_none() {
                Some((" · quick".to_string(), p.warning, 3))
            } else {
                self.growth_since_last_scan(tree)
                    .map(|growth| (growth, p.accent2, 4))
            };
            if let Some((note, colour, priority)) = note {
                parts.push((priority, vec![Span::styled(note, Style::new().fg(colour))]));
            }
            parts.push((5, vec![Span::raw(" ")]));
        }
        if let Some(space) = self.disk_space() {
            let used = space.used_fraction();
            let colour = if used > 0.9 {
                p.error
            } else if used > 0.75 {
                p.warning
            } else {
                p.success
            };
            let cells = 8usize;
            let filled = ((used * cells as f64).round() as usize).min(cells);
            parts.push((
                1,
                vec![
                    Span::raw(" "),
                    Span::styled("━".repeat(filled), Style::new().fg(colour)),
                    Span::styled("━".repeat(cells - filled), Style::new().fg(p.border)),
                ],
            ));
            parts.push((
                3,
                vec![Span::styled(
                    format!(" {} free ", format_size(space.available)),
                    Style::new().fg(p.subtle),
                )],
            ));
        }
        // Leave the breadcrumb at least a third of the row.
        let budget = area.width.saturating_sub(area.width / 3 + 10);
        let width = |parts: &[(u8, Vec<Span>)]| -> u16 {
            parts.iter().map(|(_, spans)| spans_width(spans)).sum()
        };
        for drop in 1..=5 {
            if width(&parts) <= budget {
                break;
            }
            parts.retain(|(priority, _)| *priority > drop);
        }
        let right: Vec<Span> = parts.into_iter().flat_map(|(_, spans)| spans).collect();
        let right_width = spans_width(&right);
        let right_x = area.right().saturating_sub(right_width).max(area.x);
        put(buf, right_x, y, area.right(), &right);

        // The badge, then the breadcrumb, each crumb clickable.
        let badge = Span::styled(
            " ◆ grav ",
            Style::new()
                .bg(p.accent)
                .fg(self.theme.ink_on(p.accent))
                .add_modifier(Modifier::BOLD),
        );
        let mut x = put(buf, area.x, y, right_x, &[badge, Span::raw(" ")]);
        let room = right_x.saturating_sub(x + 1) as usize;
        let home = gravityfile_core::paths::home();
        let mut crumbs = crumbs(&self.nav.view_root, home.as_deref());
        let separator = " › ";
        let width_of = |crumbs: &[(String, PathBuf)]| -> usize {
            crumbs.iter().map(|(label, _)| label.width()).sum::<usize>()
                + separator.width() * crumbs.len().saturating_sub(1)
        };
        // Drop leading crumbs, keeping the first, until the rest fit.
        let mut elided = false;
        while crumbs.len() > 2 && width_of(&crumbs) + if elided { 4 } else { 0 } > room {
            crumbs.remove(1);
            elided = true;
        }
        let last = crumbs.len().saturating_sub(1);
        for (index, (label, path)) in crumbs.iter().enumerate() {
            if index > 0 {
                x = put(
                    buf,
                    x,
                    y,
                    right_x,
                    &[Span::styled(separator, Style::new().fg(p.muted))],
                );
                if index == 1 && elided {
                    x = put(
                        buf,
                        x,
                        y,
                        right_x,
                        &[
                            Span::styled("…", Style::new().fg(p.muted)),
                            Span::styled(separator, Style::new().fg(p.muted)),
                        ],
                    );
                }
            }
            let style = if index == last {
                Style::new().fg(p.text).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(p.subtle)
            };
            let room = right_x.saturating_sub(x) as usize;
            let label = crate::ui::fit_to_width(label, room);
            let start = x;
            x = put(buf, x, y, right_x, &[Span::styled(label, style)]);
            self.hits.add(
                Rect::new(start, y, x - start, 1),
                Target::Crumb(path.clone()),
            );
            if x >= right_x {
                break;
            }
        }
    }

    /// The header's note on how much the tree has grown since the last
    /// recorded scan of the same place.
    fn growth_since_last_scan(&self, tree: &gravityfile_core::FileTree) -> Option<String> {
        let baseline = self.history_baseline.as_ref().filter(|baseline| {
            baseline.root == tree.root_path && baseline.apparent == tree.config.apparent_size
        })?;
        let change = i128::from(tree.root.size) - i128::from(baseline.size);
        let amount = format_size(u64::try_from(change.unsigned_abs()).unwrap_or(u64::MAX));
        let sign = match change.signum() {
            1 => "+",
            -1 => "-",
            _ => "±",
        };
        let since = jiff::Timestamp::try_from(baseline.at)
            .map(|at| {
                at.to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime("%Y-%m-%d")
                    .to_string()
            })
            .unwrap_or_default();
        Some(format!(" · {sign}{amount} since {since}"))
    }

    /// The second row: the views on the left, the directory tabs (when there
    /// is more than one) on the right.
    pub(super) fn render_tab_bar(&self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let p = &self.theme.palette;
        let y = area.y;
        let error_count = self.error_count();
        let mut x = area.x + 1;
        for view in View::iter() {
            let active = view == self.view;
            let mut spans = vec![Span::raw(format!(" {view}"))];
            if view == View::Errors && error_count > 0 {
                spans.push(Span::styled(
                    format!(" {error_count}"),
                    Style::new().fg(p.error).add_modifier(Modifier::BOLD),
                ));
            } else if (self.analyzing && matches!(view, View::Duplicates | View::Age))
                || (view == View::Explorer && self.scan_progress.is_some())
            {
                spans.push(Span::styled(
                    format!(" {}", self.spinner()),
                    Style::new().fg(p.info),
                ));
            }
            spans.push(Span::raw(" "));
            let style = if active {
                Style::new()
                    .bg(p.surface)
                    .fg(p.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(p.subtle)
            };
            let spans: Vec<Span> = spans
                .into_iter()
                .map(|span| span.patch_style(style))
                .collect();
            let start = x;
            x = put(buf, x, y, area.right(), &spans);
            if active {
                // An underline marks the active view on terminals without
                // a visible surface colour too.
                for cx in start..x {
                    if let Some(cell) = buf.cell_mut((cx, y)) {
                        cell.modifier.insert(Modifier::UNDERLINED);
                    }
                }
            }
            self.hits
                .add(Rect::new(start, y, x - start, 1), Target::ViewTab(view));
            x = put(buf, x, y, area.right(), &[Span::raw(" ")]);
        }

        if self.tab_manager.len() > 1 {
            let labels = self.tab_manager.labels(&self.nav);
            let active = self.tab_manager.active_index();
            let room = area.right().saturating_sub(x + 2) as usize;
            let each = (room / labels.len().max(1)).clamp(6, 22);
            let tabs: Vec<(Span, usize)> = labels
                .iter()
                .enumerate()
                .map(|(index, label)| {
                    let number = if index < 9 {
                        format!("{} ", index + 1)
                    } else {
                        String::new()
                    };
                    let label =
                        crate::ui::fit_to_width(label, each.saturating_sub(number.width() + 2));
                    let style = if index == active {
                        Style::new()
                            .bg(p.accent)
                            .fg(self.theme.ink_on(p.accent))
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().bg(p.surface).fg(p.subtle)
                    };
                    (Span::styled(format!(" {number}{label} "), style), index)
                })
                .collect();
            let total: u16 = tabs.iter().map(|(span, _)| span.width() as u16 + 1).sum();
            let mut tx = area.right().saturating_sub(total).max(x + 1);
            for (span, index) in tabs {
                let start = tx;
                tx = put(buf, tx, y, area.right(), &[span]);
                self.hits
                    .add(Rect::new(start, y, tx - start, 1), Target::DirTab(index));
                tx = put(buf, tx, y, area.right(), &[Span::raw(" ")]);
            }
        }
    }

    /// Problems found by the scan and by file operations.
    fn error_count(&self) -> usize {
        self.warnings
            .iter()
            .fold(0usize, |count, warning| {
                count.saturating_add(
                    usize::try_from(warning.represented_count()).unwrap_or(usize::MAX),
                )
            })
            .max(
                self.scan_progress
                    .as_ref()
                    .map(|p| usize::try_from(p.errors_count).unwrap_or(usize::MAX))
                    .unwrap_or(0),
            )
            .saturating_add(self.operation_warnings.len())
    }

    /// The mode's name and colour for the status bar.
    fn mode_pill(&self) -> (&'static str, Color) {
        let p = &self.theme.palette;
        match self.mode {
            AppMode::Visual => ("VISUAL", p.warning),
            AppMode::Search => ("SEARCH", p.info),
            AppMode::Command => ("COMMAND", p.accent2),
            AppMode::Renaming
            | AppMode::CreatingFile
            | AppMode::CreatingDirectory
            | AppMode::Taking
            | AppMode::GoingTo
            | AppMode::BulkRenaming => ("INPUT", p.accent2),
            AppMode::ConfirmDelete | AppMode::Deleting => ("DELETE", p.error),
            AppMode::Copying | AppMode::Moving | AppMode::Undoing | AppMode::UpdatingEntry => {
                ("WORKING", p.info)
            }
            AppMode::Help => ("HELP", p.accent),
            AppMode::Settings | AppMode::ThemePicker => ("SETTINGS", p.accent),
            _ if !self.marked.is_empty() => ("SELECT", p.info),
            _ => ("NORMAL", p.accent),
        }
    }

    /// The selected row's place in its list, for the status bar.
    fn position(&self) -> Option<(usize, usize)> {
        let (selected, len) = match self.view {
            View::Explorer => match self.layout_mode {
                LayoutMode::Tree => (self.nav.tree_state.selected, self.cached_tree_len),
                LayoutMode::Miller => (self.nav.miller_state.selected, self.cached_miller_len),
            },
            View::Treemap => (self.nav.treemap_state.selected, self.cached_treemap_len),
            View::Age => (
                self.selected_stale_dir,
                self.get_filtered_stale_dirs().map_or(0, |dirs| dirs.len()),
            ),
            View::Errors => (self.selected_warning, self.warning_count()),
            View::Duplicates => return None,
        };
        (len > 0).then_some(((selected + 1).min(len), len))
    }

    /// The bottom row: the mode, what just happened or what is selected,
    /// then as many key hints as fit and where the cursor is.
    pub(super) fn render_status_bar(&self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let p = &self.theme.palette;
        buf.set_style(area, self.theme.footer);
        let y = area.y;
        let (mode, colour) = self.mode_pill();
        let mut x = put(
            buf,
            area.x,
            y,
            area.right(),
            &[
                Span::styled(
                    format!(" {mode} "),
                    Style::new()
                        .bg(colour)
                        .fg(self.theme.ink_on(colour))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(" "),
            ],
        );

        // The position and sort order hug the right edge.
        let mut tail = Vec::new();
        if self.view == View::Explorer {
            tail.push(Span::styled(
                format!(" {} ", self.sort_mode.short_label()),
                Style::new().fg(p.subtle),
            ));
        }
        if let Some((at, of)) = self.position() {
            tail.push(Span::styled(
                format!(" {at}/{of} "),
                Style::new().fg(p.text).bg(p.border),
            ));
        }
        let tail_x = area.right().saturating_sub(spans_width(&tail)).max(area.x);
        put(buf, tail_x, y, area.right(), &tail);
        let right = tail_x.saturating_sub(1);

        // What just happened, or what is selected and held.
        let mut status: Vec<Span> = Vec::new();
        let message = |icon: &'static str, text: &str, colour: Color| {
            vec![
                Span::styled(
                    format!("{icon} "),
                    Style::new().fg(colour).add_modifier(Modifier::BOLD),
                ),
                Span::styled(text.to_string(), Style::new().fg(colour)),
                Span::raw("  "),
            ]
        };
        if let Some(error) = &self.error {
            status.extend(message("✗", error, p.error));
        } else if let Some(pending) = &self.pending_reach {
            status.extend(message(
                self.spinner(),
                &format!(
                    "opening {} (Esc to cancel)",
                    gravityfile_core::escape_filename(pending.dir.as_os_str())
                ),
                p.info,
            ));
        } else if let Some((success, text)) = self
            .operation_message
            .as_ref()
            .or(self.deletion_message.as_ref())
        {
            if *success {
                status.extend(message("✓", text, p.success));
            } else {
                status.extend(message("!", text, p.warning));
            }
        }
        if !self.marked.is_empty() {
            status.push(Span::styled(
                format!(
                    " {} selected · {} ",
                    self.marked.len(),
                    format_size(self.marked_total_size())
                ),
                Style::new().bg(p.info).fg(self.theme.ink_on(p.info)),
            ));
            status.push(Span::raw(" "));
        }
        let held = match self.clipboard.mode {
            ClipboardMode::Copy if !self.clipboard.is_empty() => Some(("copied", p.success)),
            ClipboardMode::Cut if !self.clipboard.is_empty() => Some(("cut", p.warning)),
            _ => None,
        };
        if let Some((what, colour)) = held {
            status.push(Span::styled(
                format!(" {} {what} ", self.clipboard.paths.len()),
                Style::new().bg(colour).fg(self.theme.ink_on(colour)),
            ));
            status.push(Span::raw(" "));
        }
        x = put(buf, x, y, right, &status);

        // Then the hints that fit, in priority order, each one clickable.
        // Help is the way to every other key, so it keeps its room and goes
        // last whatever else is dropped.
        let x = x.max(area.x);
        let mut hint_x = x;
        let mut placed: Vec<(Rect, Option<Key>, Vec<Span>)> = Vec::new();
        let spans_of = |hint: &Hint| {
            vec![
                Span::styled(
                    hint.key.clone(),
                    Style::new().fg(p.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" {}", hint.label), Style::new().fg(p.subtle)),
                Span::raw("  "),
            ]
        };
        let mut hints = self.hints();
        let help = hints
            .iter()
            .position(|hint| hint.label == HELP)
            .map(|index| hints.remove(index));
        let reserved = help.as_ref().map_or(0, |help| spans_width(&spans_of(help)));
        for hint in hints.iter().chain(help.as_ref()) {
            let spans = spans_of(hint);
            let width = spans_width(&spans);
            let is_help = hint.label == HELP;
            let limit = if is_help {
                right
            } else {
                right.saturating_sub(reserved)
            };
            if hint_x + width > limit {
                if is_help {
                    break;
                }
                continue;
            }
            placed.push((Rect::new(hint_x, y, width - 2, 1), hint.press, spans));
            hint_x += width;
        }
        for (rect, press, spans) in placed {
            put(buf, rect.x, y, right, &spans);
            if let Some(key) = press {
                self.hits.add(rect, Target::Key(key));
            }
        }
    }

    /// Key hints for the status bar, most useful first. Keys come from the
    /// keymap, so rebinding one updates its hint and an unbound action drops
    /// out. Visual mode reads its keys directly.
    pub(super) fn hints(&self) -> Vec<Hint> {
        let action = |actions: &[KeyAction], label: &'static str| Hint {
            key: self.keymap.hint(actions),
            label,
            press: actions
                .first()
                .and_then(|&first| self.keymap.keys(first).next()),
        };
        let literal = |key: &str, label: &'static str| Hint {
            key: key.to_string(),
            label,
            press: Key::parse(key).ok(),
        };
        if self.mode == AppMode::Visual {
            return vec![
                literal("j", "extend"),
                literal("<Enter>", "apply"),
                literal("y", "copy"),
                literal("d", "delete"),
                literal("<Esc>", "cancel"),
            ]
            .into_iter()
            .map(|mut hint| {
                hint.key = hint.key.trim_matches(['<', '>']).to_string();
                hint
            })
            .collect();
        }
        let mut hints = Vec::new();
        if self.scan_progress.is_some() || self.analyzing {
            if self.clipboard.is_empty() && self.marked.is_empty() {
                hints.push(action(
                    &[KeyAction::Cancel],
                    if self.scan_progress.is_some() {
                        "stop scan"
                    } else {
                        "stop analysis"
                    },
                ));
            }
        } else if !self.has_full_scan {
            hints.push(action(&[KeyAction::Refresh], "scan"));
        }
        match self.view {
            View::Explorer => {
                if !self.clipboard.is_empty() {
                    hints.push(action(&[KeyAction::Paste], "paste"));
                }
                hints.push(action(&[KeyAction::Search], "search"));
                hints.push(action(&[KeyAction::CopyPath], "copy path"));
                hints.push(action(&[KeyAction::ToggleMark], "select"));
                hints.push(action(&[KeyAction::Yank], "copy"));
                hints.push(action(&[KeyAction::Cut], "cut"));
                hints.push(action(&[KeyAction::Delete], "delete"));
                hints.push(action(&[KeyAction::Shell], "shell"));
                hints.push(action(
                    &[KeyAction::ToggleLayout],
                    match self.layout_mode {
                        LayoutMode::Tree => "columns",
                        LayoutMode::Miller => "tree",
                    },
                ));
                hints.push(action(&[KeyAction::Sort], "sort"));
            }
            View::Duplicates => {
                hints.push(action(
                    &[KeyAction::MoveLeft, KeyAction::MoveRight],
                    "group",
                ));
                hints.push(action(&[KeyAction::ToggleMark], "select"));
                hints.push(action(&[KeyAction::Delete], "delete"));
            }
            View::Age | View::Errors => {
                hints.push(action(&[KeyAction::ToggleMark], "select"));
                hints.push(action(&[KeyAction::Delete], "delete"));
            }
            View::Treemap => {
                hints.push(action(&[KeyAction::DrillDown], "zoom in"));
                hints.push(action(&[KeyAction::NavigateBack], "zoom out"));
                hints.push(action(&[KeyAction::ToggleMark], "select"));
                hints.push(action(&[KeyAction::Delete], "delete"));
            }
        }
        if !self.marked.is_empty() {
            hints.push(action(&[KeyAction::Cancel], "clear"));
        }
        hints.push(action(&[KeyAction::CommandMode], "commands"));
        hints.push(action(&[KeyAction::ToggleHelp], HELP));
        hints.push(action(&[KeyAction::Quit], "quit"));
        hints.retain(|hint| !hint.key.is_empty());
        hints
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crumbs_start_at_home_or_the_root_and_lead_to_the_directory() {
        let home = Path::new("/home/ada");
        let labels = |crumbs: Vec<(String, PathBuf)>| -> Vec<String> {
            crumbs.into_iter().map(|(label, _)| label).collect()
        };
        assert_eq!(
            labels(crumbs(Path::new("/home/ada/work/grav"), Some(home))),
            ["~", "work", "grav"]
        );
        assert_eq!(
            labels(crumbs(Path::new("/var/log"), Some(home))),
            ["/", "var", "log"]
        );
        assert_eq!(labels(crumbs(Path::new("/"), Some(home))), ["/"]);
        let paths: Vec<PathBuf> = crumbs(Path::new("/home/ada/work"), Some(home))
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        assert_eq!(
            paths,
            [PathBuf::from("/home/ada"), PathBuf::from("/home/ada/work")]
        );
    }
}
