//! The desktop of a Linux guest, through AT-SPI in the account's session.
//!
//! Python reads it: `python3-gi` and `gir1.2-atspi-2.0` are what a desktop setup script installs
//! for the purpose. The script runs as the account, in its session.

use std::io::Read;
use std::process::Stdio;
use std::time::{Duration, Instant};

use proto::agent::{Act, Do, Elements, Exec, Trust};
use proto::desktop::Tree;
use proto::{Error, ErrorCode};

/// What asks AT-SPI, and what it makes of the answers.
const SCRIPT: &str = include_str!("atspi.py");

/// What puts a command into the account's desktop session: its display, its message bus, and the
/// system's language.
const SESSION: &str = r#"set -a
for file in /etc/locale.conf /etc/default/locale; do
    [ ! -r "$file" ] || . "$file"
done
set +a
export LANG="${LANG:-C.UTF-8}"
uid=$(id -u)
export XDG_RUNTIME_DIR=/run/user/$uid DISPLAY=:0 XAUTHORITY=/run/user/$uid/Xauthority
[ ! -S "$XDG_RUNTIME_DIR/bus" ] || export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
[ -S /tmp/.X11-unix/X0 ] || { echo "nobody is logged in at the guest's screen, or it shows no desktop: a machine gets one from a desktop setup script, such as --script xfce." >&2; exit 3; }
exec python3 -c "$0"
"#;

/// How long asking the desktop may take.
const PATIENCE: Duration = Duration::from_secs(40);

fn ask(user: &str, request: &serde_json::Value) -> Result<Vec<u8>, Error> {
    let exec = Exec {
        arguments: vec!["sh".into(), "-c".into(), SESSION.into(), SCRIPT.into()],
        user: user.into(),
        directory: None,
        environment: Default::default(),
        timeout: None,
    };
    let mut command = crate::job::command(&exec)?;
    command
        // What is asked goes in on the standard input, where the text of a field isn't on any
        // list of the guest's programs and their arguments.
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        Error::new(
            ErrorCode::Io,
            format!("Couldn't start the program that reads the desktop: {error}."),
        )
    })?;
    let group = child.id() as i32;
    let mut input = child.stdin.take().expect("piped");
    let asked = request.to_string();
    std::thread::spawn(move || {
        use std::io::Write;
        _ = input.write_all(asked.as_bytes());
    });
    let mut output = child.stdout.take().expect("piped");
    let mut errors = child.stderr.take().expect("piped");
    let reading = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        _ = output.read_to_end(&mut bytes);
        bytes
    });
    let complaining = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        _ = errors.read_to_end(&mut bytes);
        bytes
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > PATIENCE => {
                // Safety: a signal to the process group that this function started.
                unsafe { libc::kill(-group, libc::SIGKILL) };
                _ = child.wait();
                return Err(Error::new(
                    ErrorCode::TimedOut,
                    "The guest's desktop didn't answer in time.",
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                return Err(Error::new(
                    ErrorCode::Io,
                    format!("Couldn't wait for the desktop: {error}."),
                ));
            }
        }
    };
    let output = reading.join().unwrap_or_default();
    let errors = complaining.join().unwrap_or_default();
    if status.success() {
        return Ok(output);
    }
    let said = String::from_utf8_lossy(&errors);
    let said = said.trim();
    Err(Error::new(
        // 4 is the reader's word for a part that doesn't take it this way.
        if status.code() == Some(4) {
            ErrorCode::Unsupported
        } else {
            ErrorCode::Guest
        },
        if said.is_empty() {
            "The guest's desktop couldn't be read, and said nothing about why.".to_string()
        } else {
            // A traceback ends in what went wrong.
            said.lines().last().unwrap_or(said).to_string()
        },
    ))
}

pub fn elements(request: &Elements) -> Result<Tree, Error> {
    let body = serde_json::json!({"do": "tree", "app": request.app, "front": request.front});
    let said = ask(&request.user, &body)?;
    serde_json::from_slice(&said).map_err(|error| {
        Error::new(
            ErrorCode::Protocol,
            format!("The desktop's answer couldn't be read: {error}."),
        )
    })
}

pub fn act(request: &Act) -> Result<(), Error> {
    let kind = match request.action {
        Do::Focus => "focus",
        Do::Set => "set",
        // A key that opens a menu is a key press everywhere but on a Mac.
        Do::ShowMenu => {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Only a Mac opens a menu for a Return.",
            ));
        }
    };
    let body = serde_json::json!({"do": kind, "key": request.key, "text": request.text});
    ask(&request.user, &body).map(drop)
}

pub fn trust(_request: &Trust) -> Result<Vec<u8>, Error> {
    Ok(serde_json::to_vec(&proto::desktop::Trusted {
        accessibility: true,
        session: true,
        ..Default::default()
    })
    .expect("plain data"))
}
