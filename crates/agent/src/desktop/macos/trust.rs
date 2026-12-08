//! Whether macOS lets the agent read the desktop and act on it, and what the host needs to
//! know to say yes for the user, as it can't be said by a program: where the window of System
//! Settings is, and whether a question that wants the password is on top of it.
//!
//! Nothing in this system lets a program allow itself. The host has the machine's own mouse
//! and keyboard, and gives the answer in System Settings as a person would, while this tells
//! it where on the screen that is.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use proto::agent::Trust;
use proto::desktop::Trusted;
use proto::{Error, ErrorCode};

use super::ax::{self, Window};

/// The pages of System Settings that list who may read the screen and work it, and who may
/// record it.
const ACCESSIBILITY: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
const SCREEN: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
/// The program that asks the question that the system puts on the screen by itself.
const QUESTION: &str = "universalAccessAuthWarn";
/// What the app is called in the list of windows.
const SETTINGS: [&str; 2] = ["System Settings", "System Preferences"];
/// What asks for a password, where it isn't a part of the settings' window.
const PASSWORD: [&str; 3] = ["SecurityAgent", "authorizationhost", "coreautha"];

/// The settings were opened here, and are this's to close again.
static OPENED: AtomicBool = AtomicBool::new(false);

/// What the host needs: whether this may, and, with `prompt`, the system asked to list this
/// program for the first permission that is missing and its page of the settings opened, so
/// that asking again until both are given gets through them one after the other.
pub fn trust(request: &Trust) -> Result<Trusted, Error> {
    // The system's question leads to the settings and nowhere else, and lies over them.
    dismiss_question(Duration::ZERO);
    if request.prompt {
        ask()?;
    } else if ax::is_trusted(false) && ax::can_capture(false) {
        put_away();
    }
    Ok(state())
}

/// Where things are as the system says without being asked.
pub fn state() -> Trusted {
    let (settings, sheet) = frames(&ax::windows());
    Trusted {
        accessibility: ax::is_trusted(false),
        screen: ax::can_capture(false),
        settings,
        sheet,
        display: Some(ax::display()),
        session: true,
    }
}

fn ask() -> Result<(), Error> {
    let page = if !ax::is_trusted(false) {
        // Asking is what puts this program on the settings' list.
        ax::is_trusted(true);
        ACCESSIBILITY
    } else if !ax::can_capture(false) {
        ax::can_capture(true);
        SCREEN
    } else {
        return Ok(());
    };
    dismiss_question(Duration::from_secs(3));
    let (settings, sheet) = frames(&ax::windows());
    if sheet {
        // A password is being asked for: the page is where the question is about.
        return Ok(());
    }
    let opened = Command::new("/usr/bin/open")
        .arg(page)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !opened {
        return Err(Error::new(
            ErrorCode::Guest,
            "System Settings couldn't be opened in the guest.",
        ));
    }
    if settings.is_none() {
        OPENED.store(true, Ordering::SeqCst);
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while frames(&ax::windows()).0.is_none() {
        if Instant::now() > deadline {
            return Err(Error::new(
                ErrorCode::TimedOut,
                "System Settings didn't open in the guest.",
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // A window is there before what is in it.
    std::thread::sleep(Duration::from_millis(1500));
    Ok(())
}

/// Closes the settings, if they were opened here and aren't needed any more.
fn put_away() {
    if !OPENED.swap(false, Ordering::SeqCst) {
        return;
    }
    for name in SETTINGS {
        _ = Command::new("/usr/bin/pkill")
            .args(["-x", name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Takes the system's own question off the screen, waiting for it to come up for as long as
/// `patience`.
fn dismiss_question(patience: Duration) {
    let deadline = Instant::now() + patience;
    loop {
        let ended = Command::new("/usr/bin/pkill")
            .args(["-9", "-x", QUESTION])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if ended || Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn points(window: &Window) -> [i64; 4] {
    let bounds = window.bounds;
    [
        bounds.origin.x,
        bounds.origin.y,
        bounds.size.width,
        bounds.size.height,
    ]
    .map(|number| number.round() as i64)
}

/// The settings' window, and whether something asks for a password in front of it: of the
/// windows on the screen from the front to the back. What the settings put in front of their
/// window, when they ask, is smaller than it and comes before it.
fn frames(windows: &[Window]) -> (Option<[i64; 4]>, bool) {
    let own: Vec<&Window> = windows
        .iter()
        .filter(|window| window.layer == 0 && SETTINGS.contains(&window.owner.as_str()))
        .collect();
    let area = |window: &Window| window.bounds.size.width * window.bounds.size.height;
    let main = own.iter().copied().max_by(|a, b| area(a).total_cmp(&area(b)));
    let sheet = main.is_some_and(|main| own.first().is_some_and(|front| front.bounds != main.bounds))
        || windows
            .iter()
            .any(|window| PASSWORD.contains(&window.owner.as_str()));
    (main.map(points), sheet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ax::{Point, Rect, Size};

    fn window(owner: &str, layer: i64, [x, y, width, height]: [f64; 4]) -> Window {
        Window {
            process: 1,
            owner: owner.into(),
            layer,
            bounds: Rect {
                origin: Point { x, y },
                size: Size { width, height },
            },
        }
    }

    #[test]
    fn the_settings_are_the_biggest_of_their_windows() {
        let (settings, sheet) = frames(&[
            window("Dock", 20, [0.0, 700.0, 1024.0, 60.0]),
            window("System Settings", 0, [200.4, 100.0, 700.0, 500.6]),
            window("Safari", 0, [0.0, 0.0, 1024.0, 768.0]),
        ]);
        assert_eq!(settings, Some([200, 100, 700, 501]));
        assert!(!sheet);
    }

    #[test]
    fn a_smaller_window_in_front_of_the_settings_is_a_question() {
        let (settings, sheet) = frames(&[
            window("System Settings", 0, [300.0, 200.0, 260.0, 220.0]),
            window("System Settings", 0, [200.0, 100.0, 700.0, 500.0]),
        ]);
        assert_eq!(settings, Some([200, 100, 700, 500]));
        assert!(sheet);
    }

    #[test]
    fn a_password_question_of_the_system_is_one_too() {
        let (_, sheet) = frames(&[
            window("SecurityAgent", 0, [300.0, 200.0, 260.0, 220.0]),
            window("System Settings", 0, [200.0, 100.0, 700.0, 500.0]),
        ]);
        assert!(sheet);
    }

    #[test]
    fn no_settings_open_is_no_frame() {
        assert_eq!(
            frames(&[window("Safari", 0, [0.0, 0.0, 10.0, 10.0])]),
            (None, false)
        );
        assert_eq!(frames(&[]), (None, false));
    }
}
