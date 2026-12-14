//! File opener functionality for opening files with configured applications.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

use crate::app::state::FileOpeners;

/// Known text/code file extensions that should be opened with an editor.
const TEXT_EXTENSIONS: &[&str] = &[
    // Programming languages
    "rs",
    "py",
    "js",
    "ts",
    "jsx",
    "tsx",
    "go",
    "c",
    "cpp",
    "h",
    "hpp",
    "java",
    "kt",
    "swift",
    "rb",
    "php",
    "cs",
    "fs",
    "scala",
    "clj",
    "hs",
    "ml",
    "elm",
    "ex",
    "exs",
    "erl",
    "lua",
    "r",
    "jl",
    "nim",
    "zig",
    "v",
    "d",
    "pas",
    "pl",
    "pm",
    "tcl",
    "awk",
    "sed",
    // Web
    "html",
    "htm",
    "css",
    "scss",
    "sass",
    "less",
    "vue",
    "svelte",
    // Config/Data
    "json",
    "yaml",
    "yml",
    "toml",
    "xml",
    "ini",
    "conf",
    "cfg",
    // Shell/Scripts
    "sh",
    "bash",
    "zsh",
    "fish",
    "ps1",
    "bat",
    "cmd",
    // Documentation
    "txt",
    "rst",
    "adoc",
    "org",
    "tex",
    "bib",
    // Other
    "sql",
    "graphql",
    "proto",
    "dockerfile",
    "cmake",
];

/// Extensionless or dot-prefixed names of text files that
/// [`Path::extension`] never reports: `Makefile` has no extension and
/// `.gitignore` is all stem.
const TEXT_FILE_NAMES: &[&str] = &[
    "makefile",
    "gnumakefile",
    "dockerfile",
    "containerfile",
    "rakefile",
    "gemfile",
    "justfile",
    "procfile",
    "vagrantfile",
    "license",
    "readme",
    "changelog",
    ".gitignore",
    ".gitattributes",
    ".gitmodules",
    ".editorconfig",
    ".dockerignore",
    ".npmrc",
    ".env",
];

/// File types the system opener launches or installs rather than shows:
/// scripts and programs, installers, disk images and shortcuts. Opening one
/// by accident is not a harmless preview, so it is confirmed first.
const EXECUTABLE_EXTENSIONS: &[&str] = &[
    "command", "tool", "terminal", "workflow", "action", "scpt", "scptd", "app", "dmg", "pkg",
    "mpkg", "exe", "msi", "com", "scr", "lnk", "vbs", "wsf", "hta", "reg", "desktop", "jar",
    "appimage", "run", "deb", "rpm",
];

/// Result of attempting to open a file.
pub enum OpenResult {
    /// File was opened successfully.
    Opened,
    /// Need to suspend terminal for TUI app.
    NeedsSuspend(Command),
    /// Opening would run or install the file; say so and open only once the
    /// request is repeated.
    Confirm(String),
    /// Error opening file.
    Error(String),
}

/// Determine how to open a file based on its extension and user settings.
/// `confirmed` is whether the person has already been asked about opening a
/// file that would run or install; see [`OpenResult::Confirm`].
pub fn open_file(
    path: &Path,
    openers: &FileOpeners,
    editor_config: &opensesame::EditorConfig,
    confirmed: bool,
) -> OpenResult {
    let path = match std::path::absolute(path) {
        Ok(path) => path,
        Err(error) => return OpenResult::Error(format!("Cannot resolve file path: {error}")),
    };
    let path = path.as_path();
    let extension = path
        .extension()
        .and_then(OsStr::to_str)
        .map(|s| s.to_lowercase());

    match extension.as_deref() {
        // Markdown files
        Some("md" | "markdown") => open_markdown(path, openers, editor_config, confirmed),

        // Text/code files - use editor
        Some(ext) if is_text_extension(ext) => open_text(path, openers, editor_config),
        None if is_text_file_name(path) => open_text(path, openers, editor_config),

        // Other files - use system default
        _ => open_with_system(path, openers, confirmed),
    }
}

fn open_text(
    path: &Path,
    openers: &FileOpeners,
    editor_config: &opensesame::EditorConfig,
) -> OpenResult {
    if openers.text == "editor" {
        open_with_editor(path, editor_config)
    } else {
        custom_command(&openers.text, path)
    }
}

