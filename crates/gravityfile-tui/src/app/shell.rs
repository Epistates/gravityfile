//! `!`: run a shell command in the directory being viewed.
//!
//! The command runs in the user's shell with the terminal handed over, as
//! an editor is, so interactive programs work. Placeholders stand for the
//! selection, quoted for the shell:
//!
//! - `%s` the marked entries, or the one under the cursor
//! - `%f` the entry under the cursor
//! - `%d` the directory being viewed
//! - `%%` a literal `%`
//!
//! The same values are in the environment as `GRAV_SELECTION` (one path per
//! line), `GRAV_FILE` and `GRAV_DIR`. An empty command opens an interactive
//! shell there. Afterwards the directory is read again, since the command may
//! have changed it.

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent};

use super::App;
use super::input::{InputResult, InputState};
use super::state::AppMode;

/// Commands kept in the history.
const HISTORY_LIMIT: usize = 200;

/// The shell prompt's state.
#[derive(Debug, Default)]
pub(super) struct ShellPrompt {
    pub input: InputState,
    /// Earlier commands, oldest first.
    pub history: Vec<String>,
    /// Where Up and Down are in the history; `None` is the line being typed.
    browsing: Option<usize>,
    /// The line being typed, kept while browsing the history.
    draft: String,
}

/// A command ready to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellCommand {
    /// The command line for the shell, or `None` for an interactive shell.
    pub line: Option<String>,
    pub dir: PathBuf,
    pub env: Vec<(&'static str, String)>,
}

/// Quote `path` for a POSIX shell (or, on Windows, for `cmd`).
fn quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        shlex::try_quote(&text)
            .map(|quoted| quoted.into_owned())
            // A NUL cannot be in a path; quote what is left of it.
            .unwrap_or_else(|_| format!("'{}'", text.replace('\'', "'\\''").replace('\0', "")))
    }
}

/// Fill in `%s`, `%f`, `%d` and `%%` in `command`.
pub(crate) fn expand(
    command: &str,
    selection: &[PathBuf],
    file: Option<&Path>,
    dir: &Path,
) -> String {
    let mut out = String::with_capacity(command.len());
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('s') => {
                chars.next();
                let quoted: Vec<String> = selection.iter().map(|path| quote(path)).collect();
                out.push_str(&quoted.join(" "));
            }
            Some('f') => {
                chars.next();
                if let Some(file) = file {
                    out.push_str(&quote(file));
                }
            }
            Some('d') => {
                chars.next();
                out.push_str(&quote(dir));
            }
            Some('%') => {
                chars.next();
                out.push('%');
            }
            _ => out.push('%'),
        }
    }
    out
}

/// The history file, outside tests.
fn history_file() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    gravityfile_core::paths::Dirs::discover().map(|dirs| dirs.state.join("shell_history"))
}

fn load_history() -> Vec<String> {
    history_file()
        .and_then(|path| crate::config::read(&path).ok().flatten())
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

fn save_history(history: &[String]) {
    let Some(path) = history_file() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, history.join("\n") + "\n");
}

impl App {
    /// Open the shell prompt.
    pub(super) fn open_shell_prompt(&mut self) {
        let mut prompt = self.shell_prompt.take().unwrap_or_default();
        if prompt.history.is_empty() {
            prompt.history = load_history();
        }
        prompt.input = InputState::new();
        prompt.browsing = None;
        prompt.draft.clear();
        self.shell_prompt = Some(prompt);
        self.mode = AppMode::ShellPrompt;
    }

