//! Startup-only terminal probing: graphics support and the background
//! colour. No reader survives the query deadline.
use ratatui::style::Color;
use ratatui_image::picker::Picker;

/// What the terminal said about itself.
#[derive(Default)]
pub(crate) struct TerminalReport {
    /// How to draw images, when they were asked about.
    pub picker: Option<Picker>,
    /// The background colour, from its reply to OSC 11.
    pub background: Option<Color>,
}

/// The OSC 11 query for the background colour. Terminals that do not know it
/// stay silent, and the status request that ends every query still answers.
#[cfg(unix)]
const BACKGROUND_QUERY: &str = "\x1b]11;?\x1b\\";

/// Ask the terminal about graphics (when `graphics`) and its background in
/// one round trip.
#[cfg(unix)]
pub(crate) fn query_terminal(graphics: bool) -> std::io::Result<TerminalReport> {
    use std::io::Write;
    let mut query = String::from(BACKGROUND_QUERY);
    if graphics {
        let is_tmux = std::env::var_os("TMUX").is_some();
        query.push_str(&ratatui_image::picker::cap_parser::Parser::query(
            is_tmux,
            ratatui_image::picker::cap_parser::QueryStdioOptions::default(),
        ));
    } else {
        // Device status: every terminal answers, which ends the wait.
        query.push_str("\x1b[5n");
    }
    let mut output = std::io::stdout().lock();
    output.write_all(query.as_bytes())?;
    output.flush()?;
    drop(output);
    let remote = ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"]
        .iter()
        .any(|name| std::env::var_os(name).is_some());
    let (responses, background) = read_responses(libc::STDIN_FILENO, query_timeout(remote))?;
    Ok(TerminalReport {
        picker: graphics.then(|| picker_from(responses)),
        background,
    })
}

#[cfg(unix)]
fn picker_from(responses: Vec<ratatui_image::picker::cap_parser::Response>) -> Picker {
    use ratatui_image::picker::ProtocolType;
    use ratatui_image::picker::cap_parser::Response;
    let mut font = (10, 20);
    let mut protocol = None;
    for response in responses {
        match response {
            Response::CellSize(Some((width, height))) if width > 0 && height > 0 => {
                font = (width, height)
            }
            Response::Kitty => protocol = Some(ProtocolType::Kitty),
            Response::Sixel if protocol.is_none() => protocol = Some(ProtocolType::Sixel),
            _ => {}
        }
    }
    // ratatui-image has deprecated `from_fontsize` since 9.0.0 in favour of
    // `from_query_stdio` or `halfblocks`, and neither fits here. In 12.0.0
    // `from_query_stdio` does restore the terminal mode and no longer leaves a
    // reader behind, but it reads stdin 64 bytes at a time, so keystrokes typed
    // while it waits can be swallowed along with the reply, and it waits up to
    // 2 s. `halfblocks` gives up Kitty, Sixel and iTerm2 images. We have
    // already queried the terminal above, a byte at a time, and
    // `from_fontsize` is the only constructor that takes the font size we found
    // while keeping its tmux and iTerm2 detection. Re-check this against each
    // ratatui-image release; the day `from_fontsize` goes, `halfblocks` plus
    // `set_protocol_type` is the way out.
    #[allow(deprecated)]
    let mut picker = Picker::from_fontsize(font.into());
    if !matches!(picker.protocol_type(), ProtocolType::Iterm2)
        && let Some(protocol) = protocol
    {
        picker.set_protocol_type(protocol);
    }
    picker
}

// Console probing needs a separately qualified cancellable reader on Windows.
// Halfblocks retain image previews without starting a detached stdin reader.
#[cfg(not(unix))]
pub(crate) fn query_terminal(graphics: bool) -> std::io::Result<TerminalReport> {
    Ok(TerminalReport {
        picker: graphics.then(Picker::halfblocks),
        background: None,
    })
}

/// Takes OSC replies out of the terminal's answer, keeping the background
/// colour, and passes everything else on to the capability parser, which
/// does not know them.
#[cfg(unix)]
#[derive(Default)]
struct OscFilter {
    state: OscState,
    body: String,
    background: Option<Color>,
}

#[cfg(unix)]
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum OscState {
    #[default]
    Ground,
    Escape,
    Osc,
    OscEscape,
}