/// Check if an extension is a known text/code file type.
fn is_text_extension(ext: &str) -> bool {
    TEXT_EXTENSIONS.contains(&ext)
}

/// Whether the file's whole name marks it as text, for files `Path::extension`
/// reports none for: `Makefile`, `Dockerfile`, `.gitignore`.
fn is_text_file_name(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| TEXT_FILE_NAMES.contains(&name.to_lowercase().as_str()))
}

/// Whether the system opener would run or install `path` rather than show it.
fn runs_code_when_opened(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(OsStr::to_str)
        .map(str::to_lowercase);
    match extension {
        Some(extension) => EXECUTABLE_EXTENSIONS.contains(&extension.as_str()),
        // Without an extension, the permission bits are all that says it is a
        // program, and the system opener runs those.
        #[cfg(unix)]
        None => {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(path).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        }
        #[cfg(not(unix))]
        None => false,
    }
}

/// A configured opener, which may carry arguments (`glow -p`), run on `path`.
/// Split into words without a shell, so nothing in it is ever interpreted as
/// shell code.
fn custom_command(spec: &str, path: &Path) -> OpenResult {
    match command_from_words(spec) {
        Ok(mut command) => {
            command.arg(path);
            OpenResult::NeedsSuspend(command)
        }
        Err(error) => OpenResult::Error(format!("Cannot use opener: {error}")),
    }
}

/// `program args...` as a command, split the way a shell splits words
/// (quotes and backslashes), without running a shell.
fn command_from_words(spec: &str) -> std::io::Result<Command> {
    let invalid =
        |message: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, message.to_string());
    let words = shlex::split(spec).ok_or_else(|| invalid("unbalanced quotes"))?;
    let (program, arguments) = words
        .split_first()
        .ok_or_else(|| invalid("the command is empty"))?;
    let mut command = Command::new(program);
    command.args(arguments);
    Ok(command)
}

/// Open a markdown file.
fn open_markdown(
    path: &Path,
    openers: &FileOpeners,
    config: &opensesame::EditorConfig,
    confirmed: bool,
) -> OpenResult {
    let opener = &openers.md;

    // External treemd or other opener
    if opener == "treemd" {
        // Check if treemd is available
        if which_exists("treemd") {
            let mut cmd = Command::new("treemd");
            cmd.arg(path);
            return OpenResult::NeedsSuspend(cmd);
        } else {
            // Fallback to system open
            return open_with_system(path, openers, confirmed);
        }
    }

    // Custom opener
    if opener == "editor" {
        return open_with_editor(path, config);
    }

    if opener == "open" || opener == "system" {
        return open_with_system(path, openers, confirmed);
    }

    // Custom command
    custom_command(opener, path)
}

/// Open a file with the configured editor.
///
/// Resolution order:
/// 1. User config executable or editor kind (from settings)
/// 2. $VISUAL environment variable
/// 3. $EDITOR environment variable
/// 4. Fallback to vim
fn open_with_editor(path: &Path, config: &opensesame::EditorConfig) -> OpenResult {
    match editor_command(path, config) {
        Ok(command) => OpenResult::NeedsSuspend(command),
        Err(error) => OpenResult::Error(format!("Cannot configure editor: {error}")),
    }
}

pub(crate) fn editor_command(
    path: &Path,
    config: &opensesame::EditorConfig,
) -> std::io::Result<Command> {
    build_editor_command(
        path,
        config,
        std::env::var_os("VISUAL"),
        std::env::var_os("EDITOR"),
    )
}

