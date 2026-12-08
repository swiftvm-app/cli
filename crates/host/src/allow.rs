//! Having a Mac guest let its agent read what is on its screen as a tree of parts, and work it.
//!
//! macOS takes that from someone at its screen and from nobody else: a switch in System Settings
//! under Privacy & Security, and the account's password. This is that someone. It has the
//! machine's own screen, pointer and keyboard, and the agent, which can't read the screen yet,
//! knows where System Settings' window is: so it finds the line of the list that names the
//! agent, clicks the switch at the end of it, and types the password where macOS asks for it.
//! The grant is then asked of the agent, and not taken for done because the clicks were made.

use std::time::{Duration, Instant};

use proto::desktop::Trusted;

use crate::elements::Rect;
use crate::{Button, Error, ErrorCode, GuestOs, Host, Result, Session, ocr};

/// What System Settings calls the line of the agent in its lists: the identifier it is signed
/// with, `app.swiftvm.svm-agent`. Its text is read off the pixels, so only the part that is the
/// agent's own is looked for.
fn listed_name() -> String {
    format!("{}-agent", proto::NAME.to_lowercase())
}
/// How far in from the window's right edge the middle of a line's switch is, in points: the
/// window's margin, the list's own, and half the switch.
const SWITCH_INSET: f64 = 49.0;
/// Each permission takes a switch and a password. A switch that was on for an older copy of the
/// agent goes off at the first click, so it may take another round.
const ROUNDS: usize = 4;

/// Where to click to turn the switch of the line `line` in the window `window`, in points: at
/// the line's height, at the end of the list. `None` if the geometry can't be used.
pub fn switch_place(line: Rect, window: Rect) -> Option<(f64, f64)> {
    if !inside(line, window) {
        return None;
    }
    let x = (window.x + window.width) as f64 - SWITCH_INSET;
    let y = line.y as f64 + line.height as f64 / 2.0;
    (x > window.x as f64).then_some((x, y))
}

/// Whether a line of text lies within a window.
fn inside(line: Rect, window: Rect) -> bool {
    window.width > 0
        && window.height > 0
        && line.x >= window.x
        && line.y >= window.y
        && line.x + line.width <= window.x + window.width
        && line.y + line.height <= window.y + window.height
}

fn rect(frame: [i64; 4]) -> Rect {
    Rect::new(frame[0], frame[1], frame[2], frame[3])
}

fn failed(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::Guest, message)
}

