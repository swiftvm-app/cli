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

/// The page of System Settings that lists who may read the screen and work it.
const PAGE: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
/// The program that asks the question that the system puts on the screen by itself.
const QUESTION: &str = "universalAccessAuthWarn";
/// What the app is called in the list of windows.
const SETTINGS: [&str; 2] = ["System Settings", "System Preferences"];
/// What asks for a password, where it isn't a part of the settings' window.
const PASSWORD: [&str; 3] = ["SecurityAgent", "authorizationhost", "coreautha"];

/// The program of the login window.
const LOGIN: &str = "loginwindow";

/// The settings were opened here, and are this's to close again.
static OPENED: AtomicBool = AtomicBool::new(false);

/// What the host needs: whether this may, and, with `prompt`, the system asked to list this
/// program, and its page of the settings opened. Only accessibility is asked for: a program
/// without a window of its own can't be listed for recording the screen, which macOS answers
/// with a denial that says that it doesn't prompt, and the desktop jobs don't need it.
pub fn trust(request: &Trust) -> Result<Trusted, Error> {
    // The system's question leads to the settings and nowhere else, and lies over them.
    dismiss_question(Duration::ZERO);
    if request.prompt {
        ask()?;
    } else if ax::is_trusted(false) {
        put_away();
    }
    Ok(state())
}

/// Where things are as the system says without being asked.
pub fn state() -> Trusted {
    let windows = ax::windows();
    let display = ax::display();
    let (settings, sheet, question) = frames(&windows);
    Trusted {
        accessibility: ax::is_trusted(false),
        settings,
        sheet,
        question,
        login_window: Some(login_in_front(&windows, display)),
        display: Some(display),
        session: true,
        logged_in: true,
    }
}