fn build_editor_command(
    path: &Path,
    config: &opensesame::EditorConfig,
    visual: Option<std::ffi::OsString>,
    editor: Option<std::ffi::OsString>,
) -> std::io::Result<Command> {
    // The settings name one executable, which may have spaces in its path;
    // $VISUAL and $EDITOR are command lines by long convention (`code -w`).
    let configured = config
        .editor
        .as_ref()
        .map(std::ffi::OsString::from)
        .or_else(|| {
            config
                .editor_kind
                .as_ref()
                .map(|kind| kind.0.default_binary().into())
        });
    let (program, words) = match configured {
        Some(program) => (program, Vec::new()),
        None => {
            let from_environment = visual
                .filter(|value| !value.is_empty())
                .or_else(|| editor.filter(|value| !value.is_empty()));
            match from_environment {
                Some(value) => match value.to_str() {
                    Some(line) => {
                        let command = command_from_words(line).map_err(|error| {
                            std::io::Error::new(
                                error.kind(),
                                format!("$VISUAL or $EDITOR: {error}"),
                            )
                        })?;
                        (
                            command.get_program().to_owned(),
                            command.get_args().map(ToOwned::to_owned).collect(),
                        )
                    }
                    // Not text, so it cannot hold arguments: an executable path.
                    None => (value, Vec::new()),
                },
                None => ("vim".into(), Vec::new()),
            }
        }
    };
    if program.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "configured editor is empty",
        ));
    }
    // Treat the program as an executable name/path, never as shell code. An
    // absolute file operand cannot be mistaken for an option starting with '-'.
    let mut command = Command::new(program);
    command
        .args(words)
        .args(&config.args)
        .arg(std::path::absolute(path)?);
    command
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    Ok(command)
}

/// Open a file with the system default application.
fn open_with_system(path: &Path, openers: &FileOpeners, confirmed: bool) -> OpenResult {
    let opener = &openers.default;

    if opener == "open" || opener == "system" {
        if !confirmed && runs_code_when_opened(path) {
            return OpenResult::Confirm(format!(
                "{} would be run or installed, not just shown; open it again to go ahead",
                gravityfile_core::escape_filename(path.file_name().unwrap_or(path.as_os_str()))
            ));
        }
        match launch_with_system(path) {
            Ok(()) => OpenResult::Opened,
            Err(e) => OpenResult::Error(format!("Failed to open with system: {e}")),
        }
    } else {
        // Custom command
        custom_command(opener, path)
    }
}

/// Hand a file to the system's default application (the `open` crate, which
/// works across platforms).
#[cfg(not(test))]
fn launch_with_system(path: &Path) -> std::io::Result<()> {
    open::that_detached(path)
}

