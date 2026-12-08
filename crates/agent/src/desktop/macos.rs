//! The desktop of a Mac guest, through the system's accessibility (AX).
//!
//! The agent that the host talks to runs as root, outside the login's session, where there is
//! no desktop to read, and where macOS's answer to whether this program may read one is no.
//! So the same program also runs as `agent session` in the session of whoever is logged in,
//! and the jobs are done there ([`session`]), through [`bridge`]. What the system asks of the
//! user, it asks of that one.

#[path = "macos/ax.rs"]
mod ax;
#[path = "macos/bridge.rs"]
mod bridge;
#[path = "macos/session.rs"]
mod session;
#[path = "macos/tree.rs"]
mod tree;
#[path = "macos/trust.rs"]
mod trust;

use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;

use proto::agent::{Act, Elements, Trust};
use proto::desktop::{Tree, Trusted};
use proto::{Error, ErrorCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// What the root half asks of the session half, a line of JSON each.
#[derive(Debug, Serialize, Deserialize)]
enum Request {
    Elements(Elements),
    Act(Act),
    Trust(Trust),
}

/// What the session half answers.
#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    Tree(Tree),
    Done,
    Trusted(Trusted),
    Failed(Error),
}

/// What the session half says when it has connected.
#[derive(Debug, Serialize, Deserialize)]
struct Hello {
    /// The build that it is, which the host's build says: the root half wants the same.
    built: u64,
}

/// The longest line that is read. A tree of everything is a few megabytes.
const LINE: u64 = 64 * 1024 * 1024;

fn send<T: Serialize>(stream: &mut impl Write, value: &T) -> io::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    stream.flush()
}

/// The next line, or `None` where the other end has hung up.
fn receive<T: DeserializeOwned>(reader: &mut impl BufRead) -> io::Result<Option<T>> {
    let mut line = String::new();
    if reader.by_ref().take(LINE).read_line(&mut line)? == 0 {
        return Ok(None);
    }
    serde_json::from_str(&line).map(Some).map_err(io::Error::from)
}

/// When this program was built, which the host's build says when it builds it.
fn built() -> u64 {
    option_env!("AGENT_BUILT")
        .and_then(|built| built.parse().ok())
        .unwrap_or(0)
}

/// Where the program is that launchd runs: the name that macOS lists, where it asks.
fn program() -> String {
    format!("/Library/PrivilegedHelperTools/{}", program_name())
}

pub fn program_name() -> String {
    format!("app.swiftvm.{}-agent", proto::NAME)
}

fn odd() -> Error {
    Error::new(
        ErrorCode::Protocol,
        "The agent in the session of the account answered something else.",
    )
}

// MARK: The jobs, as the agent that runs as root has them

pub fn elements(request: &Elements) -> Result<Tree, Error> {
    match bridge::ask(&request.user, &Request::Elements(request.clone()))? {
        Reply::Tree(tree) => Ok(tree),
        Reply::Failed(error) => Err(error),
        _ => Err(odd()),
    }
}

pub fn act(request: &Act) -> Result<(), Error> {
    match bridge::ask(&request.user, &Request::Act(request.clone()))? {
        Reply::Done => Ok(()),
        Reply::Failed(error) => Err(error),
        _ => Err(odd()),
    }
}

pub fn trust(request: &Trust) -> Result<Vec<u8>, Error> {
    let trusted = match bridge::ask(&request.user, &Request::Trust(request.clone())) {
        Ok(Reply::Trusted(trusted)) => trusted,
        Ok(Reply::Failed(error)) => return Err(error),
        Ok(_) => return Err(odd()),
        // The helper isn't there to ask: because nobody is logged in, which is the login window
        // on the screen, or because it hasn't answered yet. What the system says of its windows
        // without being asked is still so, and the grant itself is not given.
        Err(_) => Trusted {
            accessibility: false,
            screen: false,
            session: false,
            logged_in: crate::account::find(&request.user)
                .is_some_and(|account| bridge::logged_in(account.uid)),
            ..trust::state()
        },
    };
    Ok(serde_json::to_vec(&trusted).expect("plain data"))
}

// MARK: The program's own modes

/// `agent session`: what runs in the session of whoever is logged in.
pub fn run_session() -> ExitCode {
    session::run()
}

/// `agent session-probe`: succeeds if this process is allowed to read the screen, which is
/// asked of a process that has only just started.
pub fn probe_session() -> ExitCode {
    if ax::is_allowed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `agent session-install <user>`: puts the session half's job in place for the account.
pub fn install_session(user: &str) -> ExitCode {
    let Some(account) = crate::account::find(user) else {
        eprintln!("There is no account called {user}.");
        return ExitCode::FAILURE;
    };
    match bridge::install(account.uid) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