fn ask() -> Result<(), Error> {
    if ax::is_trusted(false) {
        return Ok(());
    }
    // Asking is what puts this program on the settings' list.
    ax::is_trusted(true);
    dismiss_question(Duration::from_secs(3));
    let (settings, sheet, question) = frames(&ax::windows());
    if sheet || question.is_some() {
        // A password is being asked for: the page is where the question is about.
        return Ok(());
    }
    let opened = Command::new("/usr/bin/open")
        .arg(PAGE)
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
    // The system's question may come up late, over the window, in the way of the switch.
    dismiss_question(Duration::from_secs(2));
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

/// The settings' window, whether what is in front of everything on the screen is a question
/// that wants a password, and where a window of the settings that may be one is: of the windows
/// from the front to the back. The question is a window of the system's own program for it, which
/// has a layer of its own; a smaller window of the settings in front of theirs is no more than a
/// candidate, as a window says nothing of what it asks. A question that something else is in
/// front of isn't the one to type a password to.
fn frames(windows: &[Window]) -> (Option<[i64; 4]>, bool, Option<[i64; 4]>) {
    let own: Vec<&Window> = windows
        .iter()
        .filter(|window| window.layer == 0 && SETTINGS.contains(&window.owner.as_str()))
        .collect();
    let area = |window: &Window| window.bounds.size.width * window.bounds.size.height;
    let main = own.iter().copied().max_by(|a, b| area(a).total_cmp(&area(b)));
    // What is in front: an ordinary window, or what asks for a password, which has a layer of
    // its own. The menu bar, the Dock and the like are neither.
    let front = windows
        .iter()
        .find(|window| window.layer == 0 || PASSWORD.contains(&window.owner.as_str()));
    let sheet = front.is_some_and(|front| PASSWORD.contains(&front.owner.as_str()));
    let question = front
        .filter(|front| {
            SETTINGS.contains(&front.owner.as_str()) && main.is_some_and(|main| front.bounds != main.bounds)
        })
        .map(points);
    (main.map(points), sheet, question)
}

/// Whether the login window is what is in front: it is on the screen, and no window of anything
/// else is in front of it. macOS puts it up as the loginwindow program, or, as it does now, as
/// a window of SecurityAgent that covers the whole display, where a question for a password of
/// the settings is a small one.
fn login_in_front(windows: &[Window], [width, height]: [i64; 2]) -> bool {
    let covers = |window: &Window| {
        window.bounds.size.width >= width as f64 * 0.9 && window.bounds.size.height >= height as f64 * 0.9
    };
    windows
        .iter()
        .find(|window| {
            window.layer == 0 || window.owner == LOGIN || PASSWORD.contains(&window.owner.as_str())
        })
        .is_some_and(|front| {
            front.owner == LOGIN || (PASSWORD.contains(&front.owner.as_str()) && covers(front))
        })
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
        let (settings, sheet, _) = frames(&[
            window("Dock", 20, [0.0, 700.0, 1024.0, 60.0]),
            window("System Settings", 0, [200.4, 100.0, 700.0, 500.6]),
            window("Safari", 0, [0.0, 0.0, 1024.0, 768.0]),
        ]);
        assert_eq!(settings, Some([200, 100, 700, 501]));
        assert!(!sheet);
    }

    #[test]
    fn a_smaller_window_of_the_settings_in_front_of_theirs_is_only_a_candidate() {
        let (settings, sheet, question) = frames(&[
            window("System Settings", 0, [300.0, 200.0, 260.0, 220.0]),
            window("System Settings", 0, [200.0, 100.0, 700.0, 500.0]),
        ]);
        assert_eq!(settings, Some([200, 100, 700, 500]));
        assert!(!sheet);
        assert_eq!(question, Some([300, 200, 260, 220]));
    }

    #[test]
    fn the_login_window_is_in_front_when_nothing_else_is() {
        let display = [1024, 768];
        assert!(login_in_front(
            &[
                window("Window Server", 25, [0.0, 0.0, 1024.0, 30.0]),
                window("loginwindow", 0, [0.0, 0.0, 1024.0, 768.0]),
            ],
            display
        ));
        // It is a window of SecurityAgent that covers the display, where nothing is logged in.
        assert!(login_in_front(
            &[window("SecurityAgent", -1, [0.0, 0.0, 1024.0, 768.0])],
            display
        ));
        // A small question for a password isn't the login window.
        assert!(!login_in_front(
            &[
                window("SecurityAgent", 0, [300.0, 200.0, 260.0, 220.0]),
                window("loginwindow", 0, [0.0, 0.0, 1024.0, 768.0]),
            ],
            display
        ));
        assert!(!login_in_front(
            &[
                window("TextEdit", 0, [0.0, 0.0, 600.0, 400.0]),
                window("loginwindow", 0, [0.0, 0.0, 1024.0, 768.0]),
            ],
            display
        ));
        assert!(!login_in_front(
            &[window("Safari", 0, [0.0, 0.0, 10.0, 10.0])],
            display
        ));
        assert!(!login_in_front(&[], display));
    }

    #[test]
    fn a_password_question_of_the_system_is_one_too() {
        let (_, sheet, _) = frames(&[
            window("SecurityAgent", 0, [300.0, 200.0, 260.0, 220.0]),
            window("System Settings", 0, [200.0, 100.0, 700.0, 500.0]),
        ]);
        assert!(sheet);
    }

    #[test]
    fn a_question_with_another_window_in_front_is_not_one_to_answer() {
        let (_, sheet, _) = frames(&[
            window("TextEdit", 0, [0.0, 0.0, 600.0, 400.0]),
            window("SecurityAgent", 0, [300.0, 200.0, 260.0, 220.0]),
        ]);
        assert!(!sheet);
        // The menu bar and the Dock are in front of everything and are no window to type to.
        let (_, sheet, _) = frames(&[
            window("Window Server", 25, [0.0, 0.0, 1024.0, 30.0]),
            window("SecurityAgent", 0, [300.0, 200.0, 260.0, 220.0]),
        ]);
        assert!(sheet);
    }

    #[test]
    fn no_settings_open_is_no_frame() {
        assert_eq!(
            frames(&[window("Safari", 0, [0.0, 0.0, 10.0, 10.0])]),
            (None, false, None)
        );
        assert_eq!(frames(&[]), (None, false, None));
    }
}
