//! The context menu (right click) and the copy-path menu (`c`): building
//! them for what is selected, driving them with keys and the mouse, and
//! doing what their items say.

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent};

use super::App;
use super::state::{AppMode, View};
use crate::event::{KeyAction, MouseAction};
use crate::ui::hit::Target;
use crate::ui::menu::{CopyWhat, Menu, MenuAction, MenuItem};

/// The name of the system file manager, for "Reveal in …".
fn file_manager() -> &'static str {
    if cfg!(target_os = "macos") {
        "Finder"
    } else if cfg!(windows) {
        "Explorer"
    } else {
        "file manager"
    }
}

impl App {
    /// The paths an action applies to: the marked entries, or else the one
    /// under the cursor.
    pub(super) fn targets(&self) -> Vec<PathBuf> {
        if self.marked.is_empty() {
            self.get_selected_path().into_iter().collect()
        } else {
            let mut paths: Vec<PathBuf> = self.marked.iter().cloned().collect();
            paths.sort();
            paths
        }
    }

    /// The text copying `what` puts on the clipboard: one line per target.
    pub(super) fn copy_text(&self, what: CopyWhat) -> Option<String> {
        let targets = self.targets();
        if targets.is_empty() {
            return None;
        }
        let lines: Vec<String> = targets
            .iter()
            .map(|path| match what {
                CopyWhat::Path => path.display().to_string(),
                CopyWhat::Directory => path.parent().unwrap_or(path).display().to_string(),
                CopyWhat::Name => path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string()),
                CopyWhat::Stem => path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string()),
                CopyWhat::Relative => path
                    .strip_prefix(&self.path)
                    .ok()
                    .filter(|relative| !relative.as_os_str().is_empty())
                    .unwrap_or(path)
                    .display()
                    .to_string(),
            })
            .collect();
        Some(lines.join("\n"))
    }

    /// Put `text` on the clipboard and say so.
    pub(super) fn copy_to_clipboard(&mut self, text: String, what: &str) {
        if crate::clipboard::copy(&text) == crate::clipboard::Route::Terminal {
            self.pending_osc52 = Some(crate::clipboard::osc52(&text));
        }
        let shown = match text.lines().count() {
            1 => crate::ui::fit_left_to_width(&text, 60),
            lines => format!("{lines} lines"),
        };
        self.operation_message = Some((true, format!("Copied {what}: {shown}")));
        self.last_copied = Some(text);
    }

    /// The copy-path menu, each item showing what it would copy.
    pub(super) fn open_copy_menu(&mut self) {
        let Some(path_text) = self.copy_text(CopyWhat::Path) else {
            self.operation_message = Some((false, "Nothing selected to copy".into()));
            return;
        };
        let count = self.targets().len();
        let preview = |what: CopyWhat| {
            let text = self.copy_text(what).unwrap_or_default();
            if count > 1 {
                format!("{count} lines")
            } else {
                text
            }
        };
        let item = |mnemonic, label: &str, what| MenuItem {
            mnemonic,
            label: label.to_string(),
            detail: if what == CopyWhat::Path && count == 1 {
                path_text.clone()
            } else {
                preview(what)
            },
            action: MenuAction::Copy(what),
            group_start: false,
        };
        let items = vec![
            item('c', "Path", CopyWhat::Path),
            item('d', "Directory", CopyWhat::Directory),
            item('f', "Name", CopyWhat::Name),
            item('n', "Name without extension", CopyWhat::Stem),
            item('r', "Relative path", CopyWhat::Relative),
        ];
        let title = if count > 1 {
            format!("Copy for {count} marked")
        } else {
            "Copy to clipboard".to_string()
        };
        self.menu = Some(Menu {
            title,
            items,
            selected: 0,
            anchor: None,
        });
        self.mode = AppMode::Menu;
    }

    /// The context menu for what was right-clicked: a row's actions, or the
    /// directory's when the click missed every row.
    pub(super) fn open_context_menu(&mut self, x: u16, y: u16, target: Option<Target>) {
        let on_row = matches!(
            target,
            Some(Target::Row { .. } | Target::DuplicateRow { .. })
        );
        let key_of = |action: KeyAction| {
            self.keymap
                .keys(action)
                .next()
                .map(|key| key.to_string())
                .unwrap_or_default()
        };
        let item = |mnemonic, label: &str, action: KeyAction, group_start| MenuItem {
            mnemonic,
            label: label.to_string(),
            detail: key_of(action),
            action: MenuAction::Action(action),
            group_start,
        };
        let mut items = Vec::new();
        if on_row {
            let marked = self
                .get_selected_path()
                .is_some_and(|path| self.marked.contains(&path));
            // Open does what Enter does where Enter opens things: enter a
            // directory, or open a file with the configured opener.
            if matches!(self.view, View::Explorer | View::Treemap) {
                items.push(item('o', "Open", KeyAction::DrillDown, false));
                items.push(item(
                    'O',
                    "Open in default app",
                    KeyAction::OpenDefault,
                    false,
                ));
            } else {
                items.push(item(
                    'o',
                    "Open in default app",
                    KeyAction::OpenDefault,
                    false,
                ));
            }
            items.push(MenuItem {
                mnemonic: 'f',
                label: format!("Reveal in {}", file_manager()),
                detail: String::new(),
                action: MenuAction::Reveal,
                group_start: false,
            });
            items.push(MenuItem {
                mnemonic: 'c',
                label: "Copy path…".to_string(),
                detail: key_of(KeyAction::CopyPath),
                action: MenuAction::CopyMenu,
                group_start: true,
            });
            items.push(item(
                ' ',
                if marked { "Unmark" } else { "Mark" },
                KeyAction::ToggleMark,
                false,
            ));
            if self.view == View::Explorer {
                items.push(item('y', "Copy", KeyAction::Yank, true));
                items.push(item('x', "Cut", KeyAction::Cut, false));
            }
        }
        if self.view == View::Explorer {
            if !self.clipboard.is_empty() {
                items.push(item('p', "Paste here", KeyAction::Paste, !on_row));
            }
            if on_row {
                items.push(item('r', "Rename", KeyAction::Rename, false));
                items.push(item('d', "Delete", KeyAction::Delete, false));
            }
            items.push(item('a', "New file", KeyAction::CreateFile, true));
            items.push(item(
                'A',
                "New directory",
                KeyAction::CreateDirectory,
                false,
            ));
            items.push(item('!', "Run a command here", KeyAction::Shell, true));
            items.push(item(
                '.',
                "Show hidden files",
                KeyAction::ToggleHidden,
                false,
            ));
            items.push(item('R', "Rescan", KeyAction::Refresh, false));
        } else if on_row {
            items.push(item('d', "Delete", KeyAction::Delete, true));
        }
        // Mnemonics must pick one item each; the first keeps a repeated one.
        let mut seen = std::collections::HashSet::new();
        items.retain(|item| seen.insert(item.mnemonic) || item.mnemonic == ' ');
        if items.is_empty() {
            return;
        }
        let title = if on_row {
            self.get_selected_path()
                .and_then(|path| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .map(|name| gravityfile_core::escape_terminal_text(&name).into_owned())
                .unwrap_or_else(|| "Selection".to_string())
        } else {
            "Here".to_string()
        };
        self.menu = Some(Menu {
            title: crate::ui::fit_to_width(&title, 40),
            items,
            selected: 0,
            anchor: Some((x, y)),
        });
        self.mode = AppMode::Menu;
    }

    /// Close the menu and do what item `index` says.
    fn run_menu_item(&mut self, index: usize) {
        let Some(menu) = self.menu.take() else {
            self.mode = AppMode::Normal;
            return;
        };
        self.mode = AppMode::Normal;
        let Some(item) = menu.items.get(index) else {
            return;
        };
        match item.action.clone() {
            MenuAction::Action(action) => self.handle_action(action),
            MenuAction::Copy(what) => {
                if let Some(text) = self.copy_text(what) {
                    let label = match what {
                        CopyWhat::Path => "path",
                        CopyWhat::Directory => "directory",
                        CopyWhat::Name => "name",
                        CopyWhat::Stem => "name",
                        CopyWhat::Relative => "relative path",
                    };
                    self.copy_to_clipboard(text, label);
                }
            }
            MenuAction::Reveal => self.reveal_selected(),
            MenuAction::CopyMenu => self.open_copy_menu(),
        }
    }

    pub(super) fn handle_menu_key(&mut self, key: KeyEvent) {
        let Some(menu) = self.menu.as_mut() else {
            self.mode = AppMode::Normal;
            return;
        };
        let last = menu.items.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc => {
                self.menu = None;
                self.mode = AppMode::Normal;
            }
            KeyCode::Char('q') if menu.item_for('q').is_none() => {
                self.menu = None;
                self.mode = AppMode::Normal;
            }
            KeyCode::Enter => {
                let selected = menu.selected;
                self.run_menu_item(selected);
            }
            KeyCode::Down | KeyCode::Tab => {
                menu.selected = if menu.selected >= last {
                    0
                } else {
                    menu.selected + 1
                }
            }
            KeyCode::Up | KeyCode::BackTab => {
                menu.selected = if menu.selected == 0 {
                    last
                } else {
                    menu.selected - 1
                }
            }
            KeyCode::Home => menu.selected = 0,
            KeyCode::End => menu.selected = last,
            KeyCode::Char(c) => {
                if let Some(index) = menu.item_for(c) {
                    self.run_menu_item(index);
                } else if c == 'j' {
                    menu.selected = if menu.selected >= last {
                        0
                    } else {
                        menu.selected + 1
                    };
                } else if c == 'k' {
                    menu.selected = if menu.selected == 0 {
                        last
                    } else {
                        menu.selected - 1
                    };
                }
            }
            _ => {}
        }
    }

    pub(super) fn handle_menu_mouse(&mut self, action: MouseAction) {
        let Some(menu) = self.menu.as_mut() else {
            self.mode = AppMode::Normal;
            return;
        };
        let last = menu.items.len().saturating_sub(1);
        match action {
            MouseAction::ScrollUp { .. } => menu.selected = menu.selected.saturating_sub(1),
            MouseAction::ScrollDown { .. } => menu.selected = (menu.selected + 1).min(last),
            MouseAction::Click { x, y }
            | MouseAction::DoubleClick { x, y }
            | MouseAction::RightClick { x, y } => match self.hits.at(x, y) {
                Some(Target::Item(index)) => self.run_menu_item(index),
                Some(Target::Key(key)) => self.dispatch_key_event(key.event()),
                Some(Target::Backdrop) | None => {
                    self.menu = None;
                    self.mode = AppMode::Normal;
                    // A right click elsewhere opens a menu there instead.
                    if let MouseAction::RightClick { .. } = action {
                        self.handle_mouse_action(action, crossterm::event::KeyModifiers::NONE);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// Show the selected entry in the system file manager.
    pub(super) fn reveal_selected(&mut self) {
        let Some(path) = self.get_selected_path() else {
            return;
        };
        match reveal(&path) {
            Ok(()) => {
                self.operation_message = Some((true, format!("Revealed in {}", file_manager())))
            }
            Err(error) => self.error = Some(format!("Could not reveal it: {error}")),
        }
    }

    /// Open the selected entry in the system's default application.
    pub(super) fn open_selected_default(&mut self) {
        let Some(path) = self.get_selected_path() else {
            return;
        };
        if cfg!(test) {
            self.last_opened = Some(path);
            return;
        }
        if let Err(error) = open::that_detached(&path) {
            self.error = Some(format!("Could not open it: {error}"));
        }
    }
}

/// Ask the file manager to show `path`, selected where it can.
fn reveal(path: &Path) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    if cfg!(test) {
        return Ok(());
    }
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("open");
        command.arg("-R").arg(path);
        command
    } else if cfg!(windows) {
        let mut select = std::ffi::OsString::from("/select,");
        select.push(path);
        let mut command = Command::new("explorer");
        command.arg(select);
        command
    } else {
        // Most Linux file managers cannot be told to select an entry, so
        // open the directory that holds it.
        let dir = path.parent().unwrap_or(path);
        return open::that_detached(dir);
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}