/// Asks until `condition` holds of what the agent says, or `patience` is over. Returns the last
/// answer.
fn wait_for(
    session: &Session<'_>,
    patience: Duration,
    condition: impl Fn(&Trusted) -> bool,
) -> Result<Trusted> {
    let deadline = Instant::now() + patience;
    loop {
        // An agent that is busy, or restarting its helper, as it does after a login, answers
        // again in a moment.
        match session.trust(false) {
            Ok(state) if condition(&state) || Instant::now() >= deadline => return Ok(state),
            Ok(_) => {}
            Err(error)
                if matches!(error.code, ErrorCode::Guest | ErrorCode::Io | ErrorCode::TimedOut)
                    && Instant::now() < deadline => {}
            Err(error) => return Err(error),
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

impl Host {
    /// Has macOS in the guest of `name` let its agent read and work the screen, and says what it
    /// is doing as it goes. Returns once it does, and at once if it did already.
    pub fn allow(&self, name: &str, password: &str, say: &mut dyn FnMut(&str)) -> Result<()> {
        let directory = self.store().find(name)?;
        if crate::Config::load(&directory)?.os != GuestOs::Macos {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!(
                    "Only a macOS guest asks before its screen is read as a tree. \"{name}\" needs nothing allowed."
                ),
            ));
        }
        // The password is typed on the machine's keyboard: its keys are those of a US keyboard.
        if password.is_empty() || password.contains(['\n', '\r']) || crate::keys::text(password).is_err() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "The password has to be typed on the machine's keyboard, which has the keys of a US keyboard. This one has characters that none of them types.",
            ));
        }
        let session = self.session(name)?;
        let mut state = wait_for(&session, Duration::from_secs(20), |_| true)?;
        if state.accessibility {
            return Ok(());
        }
        // A guest that had nothing to do has turned its display off, and shows no settings on it.
        self.press_keys(name, &["shift".to_string()])?;
        // An agent from before it said who is logged in answers for the one it can ask.
        let nobody = |state: &Trusted| !state.logged_in && !state.session;
        if nobody(&state) {
            // The password is typed at the login window and nowhere else: the agent says that it
            // is what is in front, and one that doesn't say is too old to be told where it goes.
            if state.login_window.is_none() {
                return Err(failed(
                    "The agent in the guest is too old to say whether the login window is what is on the screen, so no password was typed. Update the tools in it (restart the machine after updating svm) and try again.",
                ));
            }
            if state.login_window != Some(true) {
                state = wait_for(&session, Duration::from_secs(20), |state| {
                    state.login_window == Some(true) || !nobody(state)
                })?;
            }
            if nobody(&state) && state.login_window != Some(true) {
                return Err(failed(
                    "Nobody is logged in at the guest's screen, but the login window isn't what is in front of it, so no password was typed. See to what lies over it and try again.",
                ));
            }
        }
        if nobody(&state) {
            say("Signing in");
            self.type_text(name, password)?;
            self.press_keys(name, &["Return".to_string()])?;
            state = wait_for(&session, Duration::from_secs(90), |state| !nobody(state))?;
            if nobody(&state) {
                return Err(failed(
                    "Nobody is logged in at the guest's screen, and the password didn't sign in. It has to be that of the account the machine was created with.",
                ));
            }
        }
        if !state.session {
            // Someone is logged in, and what the agent runs there hasn't answered yet. Nothing
            // is typed: what has the keyboard is not known to be a question for a password.
            state = wait_for(&session, Duration::from_secs(90), |state| state.session)?;
            if !state.session {
                return Err(failed(
                    "Someone is logged in at the guest's screen, but the agent's helper in their session doesn't answer, so nothing was allowed. Log out at the guest's screen, or restart the machine, and try again.",
                ));
            }
        }
        // A window of the settings was in front that wasn't known for the question.
        let mut unrecognised = false;
        for _ in 0..ROUNDS {
            if state.accessibility {
                break;
            }
            say("Allowing Accessibility");
            state = session.trust(true)?;
            if state.accessibility {
                break;
            }
            unrecognised |= self.turn_on(name, &session, password, state)?;
            state = wait_for(&session, Duration::from_secs(4), |state| state.accessibility)?;
        }
        let state = wait_for(&session, Duration::from_secs(10), |state| state.accessibility)?;
        // Settings has done its work, and is in the way of whatever comes next.
        _ = self.press_keys(name, &["cmd+q".to_string()]);
        if state.accessibility {
            return Ok(());
        }
        let note = if unrecognised {
            " A window of System Settings was in front of its list, but what it shows wasn't recognised as a question for the password, so nothing was typed."
        } else {
            ""
        };
        Err(failed(format!(
            "The switch for the agent didn't stay on, so Accessibility isn't allowed. In the guest, turn on {} under System Settings > Privacy & Security.{note}",
            listed_name()
        )))
    }

    /// Whether what is in front is a question for the password. The system's own program for it is
    /// known by its name. A smaller window of the settings, in front of theirs, is one only if
    /// it says so: what it shows is read off the screen, and has the word.
    fn asks(&self, name: &str, state: &Trusted) -> Result<bool> {
        if state.sheet {
            return Ok(true);
        }
        let Some(frame) = state.question else {
            return Ok(false);
        };
        let window = rect(frame);
        let picture = self.screenshot(name)?;
        Ok(ocr::lines(&picture).is_some_and(|lines| {
            lines
                .iter()
                .any(|line| line.text.to_lowercase().contains("passw") && inside(line.frame, window))
        }))
    }

    /// Turns on the switch of the agent in the list that System Settings shows, and gives the
    /// password where it is asked for.
    fn turn_on(&self, name: &str, session: &Session<'_>, password: &str, shown: Trusted) -> Result<bool> {
        // The window opens before its list is filled in, and the agent is added to the list a
        // moment after it asked: the window is asked for again each time, and the list read again.
        let settled = wait_for(session, Duration::from_secs(20), |state| {
            state.settings.is_some() || state.sheet
        })?;
        let mut state = if settled.settings.is_some() || settled.sheet {
            settled
        } else {
            shown
        };
        if !self.asks(name, &state)? {
            let deadline = Instant::now() + Duration::from_secs(15);
            let place = loop {
                if let Some(frame) = state.settings {
                    let listed = listed_name();
                    let window = rect(frame);
                    let picture = self.screenshot(name)?;
                    // The name is also on a notification that may lie over the window, which is no
                    // line of the list: the one that is in the window, and is only the name, is.
                    let found = ocr::lines(&picture).and_then(|lines| {
                        lines
                            .into_iter()
                            .filter(|line| line.text.to_lowercase().contains(&listed))
                            .filter_map(|line| switch_place(line.frame, window).map(|place| (line, place)))
                            .min_by_key(|(line, _)| line.text.chars().count())
                    });
                    if let Some((_, place)) = found {
                        break place;
                    }
                }
                if Instant::now() >= deadline {
                    return Err(failed(format!(
                        "System Settings in \"{name}\" doesn't show {} in its list. If something lies over the window, or the screen is locked, see to that and try again.",
                        listed_name()
                    )));
                }
                std::thread::sleep(Duration::from_secs(1));
                state = session.trust(false)?;
            };
            self.click(name, place.0, place.1, Button::Left, 1)?;
            state = wait_for(session, Duration::from_secs(4), |state| {
                state.accessibility || state.sheet || state.question.is_some()
            })?;
        }
        let mut unrecognised = false;
        if !state.accessibility && self.asks(name, &state)? {
            // The question is there before it listens: what is typed while it still slides into
            // place is lost, and the rest goes to the settings' sidebar instead.
            std::thread::sleep(Duration::from_secs(3));
            // The password goes to the question and to nothing else: it is asked again that
            // the question is what is in front, which is the agent's to say.
            let now = wait_for(session, Duration::from_secs(5), |_| true)?;
            if !self.asks(name, &now)? {
                if now.accessibility {
                    return Ok(false);
                }
                return Err(failed(format!(
                    "The question for the password in \"{name}\" isn't in front of the screen any more, so nothing was typed. See to what lies over it and try again."
                )));
            }
            self.type_text(name, password)?;
            self.press_keys(name, &["Return".to_string()])?;
            let after = wait_for(session, Duration::from_secs(15), |state| {
                !state.sheet && state.question.is_none()
            })?;
            if after.sheet || after.question.is_some() {
                // Still asking: it shook its head.
                _ = self.press_keys(name, &["Escape".to_string()]);
                return Err(failed(format!(
                    "macOS in \"{name}\" didn't take the password. It has to be that of an administrator's account that is logged in at the guest's screen."
                )));
            }
        } else if !state.accessibility && state.question.is_some() && !state.sheet {
            unrecognised = true;
        }
        Ok(unrecognised)
    }
}