    pub(super) fn handle_shell_key(&mut self, key: KeyEvent) {
        let Some(prompt) = self.shell_prompt.as_mut() else {
            self.mode = AppMode::Normal;
            return;
        };
        match key.code {
            KeyCode::Up => {
                let next = match prompt.browsing {
                    None if prompt.history.is_empty() => return,
                    None => {
                        prompt.draft = prompt.input.buffer().to_string();
                        prompt.history.len() - 1
                    }
                    Some(index) => index.saturating_sub(1),
                };
                prompt.browsing = Some(next);
                prompt.input = InputState::with_initial(&prompt.history[next]);
                return;
            }
            KeyCode::Down => {
                match prompt.browsing {
                    Some(index) if index + 1 < prompt.history.len() => {
                        prompt.browsing = Some(index + 1);
                        prompt.input = InputState::with_initial(&prompt.history[index + 1]);
                    }
                    Some(_) => {
                        prompt.browsing = None;
                        prompt.input = InputState::with_initial(&prompt.draft);
                    }
                    None => {}
                }
                return;
            }
            _ => {}
        }
        match prompt.input.handle_key(key) {
            InputResult::Submit(line) => {
                self.mode = AppMode::Normal;
                let line = line.trim().to_string();
                if !line.is_empty() {
                    prompt.history.retain(|earlier| *earlier != line);
                    prompt.history.push(line.clone());
                    let excess = prompt.history.len().saturating_sub(HISTORY_LIMIT);
                    prompt.history.drain(..excess);
                    save_history(&prompt.history);
                }
                let command = self.shell_command((!line.is_empty()).then_some(line.as_str()));
                self.run_shell(command);
            }
            InputResult::Cancel => self.mode = AppMode::Normal,
            _ => {}
        }
    }

    /// The command line `line` (or an interactive shell) with its
    /// placeholders filled in for the current selection.
    pub(crate) fn shell_command(&self, line: Option<&str>) -> ShellCommand {
        let dir = self.nav.view_root.clone();
        let selection = self.targets();
        let file = self.get_selected_path();
        ShellCommand {
            line: line.map(|line| expand(line, &selection, file.as_deref(), &dir)),
            env: vec![
                (
                    "GRAV_SELECTION",
                    selection
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                (
                    "GRAV_FILE",
                    file.map(|path| path.display().to_string())
                        .unwrap_or_default(),
                ),
                ("GRAV_DIR", dir.display().to_string()),
            ],
            dir,
        }
    }

    /// Hand the terminal to `command`; the run loop runs it, waits for a
    /// key so its output can be read, and reads the directory again.
    pub(super) fn run_shell(&mut self, command: ShellCommand) {
        if !command.dir.is_dir() {
            self.error = Some(format!(
                "{} is not a directory on this machine",
                command.dir.display()
            ));
            return;
        }
        let shell = shell_program();
        let mut process = std::process::Command::new(&shell);
        if let Some(line) = &command.line {
            process
                .arg(if cfg!(windows) { "/C" } else { "-c" })
                .arg(line);
        }
        process.current_dir(&command.dir);
        for (name, value) in &command.env {
            process.env(name, value);
        }
        self.last_shell = Some(command.clone());
        self.pending_suspend_wait = command.line.is_some();
        self.pending_suspend_command = Some(process);
        self.refresh_after_suspend = Some(command.dir);
    }
}

/// The user's shell: `$SHELL`, else `/bin/sh`; `%COMSPEC%` or `cmd` on
/// Windows.
fn shell_program() -> std::ffi::OsString {
    if cfg!(windows) {
        std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd".into())
    } else {
        std::env::var_os("SHELL")
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| "/bin/sh".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_filled_and_quoted_for_the_shell() {
        let selection = [PathBuf::from("/a/one file"), PathBuf::from("/a/it's")];
        let file = Path::new("/a/one file");
        let dir = Path::new("/a");
        let expanded = expand(
            "du -sh %s && ls %d; echo %f 100%% %x",
            &selection,
            Some(file),
            dir,
        );
        if cfg!(windows) {
            assert!(expanded.contains("\"/a/one file\""), "{expanded}");
        } else {
            assert_eq!(
                expanded,
                "du -sh '/a/one file' \"/a/it's\" && ls /a; echo '/a/one file' 100% %x"
            );
            // What the shell would read back is the paths themselves.
            let words = shlex::split(&expand("%s", &selection, None, dir)).unwrap();
            assert_eq!(words, ["/a/one file", "/a/it's"]);
        }
    }

    #[test]
    fn a_trailing_percent_and_no_file_are_left_alone() {
        assert_eq!(expand("echo 5%", &[], None, Path::new("/")), "echo 5%");
        assert_eq!(expand("echo %f.", &[], None, Path::new("/")), "echo .");
    }
}