#[cfg(unix)]
impl OscFilter {
    /// Feed one byte; what the capability parser should see goes to `out`.
    fn push(&mut self, byte: u8, out: &mut Vec<char>) {
        const ESC: u8 = 0x1b;
        match (self.state, byte) {
            (OscState::Ground, ESC) => self.state = OscState::Escape,
            (OscState::Ground, byte) => out.push(char::from(byte)),
            (OscState::Escape, b']') => {
                self.body.clear();
                self.state = OscState::Osc;
            }
            (OscState::Escape, ESC) => out.push(char::from(ESC)),
            (OscState::Escape, byte) => {
                out.extend([char::from(ESC), char::from(byte)]);
                self.state = OscState::Ground;
            }
            (OscState::Osc, 0x07) => self.finish(),
            (OscState::Osc, ESC) => self.state = OscState::OscEscape,
            (OscState::Osc, byte) => {
                // A colour reply is short; a longer one is not ours to keep.
                if self.body.len() < 64 {
                    self.body.push(char::from(byte));
                }
            }
            (OscState::OscEscape, byte) => {
                self.finish();
                if byte == ESC {
                    self.state = OscState::Escape;
                } else if byte != b'\\' {
                    out.push(char::from(byte));
                }
            }
        }
    }

    fn finish(&mut self) {
        if let Some(spec) = self.body.strip_prefix("11;") {
            self.background = crate::theme::parse_osc_color(spec.trim());
        }
        self.state = OscState::Ground;
    }
}

/// How long a terminal gets to answer the graphics query: a local one answers
/// at once, but over SSH the reply travels the whole round trip. A reply that
/// arrives after the deadline reaches the key reader as if it were typed.
#[cfg(unix)]
fn query_timeout(remote: bool) -> std::time::Duration {
    std::time::Duration::from_millis(if remote { 2000 } else { 250 })
}

/// Extra time, once, after the deadline, for a reply already on its way.
#[cfg(unix)]
const LATE_REPLY_GRACE: std::time::Duration = std::time::Duration::from_millis(100);

#[cfg(unix)]
type Replies = (
    Vec<ratatui_image::picker::cap_parser::Response>,
    Option<Color>,
);

#[cfg(unix)]
fn read_responses(
    fd: std::os::fd::RawFd,
    timeout: std::time::Duration,
) -> std::io::Result<Replies> {
    read_responses_with_grace(fd, timeout, LATE_REPLY_GRACE)
}