/// What macOS keeps in /etc/kcpassword to sign an account in at startup: the password, a zero
/// after it, and zeros up to a multiple of 12 bytes, each byte exclusive-or'd with a fixed key
/// that repeats. It is no secret from root, who can read the account's password in any case.
fn kcpassword(password: &str) -> String {
    const KEY: [u8; 11] = [0x7d, 0x89, 0x52, 0x23, 0xd2, 0xbc, 0xdd, 0xea, 0xa3, 0xb9, 0x1f];
    let mut bytes = password.as_bytes().to_vec();
    bytes.resize((bytes.len() + 1).div_ceil(12) * 12, 0);
    bytes
        .iter()
        .enumerate()
        .map(|(at, byte)| format!("{:02x}", byte ^ KEY[at % KEY.len()]))
        .collect()
}

impl Host {
    /// Has the Mac of `name` sign `user` in by itself when it starts, so that there is a desktop
    /// to read, in this machine and in every machine made from an image saved from it.
    pub fn sign_in_automatically(&self, name: &str, user: &str, password: &str) -> Result<()> {
        // The file is made readable by nobody but its owner from the first byte, and what goes
        // into it comes in on the standard input, not on any list of programs and arguments.
        let script = format!(
            "umask 077 && xxd -r -p > /etc/kcpassword && chown root:wheel /etc/kcpassword && chmod 600 /etc/kcpassword && defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser '{}'",
            user.replace('\'', "")
        );
        let options = crate::ExecOptions {
            arguments: vec!["sh".into(), "-c".into(), script],
            user: Some("root".into()),
            timeout: Some(Duration::from_secs(30)),
            ..crate::ExecOptions::default()
        };
        let input: Box<dyn std::io::Read + Send> =
            Box::new(std::io::Cursor::new(kcpassword(password).into_bytes()));
        let (mut output, mut errors) = (Vec::new(), Vec::new());
        let ended = self.exec(name, options, Some(input), &mut output, &mut errors)?;
        if let Some(error) = ended.error {
            return Err(error);
        }
        if !ended.success() {
            return Err(failed(format!(
                "The Mac couldn't be set to sign in by itself: {}",
                String::from_utf8_lossy(&errors).trim()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_inside_a_window_only_if_all_of_it_is() {
        let window = Rect::new(100, 100, 200, 100);
        assert!(inside(Rect::new(110, 110, 50, 12), window));
        assert!(!inside(Rect::new(90, 110, 50, 12), window));
        assert!(!inside(Rect::new(280, 110, 50, 12), window));
        assert!(!inside(Rect::new(110, 110, 50, 12), Rect::new(100, 100, 0, 0)));
    }

    #[test]
    fn the_password_for_signing_in_is_kept_the_way_macos_keeps_it() {
        // Known from a Mac that signed this account in by itself.
        assert_eq!(kcpassword("tester-pw-1"), "09ec2157b7cef09ad4942e7d");
        // A password that fills a block exactly still ends in a zero, which takes a block more.
        assert_eq!(kcpassword("abcdefghijk").len(), 24);
        assert_eq!(kcpassword("a").len(), 24);
    }

    #[test]
    fn the_switch_is_at_the_end_of_the_line() {
        let window = Rect::new(100, 50, 700, 500);
        let line = Rect::new(300, 200, 120, 20);
        assert_eq!(switch_place(line, window), Some((751.0, 210.0)));
    }

    #[test]
    fn a_line_outside_its_window_has_no_switch() {
        let window = Rect::new(100, 50, 700, 500);
        assert_eq!(switch_place(Rect::new(0, 200, 120, 20), window), None);
        assert_eq!(switch_place(Rect::new(300, 540, 120, 20), window), None);
        assert_eq!(
            switch_place(Rect::new(300, 200, 120, 20), Rect::new(0, 0, 0, 0)),
            None
        );
        // A window too narrow to have its switch inside.
        assert_eq!(
            switch_place(Rect::new(10, 10, 20, 20), Rect::new(0, 0, 40, 40)),
            None
        );
    }
}
