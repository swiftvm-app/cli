//! The guest's agent. It runs in the guest as root, started by systemd or launchd, or as SYSTEM,
//! started by Windows' task scheduler, and does there what the host asks for over the machine's
//! socket device, or a Windows guest's serial port: runs commands, copies files, connects to
//! ports, and says how the guest is doing.
//!
//! ```text
//! agent                 listen on the socket device, or the serial port, as the guest's service does
//! agent listen <path>   listen on a Unix socket instead, to try the agent outside a guest (Unix)
//! agent pack <path>     write what is at <path> to the standard output, for `cp`
//! agent unpack <path>   put what the standard input holds at <path>, for `cp`
//! agent identity        renew the machine ID of a machine made from an image, early in its start
//! agent session         macOS: do the desktop's jobs, in the session of whoever is logged in
//! agent session-install <user>   macOS: have launchd start that for the user's logins
//! ```

#[cfg(unix)]
mod account;
// Built for its tests elsewhere too: what it writes is plain text.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[path = "windows/arguments.rs"]
mod arguments;
mod desktop;
mod frames;
#[cfg(unix)]
mod freeze;
#[cfg(unix)]
mod identity;
#[cfg_attr(windows, path = "windows/job.rs")]
mod job;
#[cfg(unix)]
mod mount;
mod serve;
#[cfg_attr(windows, path = "windows/system.rs")]
mod system;
#[cfg(unix)]
mod vsock;
#[cfg(windows)]
mod windows;
// Built for its tests elsewhere too: what it maps is plain text.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[path = "windows/shares.rs"]
mod shares;
// Built for its tests elsewhere too: what it decides is plain data.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[path = "windows/identity.rs"]
mod instance;

use std::io::{BufWriter, Write};
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use serve::Agent;

/// A connection from the host. A Windows guest's agent gets each over loopback TCP, from the
/// serial port's channels ([`windows`]).
#[cfg(unix)]
pub type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
pub type Stream = std::net::TcpStream;

fn main() -> ExitCode {
    let arguments: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mode = arguments.first().and_then(|mode| mode.to_str());
    match (mode, arguments.get(1).map(Path::new)) {
        #[cfg(unix)]
        (None, _) => serve_socket_device(),
        #[cfg(windows)]
        (None, _) => windows::serve(Arc::new(Agent::new())),
        #[cfg(unix)]
        (Some("listen"), Some(path)) if arguments.len() == 2 => listen(path),
        #[cfg(target_os = "macos")]
        (Some("session"), None) => desktop::session(),
        #[cfg(target_os = "macos")]
        (Some("session-probe"), None) => desktop::probe_session(),
        #[cfg(target_os = "macos")]
        (Some("session-install"), Some(user)) if arguments.len() == 2 => {
            desktop::install_session(&user.to_string_lossy())
        }
        (Some("pack"), Some(path)) if arguments.len() == 2 => {
            let mut output = BufWriter::with_capacity(64 * 1024, std::io::stdout().lock());
            finish(
                proto::copy::pack(path, &mut output).and_then(|()| output.flush()),
                path,
            )
        }
        #[cfg(unix)]
        (Some("identity"), None) => match identity::renew(Path::new("/")) {
            Ok(outcome) => {
                eprintln!("{outcome:?}");
                if outcome == identity::Outcome::Renewed {
                    // The journal had started with the machine ID that was there before, and
                    // would go on writing under it. Queued, as this runs before most of the start.
                    _ = std::process::Command::new("systemctl")
                        .args(["restart", "--no-block", "systemd-journald.service"])
                        .status();
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Couldn't renew the machine ID: {error}");
                ExitCode::FAILURE
            }
        },
        (Some("unpack"), Some(path)) if arguments.len() == 2 => {
            // The host is trusted to name what it sends.
            finish(proto::copy::unpack(std::io::stdin().lock(), path, None), path)
        }
        _ => {
            eprintln!(
                "usage: agent [listen <socket> | pack <path> | unpack <path> | identity | session | session-install <user>]"
            );
            ExitCode::from(2)
        }
    }
}

fn finish(result: std::io::Result<()>, path: &Path) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            ExitCode::FAILURE
        }
    }
}

/// Serves connections on a Unix socket at `path`, from whoever can open it.
#[cfg(unix)]
fn listen(path: &Path) -> ExitCode {
    _ = std::fs::remove_file(path);
    let listener = match UnixListener::bind(path) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Couldn't listen on {}: {error}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let agent = Arc::new(Agent::new());
    for stream in listener.incoming().flatten() {
        let agent = agent.clone();
        std::thread::spawn(move || agent.handle(stream));
    }
    ExitCode::SUCCESS
}

#[cfg(unix)]
fn serve_socket_device() -> ExitCode {
    use std::time::Duration;

    // An agent that ended while the file system was frozen left it so.
    #[cfg(target_os = "linux")]
    freeze::thaw();
    // Off the way of the host's first connections, which may be what mounts them anyway.
    #[cfg(target_os = "linux")]
    std::thread::spawn(mount::restore);
    let agent = Arc::new(Agent::new());
    // The socket device's driver may not be there yet this early in the system's start.
    let mut said = false;
    let listener = loop {
        match vsock::Listener::bind(proto::agent::AGENT_PORT) {
            Ok(listener) => break listener,
            Err(error) => {
                if !said {
                    eprintln!("Waiting for the socket device: {error}");
                    said = true;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    };
    eprintln!(
        "Listening on port {} of the socket device.",
        proto::agent::AGENT_PORT
    );
    loop {
        match listener.accept() {
            Ok((stream, cid)) if cid == libc::VMADDR_CID_HOST => {
                let agent = agent.clone();
                std::thread::spawn(move || agent.handle(stream));
            }
            // A program in the guest, through the socket device's loopback: it would have the
            // agent run what it likes as root.
            Ok((_, cid)) => eprintln!("Refused a connection from {cid}, which isn't the host."),
            // Out of descriptors, for one: that passes.
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}
