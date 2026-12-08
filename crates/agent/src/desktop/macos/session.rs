//! The half of the agent that runs in the session of whoever is logged in (`agent session`),
//! started by launchd for each login, where the screen can be read and worked.
//!
//! It connects to the half that runs as root, keeps the connection, and answers what that asks,
//! one request at a time. When the connection goes, because the other half was replaced, it
//! connects again. It is the program that macOS lists when the user is asked whether it may
//! read the screen.

use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::Duration;

use proto::{Error, ErrorCode};

use super::{Hello, Reply, Request, bridge};

pub fn run() -> ExitCode {
    let mut said = false;
    loop {
        match UnixStream::connect(bridge::socket()) {
            Ok(stream) => {
                said = false;
                serve(stream);
            }
            Err(error) => {
                if !said {
                    eprintln!("Waiting for the agent that runs as root: {error}");
                    said = true;
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Answers on one connection until it ends.
fn serve(stream: UnixStream) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    if super::send(
        &mut writer,
        &Hello {
            built: super::built(),
        },
    )
    .is_err()
    {
        return;
    }
    while let Ok(Some(request)) = super::receive::<Request>(&mut reader) {
        let reply = std::panic::catch_unwind(|| answer(&request)).unwrap_or_else(|_| {
            Reply::Failed(Error::new(
                ErrorCode::Guest,
                "The agent in the session of the account failed on that.",
            ))
        });
        if super::send(&mut writer, &reply).is_err() {
            return;
        }
    }
}

fn answer(request: &Request) -> Reply {
    renew_if_allowed();
    let failed = |result: Result<Reply, Error>| result.unwrap_or_else(Reply::Failed);
    match request {
        Request::Elements(request) => failed(super::tree::elements(request).map(Reply::Tree)),
        Request::Act(request) => failed(super::tree::act(request).map(|()| Reply::Done)),
        Request::Trust(request) => failed(super::trust::trust(request).map(Reply::Trusted)),
    }
}

/// What the system's answer to whether this process may read the screen is, is settled when
/// the process first asks, and a grant that is given after doesn't reach it. A process that
/// is started anew is told the truth, so when one that starts for the purpose says that it
/// may and this one thinks that it may not, this one is replaced by a new run of itself: the
/// connection ends, and is made again, and the host's request goes to the new one.
fn renew_if_allowed() {
    if super::ax::is_allowed() {
        return;
    }
    let Ok(program) = std::env::current_exe() else {
        return;
    };
    let allowed = std::process::Command::new(&program)
        .arg("session-probe")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if allowed {
        use std::os::unix::process::CommandExt;
        // Only returns if it couldn't: this goes on as it was.
        _ = std::process::Command::new(program).arg("session").exec();
    }
}
