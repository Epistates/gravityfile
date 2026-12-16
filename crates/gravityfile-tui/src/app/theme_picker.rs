//! Choosing a theme: the picker applies each theme as it is highlighted,
//! keeps the one chosen in the settings, and puts the old one back if the
//! choice is abandoned.

use crossterm::event::{KeyCode, KeyEvent};

use super::App;
use super::state::AppMode;
use crate::theme::Theme;

/// The open theme picker.
#[derive(Debug, Clone)]
pub(super) struct ThemePicker {
    pub names: Vec<String>,
    pub selected: usize,
    /// The theme in use when the picker opened.
    original: Theme,
}

impl App {
    /// Open the picker on the theme in use.
    pub(super) fn open_theme_picker(&mut self) {
        let names = crate::theme::names();
        let selected = names
            .iter()
            .position(|name| *name == self.theme.name)
            .unwrap_or(0);
        self.theme_picker = Some(ThemePicker {
            names,
            selected,
            original: self.theme.clone(),
        });
        self.mode = AppMode::ThemePicker;
    }

    /// Use the theme called `name` and keep it in the settings.
    pub(super) fn choose_theme(&mut self, name: &str) {
        let Some(theme) = Theme::named(name) else {
            self.error = Some(format!("Unknown theme {name:?}"));
            return;
        };
        self.theme = theme;
        if self.user_settings.theme != name {
            self.user_settings.theme = name.to_string();
            self.queue_settings_save("theme");
        }
    }

    /// Highlight entry `index` and show its theme.
    pub(super) fn preview_theme(&mut self, index: usize) {
        let Some(picker) = self.theme_picker.as_mut() else {
            return;
        };
        let Some(name) = picker.names.get(index) else {
            return;
        };
        picker.selected = index;
        if let Some(theme) = Theme::named(name) {
            self.theme = theme;
        }
    }

    /// Close the picker, keeping the highlighted theme or restoring the
    /// one it opened with.
    pub(super) fn close_theme_picker(&mut self, keep: bool) {
        self.mode = AppMode::Normal;
        let Some(picker) = self.theme_picker.take() else {
            return;
        };
        if keep {
            if let Some(name) = picker.names.get(picker.selected) {
                self.choose_theme(name);
            }
        } else {
            self.theme = picker.original;
        }
    }

    pub(super) fn handle_theme_picker_key(&mut self, key: KeyEvent) {
        let Some(picker) = self.theme_picker.as_ref() else {
            self.mode = AppMode::Normal;
            return;
        };
        let last = picker.names.len().saturating_sub(1);
        let selected = picker.selected;
        let page = 10;
        let target = match key.code {
            KeyCode::Enter => return self.close_theme_picker(true),
            KeyCode::Esc | KeyCode::Char('q') => return self.close_theme_picker(false),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                if selected == last {
                    0
                } else {
                    selected + 1
                }
            }
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                if selected == 0 {
                    last
                } else {
                    selected - 1
                }
            }
            KeyCode::PageDown => (selected + page).min(last),
            KeyCode::PageUp => selected.saturating_sub(page),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => last,
            _ => return,
        };
        self.preview_theme(target);
    }
}
