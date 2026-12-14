//! Best-effort restoration, including partially initialized terminal sessions.
use std::io::{self, Write};

use std::sync::Once;

use crossterm::{
    cursor::Show,
    event::{DisableMouseCapture, EnableMouseCapture},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{DefaultTerminal, Terminal, backend::CrosstermBackend};

/// Arm before initialization: even a partially successful setup needs cleanup.
pub(crate) struct TerminalSession {
    armed: bool,
}

impl TerminalSession {
    pub(crate) fn new() -> Self {
        Self { armed: true }
    }

    pub(crate) fn restore(&mut self) -> io::Result<()> {
        self.armed = false;
        restore_terminal()
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.restore();
        }
    }
}

/// Take over the terminal: raw mode, the alternate screen and mouse capture.
///
/// Unlike `ratatui::try_init`, this installs no panic hook, so it can run again
/// after an external editor without chaining another hook each time. The
/// caller arms a [`TerminalSession`] first and installs the hook once with
/// [`install_panic_hook`].
pub(crate) fn init_terminal() -> io::Result<DefaultTerminal> {
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture)?;
    Terminal::new(CrosstermBackend::new(io::stdout()))
}

/// Restore the terminal when any thread panics, before the earlier hook
/// reports it. The release profile aborts on panic, so no destructor runs and
/// without this the shell is left in raw mode with mouse reporting on.
/// Installed once, however often the terminal is set up.
pub(crate) fn install_panic_hook() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        chain_panic_hook(|| {
            let _ = restore_terminal();
        });
    });
}

fn chain_panic_hook(restore: impl Fn() + Send + Sync + 'static) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        previous(info);
    }));
}

/// Restore the terminal and exit when the process is asked to stop (SIGTERM,
/// or SIGHUP when the terminal closes), instead of dying in raw mode. Must be
/// called within the runtime.
#[cfg(unix)]
pub(crate) fn restore_on_termination_signals() -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    tokio::spawn(async move {
        let code = tokio::select! {
            _ = terminate.recv() => 128 + libc::SIGTERM,
            _ = hangup.recv() => 128 + libc::SIGHUP,
        };
        let _ = restore_terminal();
        std::process::exit(code);
    });
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn restore_on_termination_signals() -> io::Result<()> {
    Ok(())
}

pub(crate) fn restore_terminal() -> io::Result<()> {
    restore_with(disable_raw_mode, &mut io::stdout())
}

fn restore_with(raw: impl FnOnce() -> io::Result<()>, output: &mut impl Write) -> io::Result<()> {
    // Do not short-circuit: output failure must not prevent raw-mode restoration,
    // and a failed step must not prevent the remaining escape sequences.
    let raw = raw();
    let mouse = execute!(output, DisableMouseCapture);
    let screen = execute!(output, LeaveAlternateScreen);
    let cursor = execute!(output, Show);
    raw.and(mouse).and(screen).and(cursor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_panic_restores_the_terminal_before_the_earlier_hook_reports_it() {
        // Hooks are process-wide; only this thread's panic counts.
        let thread = std::thread::current().id();
        let order = Arc::new(Mutex::new(Vec::new()));
        let restored = Arc::new(AtomicUsize::new(0));
        let saved = std::panic::take_hook();
        let earlier = order.clone();
        std::panic::set_hook(Box::new(move |_| {
            if std::thread::current().id() == thread {
                earlier.lock().unwrap().push("report");
            }
        }));
        let (log, count) = (order.clone(), restored.clone());
        chain_panic_hook(move || {
            if std::thread::current().id() == thread {
                log.lock().unwrap().push("restore");
                count.fetch_add(1, Ordering::SeqCst);
            }
        });
        let _ = std::panic::catch_unwind(|| panic!("worker failed"));
        std::panic::set_hook(saved);
        assert_eq!(*order.lock().unwrap(), ["restore", "report"]);
        assert_eq!(restored.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn raw_restore_failure_still_restores_screen_mouse_and_cursor() {
        let mut output = Vec::new();
        let error = restore_with(
            || Err(io::Error::other("raw restoration failed")),
            &mut output,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "raw restoration failed");
        let output = String::from_utf8(output).unwrap();
        // Windows changes mouse capture through the console API instead.
        #[cfg(unix)]
        assert!(output.contains("\x1b[?1000l"));
        assert!(output.contains("\x1b[?1049l"));
        assert!(output.contains("\x1b[?25h"));
    }

    #[test]
    fn output_failures_do_not_skip_raw_or_later_output_attempts() {
        struct BrokenOutput(usize);
        impl Write for BrokenOutput {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                self.0 += 1;
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut raw_called = false;
        let mut output = BrokenOutput(0);
        let error = restore_with(
            || {
                raw_called = true;
                Ok(())
            },
            &mut output,
        )
        .unwrap_err();
        assert!(raw_called);
        // On Windows the mouse step uses the console API, not this output, and
        // its own failure is the one reported.
        if cfg!(windows) {
            assert_eq!(output.0, 2);
        } else {
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
            assert_eq!(output.0, 3);
        }
    }
}
