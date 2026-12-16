//! The system clipboard, for copying paths and names.
//!
//! Text goes to the platform's clipboard tool when there is one
//! (`pbcopy`, `wl-copy`, `xclip`, `xsel`, `clip.exe`), and through the
//! terminal with OSC 52 otherwise, which works over SSH and in tmux with
//! `set-clipboard on`. Over SSH only OSC 52 is used, since the local tools
//! would fill the remote machine's clipboard.

use std::io::Write;
use std::process::{Command, Stdio};

/// How text reached the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The platform's clipboard tool took it.
    System,
    /// It was handed to the terminal (OSC 52), which may or may not allow it.
    Terminal,
}

/// The OSC 52 sequence that asks the terminal to put `text` on the
/// clipboard.
pub fn osc52(text: &str) -> String {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    format!("\x1b]52;c;{encoded}\x07")
}

/// Whether this session runs over SSH, where the local clipboard tools
/// would reach the wrong machine.
fn remote() -> bool {
    ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
}

/// The clipboard tools to try on this platform, in order.
fn tools() -> Vec<(&'static str, &'static [&'static str])> {
    if cfg!(target_os = "macos") {
        vec![("pbcopy", &[])]
    } else if cfg!(windows) {
        vec![("clip.exe", &[])]
    } else {
        let mut tools: Vec<(&'static str, &'static [&'static str])> = Vec::new();
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            tools.push(("wl-copy", &["--type", "text/plain"]));
        }
        if std::env::var_os("DISPLAY").is_some() {
            tools.push(("xclip", &["-selection", "clipboard"]));
            tools.push(("xsel", &["--clipboard", "--input"]));
        }
        tools
    }
}

/// Hand `text` to the first clipboard tool that takes it.
fn copy_with_tool(text: &str) -> bool {
    for (program, args) in tools() {
        let Ok(path) = which::which(program) else {
            continue;
        };
        let child = Command::new(path)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            continue;
        };
        let written = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
        // The X11 tools fork a server and return; the rest exit once read.
        if written && child.wait().is_ok_and(|status| status.success()) {
            return true;
        }
    }
    false
}

/// Put `text` on the clipboard. Returns the route taken; for
/// [`Route::Terminal`] the caller writes [`osc52`] to the terminal.
pub fn copy(text: &str) -> Route {
    // Tests never touch the real clipboard.
    if cfg!(test) || remote() || !copy_with_tool(text) {
        Route::Terminal
    } else {
        Route::System
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_encodes_the_text_in_base64_for_the_clipboard_selection() {
        assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
        // Control characters in a name travel encoded, never raw.
        let sequence = osc52("a\x1b]0;x\x07b");
        assert_eq!(sequence.matches('\x1b').count(), 1);
        assert_eq!(sequence.matches('\x07').count(), 1);
    }

    #[test]
    fn tests_never_reach_the_system_clipboard() {
        assert_eq!(copy("nothing to see"), Route::Terminal);
    }
}