#[cfg(unix)]
fn read_responses_with_grace(
    fd: std::os::fd::RawFd,
    timeout: std::time::Duration,
    grace: std::time::Duration,
) -> std::io::Result<Replies> {
    use ratatui_image::picker::cap_parser::{Parser, Response};
    use std::io::{Error, ErrorKind};
    let started = std::time::Instant::now();
    let mut timeout = timeout;
    let mut graced = false;
    let mut parser = Parser::new();
    let mut osc = OscFilter::default();
    let mut passed = Vec::new();
    let mut responses = Vec::new();
    // Bound malformed/incomplete terminal replies as well as elapsed time.
    for _ in 0..8192 {
        loop {
            let remaining = match timeout.checked_sub(started.elapsed()) {
                Some(remaining) => remaining,
                None if !graced => {
                    graced = true;
                    timeout += grace;
                    continue;
                }
                None => {
                    return Err(Error::new(
                        ErrorKind::TimedOut,
                        "terminal graphics query timed out",
                    ));
                }
            };
            let mut descriptor = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll receives one initialized descriptor for this call.
            let result = unsafe {
                libc::poll(
                    &mut descriptor,
                    1,
                    remaining.as_millis().clamp(1, i32::MAX as u128) as i32,
                )
            };
            if result < 0 {
                let error = Error::last_os_error();
                if error.kind() == ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if result == 0 {
                continue;
            }
            if descriptor.revents & libc::POLLIN == 0 {
                return Err(Error::new(
                    ErrorKind::UnexpectedEof,
                    "terminal query input closed",
                ));
            }
            break;
        }
        let mut byte = 0u8;
        // SAFETY: startup owns stdin exclusively; poll established readability.
        // Reading one byte prevents consuming keystrokes following a status reply.
        let count = unsafe { libc::read(fd, (&mut byte as *mut u8).cast(), 1) };
        if count != 1 {
            return Err(if count < 0 {
                Error::last_os_error()
            } else {
                Error::new(ErrorKind::UnexpectedEof, "terminal query input closed")
            });
        }
        passed.clear();
        osc.push(byte, &mut passed);
        for &c in &passed {
            for response in parser.push(c) {
                if response == Response::Status {
                    return Ok((responses, osc.background));
                }
                responses.push(response);
            }
        }
    }
    Err(Error::new(
        ErrorKind::InvalidData,
        "terminal graphics reply exceeds 8192 bytes",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::{fd::AsRawFd, unix::net::UnixStream},
        time::Duration,
    };
    #[test]
    fn silent_query_times_out_without_a_reader_consuming_later_input() {
        let (mut input, mut peer) = UnixStream::pair().unwrap();
        assert_eq!(
            read_responses(input.as_raw_fd(), Duration::from_millis(10))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::TimedOut
        );
        peer.write_all(b":q").unwrap();
        let mut bytes = [0; 2];
        input.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b":q");
    }
    #[test]
    fn a_reply_just_after_the_deadline_is_still_read_not_left_for_the_keys() {
        let (mut input, mut peer) = UnixStream::pair().unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            peer.write_all(b"\x1b[6;20;10t\x1b[0n").unwrap();
            peer
        });
        // A grace far longer than the delay keeps this about the late reply
        // being read, not about how soon a busy machine runs the writer.
        let (responses, _) = read_responses_with_grace(
            input.as_raw_fd(),
            Duration::from_millis(10),
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(!responses.is_empty());
        let mut peer = writer.join().unwrap();
        // Nothing of the reply is left behind to be read as keys.
        peer.write_all(b"k").unwrap();
        let mut key = [0];
        input.read_exact(&mut key).unwrap();
        assert_eq!(&key, b"k");
    }

    #[test]
    fn the_background_reply_is_read_with_either_terminator_and_kept_from_the_parser() {
        for reply in [
            &b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\\x1b[6;20;10t\x1b[0nj"[..],
            &b"\x1b]11;rgb:ffff/ffff/ffff\x07\x1b[6;20;10t\x1b[0nj"[..],
        ] {
            let (mut input, mut peer) = UnixStream::pair().unwrap();
            peer.write_all(reply).unwrap();
            let (responses, background) =
                read_responses(input.as_raw_fd(), Duration::from_secs(1)).unwrap();
            assert_eq!(background, Some(Color::Rgb(255, 255, 255)));
            assert!(
                responses.contains(&ratatui_image::picker::cap_parser::Response::CellSize(
                    Some((10, 20))
                ))
            );
            let mut key = [0];
            input.read_exact(&mut key).unwrap();
            assert_eq!(&key, b"j");
        }
    }

    #[test]
    fn a_terminal_that_ignores_the_background_query_still_answers() {
        let (input, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(b"\x1b[0n").unwrap();
        let (responses, background) =
            read_responses(input.as_raw_fd(), Duration::from_secs(1)).unwrap();
        assert!(responses.is_empty());
        assert_eq!(background, None);
    }

    #[test]
    fn the_grace_for_a_late_reply_is_short_but_not_instant() {
        assert!(LATE_REPLY_GRACE >= Duration::from_millis(50));
        assert!(LATE_REPLY_GRACE <= Duration::from_millis(500));
    }

    #[test]
    fn the_deadline_is_longer_over_ssh() {
        assert!(query_timeout(true) >= Duration::from_secs(1));
        assert!(query_timeout(false) < query_timeout(true));
    }

    #[test]
    fn query_stops_at_status_and_preserves_trailing_keys() {
        let (mut input, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(b"\x1b[6;20;10t\x1b[0nq").unwrap();
        let (responses, _) = read_responses(input.as_raw_fd(), Duration::from_secs(1)).unwrap();
        assert!(
            responses.contains(&ratatui_image::picker::cap_parser::Response::CellSize(
                Some((10, 20))
            ))
        );
        let mut key = [0];
        input.read_exact(&mut key).unwrap();
        assert_eq!(&key, b"q");
    }
}
