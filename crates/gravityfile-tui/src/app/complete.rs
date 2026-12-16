//! Tab completion: directory names in typed paths, and command names in the
//! command palette.

use std::path::{Path, PathBuf};

use super::App;
use super::state::AppMode;

/// Choices shown under a prompt at most; more are summarised.
pub(crate) const MAX_CHOICES: usize = 200;

/// What Tab made of a typed path: the text to put in its place, when there
/// is one, and the directory names that are still possible.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PathCompletion {
    pub replacement: Option<String>,
    pub choices: Vec<String>,
}

/// A completion worked out off the UI thread, for the prompt text it was
/// asked for.
#[derive(Debug)]
pub(crate) struct Completed {
    pub id: u64,
    pub completion: PathCompletion,
}

/// The suggestions on show under a prompt.
#[derive(Debug, Clone, Default)]
pub(crate) struct Suggestions {
    /// The prompt text they were made for; editing it clears them.
    pub input: String,
    pub choices: Vec<String>,
}

/// Complete the last segment of `input` to the directories that start with
/// it. `input` is absolute, `~`-relative, or relative to `base`. The case of
/// a segment without capitals is ignored, as in search; dot directories are
/// offered only once a `.` is typed.
pub(crate) fn complete_path(input: &str, base: &Path, home: Option<&Path>) -> PathCompletion {
    if input == "~" {
        return PathCompletion {
            replacement: Some("~/".to_string()),
            choices: Vec::new(),
        };
    }
    let (typed_dir, partial) = match input.rfind(['/', std::path::MAIN_SEPARATOR]) {
        Some(index) => input.split_at(index + 1),
        None => ("", input),
    };
    let dir: PathBuf = if let Some(rest) = typed_dir.strip_prefix('~') {
        let Some(home) = home else {
            return PathCompletion::default();
        };
        home.join(rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]))
    } else if Path::new(typed_dir).is_absolute() {
        PathBuf::from(typed_dir)
    } else {
        base.join(typed_dir)
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return PathCompletion::default();
    };
    let ignore_case = !partial.chars().any(char::is_uppercase);
    let starts_with = |name: &str| {
        if ignore_case {
            name.to_lowercase().starts_with(&partial.to_lowercase())
        } else {
            name.starts_with(partial)
        }
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') && !partial.starts_with('.') {
                return None;
            }
            // Follows symbolic links, so a link to a directory is offered.
            (starts_with(&name) && entry.path().is_dir()).then_some(name)
        })
        .take(MAX_CHOICES + 1)
        .collect();
    names.sort_unstable_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b)));
    match names.as_slice() {
        [] => PathCompletion::default(),
        [only] => PathCompletion {
            replacement: Some(format!("{typed_dir}{only}/")),
            choices: Vec::new(),
        },
        _ => {
            let common = common_prefix(&names, ignore_case);
            let replacement = (common.chars().count() > partial.chars().count())
                .then(|| format!("{typed_dir}{common}"));
            PathCompletion {
                replacement,
                choices: names.into_iter().map(|name| name + "/").collect(),
            }
        }
    }
}

/// The longest start every name shares, spelled as the first name spells it.
fn common_prefix(names: &[String], ignore_case: bool) -> String {
    let Some(first) = names.first() else {
        return String::new();
    };
    let same = |a: char, b: char| {
        if ignore_case {
            a.to_lowercase().eq(b.to_lowercase())
        } else {
            a == b
        }
    };
    let mut length = first.chars().count();
    for name in &names[1..] {
        length = first
            .chars()
            .zip(name.chars())
            .take(length)
            .take_while(|&(a, b)| same(a, b))
            .count();
    }
    first.chars().take(length).collect()
}

/// The commands whose names start with the first word of `input`, while
/// that word is still being typed.
pub(crate) fn matching_commands(input: &str) -> Vec<&'static super::commands::CommandInfo> {
    let typed = input.trim_start();
    if typed.contains(char::is_whitespace) {
        return Vec::new();
    }
    super::commands::COMMANDS
        .iter()
        .filter(|command| command.name.starts_with(typed))
        .collect()
}

impl App {
    /// Tab in the go-to prompt or after `cd` in the command palette: look up
    /// the directories the last segment could be, off the UI thread, since
    /// a stalled mount must not freeze the interface.
    pub(super) fn request_path_completion(&mut self, input: String) {
        self.completion_seq += 1;
        let id = self.completion_seq;
        let base = self.nav.view_root.clone();
        let home = gravityfile_core::paths::home();
        let work = move || Completed {
            id,
            completion: complete_path(&input, &base, home.as_deref()),
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.finish_completion(work());
            return;
        };
        self.completions_in_flight += 1;
        let sender = self.completion_tx.clone();
        runtime.spawn_blocking(move || {
            let _ = sender.send(work());
        });
    }

