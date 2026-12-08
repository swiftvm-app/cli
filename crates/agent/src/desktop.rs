//! The desktop jobs: what the parts of the screen are ([`Job::Elements`]), doing something to
//! one ([`Job::Act`]), and whether this agent may ([`Job::Trust`]).
//!
//! Each system reads its desktop through its own accessibility, in the session of the account
//! that is logged in, which this agent isn't in: macOS asks a helper that runs in the login
//! session, Windows and Linux run a script there. What they answer is the same
//! ([`proto::desktop`]).

use proto::agent::{Answer, Elements, Ended, Job, Kind, write_frame};
use proto::{Error, ErrorCode};

use crate::Stream;

#[cfg(target_os = "linux")]
#[path = "desktop/linux.rs"]
mod system;
#[cfg(target_os = "macos")]
#[path = "desktop/macos.rs"]
mod system;
#[cfg(windows)]
#[path = "windows/desktop.rs"]
mod system;

/// Does a desktop job on `stream`, which the agent has read `job` from.
pub fn run(mut stream: Stream, job: Job) {
    let result = match job {
        Job::Elements(request) => elements(&request),
        Job::Act(request) => system::act(&request).map(|()| Vec::new()),
        Job::Trust(request) => system::trust(&request),
        _ => unreachable!("only the desktop's jobs are passed here"),
    };
    match result {
        Err(error) => _ = proto::send(&mut stream, &Answer::no(error)),
        Ok(output) => {
            if proto::send(&mut stream, &Answer::yes()).is_err() {
                return;
            }
            for chunk in output.chunks(proto::agent::LONGEST_FRAME) {
                if write_frame(&mut stream, Kind::Output, chunk).is_err() {
                    return;
                }
            }
            let ended = Ended {
                status: Some(0),
                ..Ended::default()
            };
            let end = serde_json::to_vec(&ended).expect("plain data");
            if write_frame(&mut stream, Kind::End, &end).is_ok() {
                // The host hangs up once it has read the end.
                _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                _ = proto::agent::read_frame(&mut stream);
            }
        }
    }
}

fn elements(request: &Elements) -> Result<Vec<u8>, Error> {
    let tree = system::elements(request)?;
    serde_json::to_vec(&tree).map_err(|error| {
        Error::new(
            ErrorCode::Io,
            format!("Couldn't write down what the desktop shows: {error}."),
        )
    })
}

/// `agent session`, which runs in the session of whoever is logged in on a Mac.
#[cfg(target_os = "macos")]
pub fn session() -> std::process::ExitCode {
    system::run_session()
}

/// `agent session-probe`, which says whether macOS lets a new process read the screen.
#[cfg(target_os = "macos")]
pub fn probe_session() -> std::process::ExitCode {
    system::probe_session()
}

/// `agent session-install <user>`, which sets that up.
#[cfg(target_os = "macos")]
pub fn install_session(user: &str) -> std::process::ExitCode {
    system::install_session(user)
}

/// Said by a system that has no way to read its desktop.
#[allow(dead_code)]
pub(crate) fn unsupported(what: &str) -> Error {
    Error::new(
        ErrorCode::Unsupported,
        format!("{what} isn't there yet in this guest's agent."),
    )
}