/// Tests never launch the real system opener: it would hand their fixture
/// files to whichever app claims them, and on macOS Archive Utility pops up
/// on the developer's screen for every `.bin`. The path is recorded instead.
#[cfg(test)]
fn launch_with_system(path: &Path) -> std::io::Result<()> {
    SYSTEM_OPENED.with(|opened| opened.borrow_mut().push(path.to_path_buf()));
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Files the system opener was asked to open on this thread.
    static SYSTEM_OPENED: std::cell::RefCell<Vec<std::path::PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Check if a command exists in PATH using the `which` crate (no subprocess).
fn which_exists(cmd: &str) -> bool {
    which::which(cmd).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn editor_settings_and_arguments_take_precedence_without_shell_parsing() {
        let config = opensesame::EditorConfig {
            editor: Some("/editor with spaces".into()),
            args: vec!["--wait".into(), "literal $(touch marker)".into()],
            ..Default::default()
        };
        let command = build_editor_command(
            Path::new("-option.txt"),
            &config,
            Some("visual".into()),
            Some("editor".into()),
        )
        .unwrap();
        assert_eq!(command.get_program(), "/editor with spaces");
        let arguments: Vec<_> = command.get_args().collect();
        assert_eq!(arguments[0], "--wait");
        assert_eq!(arguments[1], "literal $(touch marker)");
        assert_eq!(arguments[2], std::path::absolute("-option.txt").unwrap());
    }

    #[test]
    fn editor_environment_order_and_empty_values_are_consistent() {
        let config = opensesame::EditorConfig::default();
        for (visual, editor, expected) in [
            (Some("visual"), Some("editor"), "visual"),
            (Some(""), Some("editor"), "editor"),
            (None, Some(""), "vim"),
        ] {
            let command = build_editor_command(
                Path::new("file"),
                &config,
                visual.map(OsString::from),
                editor.map(OsString::from),
            )
            .unwrap();
            assert_eq!(command.get_program(), expected);
        }
        let config = opensesame::EditorConfig {
            editor: Some(String::new()),
            ..Default::default()
        };
        assert!(build_editor_command(Path::new("file"), &config, None, None).is_err());
    }

    #[test]
    fn editor_environment_may_carry_arguments_without_a_shell() {
        let config = opensesame::EditorConfig::default();
        for (editor, program, leading) in [
            ("code -w", "code", vec!["-w"]),
            ("nvim -u NONE", "nvim", vec!["-u", "NONE"]),
            ("emacsclient -t", "emacsclient", vec!["-t"]),
            (
                "'/Applications/My Editor/ed' --flag \"two words\"",
                "/Applications/My Editor/ed",
                vec!["--flag", "two words"],
            ),
            ("vim", "vim", vec![]),
        ] {
            let command = build_editor_command(
                Path::new("-file.txt"),
                &config,
                None,
                Some(OsString::from(editor)),
            )
            .unwrap();
            assert_eq!(command.get_program(), program, "{editor}");
            let arguments: Vec<_> = command.get_args().collect();
            assert_eq!(arguments[..leading.len()], leading[..], "{editor}");
            // The file stays one absolute operand, never an option.
            assert_eq!(
                arguments.last().unwrap(),
                &std::path::absolute("-file.txt").unwrap().as_os_str()
            );
            assert_eq!(arguments.len(), leading.len() + 1, "{editor}");
        }
        // Shell syntax is not interpreted: it is only words.
        let command = build_editor_command(
            Path::new("f"),
            &config,
            Some("ed $(touch marker); true".into()),
            None,
        )
        .unwrap();
        assert_eq!(command.get_program(), "ed");
        assert_eq!(command.get_args().next().unwrap(), "$(touch");
        // Unbalanced quotes are an error, not a guess.
        assert!(
            build_editor_command(Path::new("f"), &config, Some("ed 'oops".into()), None).is_err()
        );
    }

    #[test]
    fn text_files_are_recognised_by_name_when_they_have_no_extension() {
        let openers = FileOpeners::default();
        let config = opensesame::EditorConfig::with_editor("configured");
        for file in [
            "Makefile",
            "dockerfile",
            ".gitignore",
            ".editorconfig",
            "x.dockerfile",
        ] {
            assert!(
                matches!(
                    open_file(Path::new(file), &openers, &config, false),
                    OpenResult::NeedsSuspend(_)
                ),
                "{file}"
            );
        }
    }

    #[test]
    fn other_files_go_to_the_system_opener_which_tests_only_record() {
        let openers = FileOpeners::default();
        let config = opensesame::EditorConfig::default();
        SYSTEM_OPENED.with(|opened| opened.borrow_mut().clear());
        assert!(matches!(
            open_file(Path::new("copy-b.bin"), &openers, &config, false),
            OpenResult::Opened
        ));
        SYSTEM_OPENED.with(|opened| {
            assert_eq!(
                *opened.borrow(),
                [std::path::absolute("copy-b.bin").unwrap()]
            );
        });
    }

    #[test]
    fn programs_and_installers_need_confirming_before_the_system_opens_them() {
        let openers = FileOpeners::default();
        let config = opensesame::EditorConfig::default();
        for file in [
            "run.command",
            "Setup.EXE",
            "disk.dmg",
            "x.terminal",
            "flow.workflow",
        ] {
            assert!(
                matches!(
                    open_file(Path::new(file), &openers, &config, false),
                    OpenResult::Confirm(_)
                ),
                "{file}"
            );
        }
        assert!(runs_code_when_opened(Path::new("a.app")));
        assert!(!runs_code_when_opened(Path::new("photo.jpg")));
        assert!(!runs_code_when_opened(Path::new(
            "missing-without-extension"
        )));
    }

    #[test]
    fn markdown_honors_editor_config_and_text_honors_custom_opener() {
        let openers = FileOpeners {
            md: "editor".into(),
            text: "custom-text".into(),
            ..Default::default()
        };
        let config = opensesame::EditorConfig::with_editor("configured");
        for (file, expected) in [("note.md", "configured"), ("code.rs", "custom-text")] {
            let OpenResult::NeedsSuspend(command) =
                open_file(Path::new(file), &openers, &config, false)
            else {
                panic!("expected editor command")
            };
            assert_eq!(command.get_program(), expected);
            assert_eq!(
                command.get_args().last().unwrap(),
                std::path::absolute(file).unwrap()
            );
        }
    }
}