    /// Apply a completion if the prompt is still as it was when Tab was
    /// pressed.
    pub(super) fn finish_completion(&mut self, completed: Completed) {
        if completed.id != self.completion_seq {
            return;
        }
        let PathCompletion {
            replacement,
            choices,
        } = completed.completion;
        let shown = match self.mode {
            AppMode::GoingTo => {
                let Some(input) = self.input_state.as_mut() else {
                    return;
                };
                if let Some(replacement) = replacement {
                    input.set_buffer(&replacement);
                }
                input.buffer().to_string()
            }
            AppMode::Command => {
                let Some(rest) = self.command_input.buffer().strip_prefix("cd ") else {
                    return;
                };
                let rest = rest.to_string();
                let value = format!("cd {}", replacement.unwrap_or(rest));
                self.command_input.set_buffer(&value);
                value
            }
            _ => return,
        };
        self.suggestions = (!choices.is_empty()).then_some(Suggestions {
            input: shown,
            choices,
        });
        self.needs_redraw = true;
    }

    /// Tab in the command palette: a directory after `cd`, else the command
    /// name as far as the commands it could be agree.
    pub(super) fn complete_command(&mut self) {
        let buffer = self.command_input.buffer().to_string();
        if let Some(rest) = buffer.strip_prefix("cd ") {
            self.request_path_completion(rest.to_string());
            return;
        }
        let matches = matching_commands(&buffer);
        let completed = match matches.as_slice() {
            [] => return,
            [only] => format!("{} ", only.name),
            _ => {
                let names: Vec<String> = matches.iter().map(|c| c.name.to_string()).collect();
                common_prefix(&names, false)
            }
        };
        if completed.len() > buffer.trim_start().len() {
            self.command_input.set_buffer(&completed);
        }
    }

    /// The directory choices for the prompt as it stands.
    pub(super) fn path_choices(&self, input: &str) -> &[String] {
        self.suggestions
            .as_ref()
            .filter(|suggestions| suggestions.input == input)
            .map_or(&[], |suggestions| &suggestions.choices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in ["src", "scripts", "Shared", ".secret", "target"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("script.sh"), b"").unwrap();
        std::fs::create_dir(dir.path().join("src/nested")).unwrap();
        dir
    }

    #[test]
    fn one_match_completes_to_the_directory() {
        let dir = tree();
        let done = complete_path("ta", dir.path(), None);
        assert_eq!(done.replacement.as_deref(), Some("target/"));
        assert!(done.choices.is_empty());
        let done = complete_path("src/n", dir.path(), None);
        assert_eq!(done.replacement.as_deref(), Some("src/nested/"));
    }

    #[test]
    fn several_matches_extend_to_what_they_share_and_list_the_rest() {
        let dir = tree();
        // Lowercase ignores case, so Shared counts; the file does not.
        let done = complete_path("s", dir.path(), None);
        assert_eq!(done.replacement, None);
        assert_eq!(done.choices, ["scripts/", "Shared/", "src/"]);
        let done = complete_path("sc", dir.path(), None);
        assert_eq!(done.replacement.as_deref(), Some("scripts/"));
        // A capital makes it exact.
        let done = complete_path("S", dir.path(), None);
        assert_eq!(done.replacement.as_deref(), Some("Shared/"));
    }

    #[test]
    fn absolute_and_home_paths_complete_and_dot_directories_wait_for_a_dot() {
        let dir = tree();
        let root = dir.path().display().to_string();
        let done = complete_path(&format!("{root}/ta"), Path::new("/"), None);
        assert_eq!(done.replacement, Some(format!("{root}/target/")));
        let done = complete_path("~/sr", Path::new("/"), Some(dir.path()));
        assert_eq!(done.replacement.as_deref(), Some("~/src/"));
        assert_eq!(
            complete_path("~", Path::new("/"), None)
                .replacement
                .as_deref(),
            Some("~/")
        );
        assert!(
            !complete_path("", dir.path(), None)
                .choices
                .contains(&".secret/".to_string())
        );
        let done = complete_path(".", dir.path(), None);
        assert_eq!(done.replacement.as_deref(), Some(".secret/"));
    }

    #[test]
    fn nothing_to_complete_changes_nothing() {
        let dir = tree();
        assert_eq!(
            complete_path("zzz", dir.path(), None),
            PathCompletion::default()
        );
        assert_eq!(
            complete_path("missing/a", dir.path(), None),
            PathCompletion::default()
        );
    }

    #[test]
    fn commands_match_while_their_name_is_typed() {
        let names = |input| {
            matching_commands(input)
                .iter()
                .map(|command| command.name)
                .collect::<Vec<_>>()
        };
        assert!(names("").len() > 10);
        assert!(names("th").contains(&"theme"));
        assert!(names("th").iter().all(|name| name.starts_with("th")));
        assert!(names("theme ").is_empty(), "arguments are not commands");
    }
}
