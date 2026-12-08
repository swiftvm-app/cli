//! The line from the agent that runs as root to the one in the session of whoever is logged in.
//!
//! Only a program in that session can read the screen, and the system's answer to whether it
//! may is about that program. So the agent is started there too, by launchd for each login
//! (`agent session`), and this half hands it the desktop jobs.
//!
//! The root half listens on a socket that only root can have made, so the session half can't
//! be put in the place of another one by someone who owns a folder. The session half connects
//! and stays; whoever connects is told apart by their user ID, which the system vouches for.
//! This half puts the session half's launchd job in place itself, the first time it is needed
//! and whenever it isn't as it should be, so that the tools that are on a Mac already, and the
//! ones that replace them, need no setup of their own.

use std::collections::{HashMap, HashSet};
use std::io::BufReader;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use proto::{Error, ErrorCode};

use super::{Hello, Reply, Request};

/// How long a login's agent has to connect after it was started.
const ARRIVING: Duration = Duration::from_secs(12);
/// How long it has to answer.
const ANSWERING: Duration = Duration::from_secs(90);
/// How often one that isn't the build that this is gets started over.
const RESTARTING: Duration = Duration::from_secs(60);

pub fn socket() -> String {
    format!("/var/run/app.swiftvm.{}-session.sock", proto::NAME)
}

/// What launchd calls the session half.
pub fn label() -> String {
    format!("app.swiftvm.{}-session", proto::NAME)
}

fn plist_path() -> PathBuf {
    PathBuf::from(format!("/Library/LaunchAgents/{}.plist", label()))
}

/// The job that starts the session half: this program, in the session of every login that is
/// at the screen, and not in one that is only there for a shell.
pub fn plist() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{program}</string>
        <string>session</string>
    </array>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>2</integer>
</dict>
</plist>
"#,
        label = label(),
        program = super::program(),
    )
}

fn launchctl(arguments: &[&str]) -> bool {
    Command::new("/bin/launchctl")
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether the account has a session at the screen.
pub(super) fn logged_in(uid: u32) -> bool {
    launchctl(&["print", &format!("gui/{uid}")])
}

/// Puts the session half's job where launchd reads it, as it should be, and has the account's
/// session that is at the screen run it. Leaves what is right as it is.
pub fn install(uid: u32) -> Result<(), Error> {
    let io =
        |what: &str, error: std::io::Error| Error::new(ErrorCode::Io, format!("Couldn't {what}: {error}."));
    let path = plist_path();
    let wanted = plist();
    let changed = std::fs::read_to_string(&path).ok().as_deref() != Some(wanted.as_str());
    if changed {
        let new = path.with_extension("plist.new");
        std::fs::write(&new, &wanted).map_err(|error| io("write the session agent's job", error))?;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o644))
            .map_err(|error| io("write the session agent's job", error))?;
        std::fs::rename(&new, &path).map_err(|error| io("write the session agent's job", error))?;
    }
    let domain = format!("gui/{uid}");
    let service = format!("{domain}/{}", label());
    if changed {
        // What runs is from the job that was there before.
        launchctl(&["bootout", &service]);
    } else if launchctl(&["print", &service]) {
        return Ok(());
    }
    if !logged_in(uid) {
        // It starts at the next login, as every job in that folder does.
        return Ok(());
    }
    launchctl(&["enable", &service]);
    if launchctl(&["bootstrap", &domain, &path.to_string_lossy()]) || launchctl(&["print", &service]) {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::Guest,
        format!("launchd wouldn't start the agent in the session of the user with ID {uid}."),
    ))
}

struct Bridge {
    /// The connection of each login's agent, which a job has to itself while it is on it.
    sessions: Mutex<HashMap<u32, Arc<Mutex<UnixStream>>>>,
    arrived: Condvar,
    installed: Mutex<HashSet<u32>>,
    restarted: Mutex<HashMap<u32, Instant>>,
}

static BRIDGE: Mutex<Option<Arc<Bridge>>> = Mutex::new(None);

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The line, listening from the first time that it is wanted.
fn bridge() -> Result<Arc<Bridge>, Error> {
    let mut bridge = locked(&BRIDGE);
    if let Some(bridge) = bridge.as_ref() {
        return Ok(bridge.clone());
    }
    let path = socket();
    _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)
        .map_err(|error| Error::new(ErrorCode::Io, format!("Couldn't listen on {path}: {error}.")))?;
    // Anyone may connect: who they are is asked of the system.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).map_err(|error| {
        Error::new(
            ErrorCode::Io,
            format!("Couldn't open {path} to the sessions: {error}."),
        )
    })?;
    let made = Arc::new(Bridge {
        sessions: Mutex::default(),
        arrived: Condvar::new(),
        installed: Mutex::default(),
        restarted: Mutex::default(),
    });
    let accepting = made.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let accepting = accepting.clone();
            std::thread::spawn(move || accepting.welcome(stream));
        }
    });
    *bridge = Some(made.clone());
    Ok(made)
}

fn peer(stream: &UnixStream) -> Option<u32> {
    let (mut uid, mut gid) = (0, 0);
    // Safety: the descriptor is a socket that is open, and the IDs have room.
    (unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0).then_some(uid)
}

impl Bridge {
    /// A session's agent has connected: it says which build it is, and stays if it is this one.
    fn welcome(&self, stream: UnixStream) {
        let Some(uid) = peer(&stream) else { return };
        _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let Ok(copy) = stream.try_clone() else { return };
        let Ok(Some(hello)) = super::receive::<Hello>(&mut BufReader::new(copy)) else {
            return;
        };
        _ = stream.set_read_timeout(None);
        if hello.built != super::built() {
            // The program was replaced after it started: the one that is there now is the one
            // to run. Not too often, for one that is somewhere else than where launchd looks.
            let mut restarted = locked(&self.restarted);
            if restarted.get(&uid).is_none_or(|at| at.elapsed() > RESTARTING) {
                restarted.insert(uid, Instant::now());
                launchctl(&["kickstart", "-k", &format!("gui/{uid}/{}", label())]);
            }
            return;
        }
        locked(&self.sessions).insert(uid, Arc::new(Mutex::new(stream)));
        self.arrived.notify_all();
    }

    /// The connection of the account's agent, once it has one, within `patience`.
    fn wait(&self, uid: u32, patience: Duration) -> Option<Arc<Mutex<UnixStream>>> {
        let deadline = Instant::now() + patience;
        let mut sessions = locked(&self.sessions);
        loop {
            if let Some(session) = sessions.get(&uid) {
                return Some(session.clone());
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            sessions = self
                .arrived
                .wait_timeout(sessions, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    fn forget(&self, uid: u32, session: &Arc<Mutex<UnixStream>>) {
        let mut sessions = locked(&self.sessions);
        if sessions.get(&uid).is_some_and(|now| Arc::ptr_eq(now, session)) {
            sessions.remove(&uid);
        }
    }

    fn ensure_installed(&self, uid: u32, again: bool) -> Result<(), Error> {
        let mut installed = locked(&self.installed);
        if !again && installed.contains(&uid) {
            return Ok(());
        }
        install(uid)?;
        installed.insert(uid);
        Ok(())
    }
}

/// How a request on a connection ended, when it didn't get its answer.
enum Lost {
    /// The other end was gone already: another connection may be there.
    Gone,
    Failed(Error),
}

fn exchange(session: &Mutex<UnixStream>, request: &Request) -> Result<Reply, Lost> {
    let stream = locked(session);
    let slow = |what: &str, error: std::io::Error| {
        Lost::Failed(Error::new(
            ErrorCode::TimedOut,
            format!("The agent in the session of the account {what}: {error}."),
        ))
    };
    _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    _ = stream.set_read_timeout(Some(ANSWERING));
    let mut writer = stream.try_clone().map_err(|_| Lost::Gone)?;
    super::send(&mut writer, request).map_err(|_| Lost::Gone)?;
    match super::receive::<Reply>(&mut BufReader::new(&*stream)) {
        Ok(Some(reply)) => Ok(reply),
        Ok(None) => Err(Lost::Gone),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Err(slow("didn't answer in time", error))
        }
        Err(error) => Err(slow("said something that wasn't understood", error)),
    }
}

fn nobody(user: &str) -> Error {
    Error::new(
        ErrorCode::Guest,
        format!(
            "Nobody is logged in as “{user}” at the guest's screen, so there is no desktop to read there. Log in at the guest's screen first."
        ),
    )
}

/// Has the account's agent in the session that is at the screen do `request`.
pub fn ask(user: &str, request: &Request) -> Result<Reply, Error> {
    let account = crate::account::find(user).ok_or_else(|| {
        Error::new(
            ErrorCode::NotFound,
            format!("The guest has no account called “{user}”."),
        )
    })?;
    let uid = account.uid;
    let bridge = bridge()?;
    if !logged_in(uid) {
        return Err(nobody(user));
    }
    bridge.ensure_installed(uid, false)?;
    let mut patience = ARRIVING;
    for attempt in 0..3 {
        let Some(session) = bridge.wait(uid, patience) else {
            // The job may have been unloaded since: put it back, once.
            if attempt == 0 {
                bridge.ensure_installed(uid, true)?;
                continue;
            }
            return Err(Error::new(
                ErrorCode::Guest,
                format!(
                    "The agent in the session of “{user}” isn't there. It is started with the login: log out of the guest's screen and in again."
                ),
            ));
        };
        match exchange(&session, request) {
            Ok(reply) => return Ok(reply),
            Err(Lost::Gone) => {
                bridge.forget(uid, &session);
                // One that was replaced is back in a moment.
                patience = Duration::from_secs(6);
            }
            Err(Lost::Failed(error)) => {
                bridge.forget(uid, &session);
                return Err(error);
            }
        }
    }
    Err(Error::new(
        ErrorCode::Guest,
        format!("The agent in the session of “{user}” keeps going away."),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_starts_the_session_half_in_the_login_that_is_at_the_screen() {
        let text = plist();
        assert!(text.contains(&format!("<string>{}</string>", label())));
        assert!(text.contains("<key>LimitLoadToSessionType</key>\n    <string>Aqua</string>"));
        assert!(text.contains(&format!(
            "<string>{}</string>\n        <string>session</string>",
            super::super::program()
        )));
        assert!(label().starts_with("app.swiftvm.") && label().ends_with("-session"));
    }

    #[test]
    fn the_socket_is_where_only_root_can_make_one() {
        assert!(socket().starts_with("/var/run/"));
        // A path to a socket is short on this system.
        assert!(socket().len() < 104);
    }
}
