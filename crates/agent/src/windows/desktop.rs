//! The desktop of a Windows guest, through UI Automation in the console session.
//!
//! A small program does the reading and the acting, as the account that is logged in at the
//! guest's screen: [`console`] starts it in that session, as the agent, which has no desktop of
//! its own, can't. The program is made once from the C# in a PowerShell script
//! ([`uia.ps1`](uia.ps1)), by the agent, which may write where the account may only read, and is
//! kept next to the script. It is a program of its own rather than a script that runs for each
//! look, as starting PowerShell takes more than a second.

mod console;

use std::collections::BTreeMap;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use proto::agent::{Act, Do, Elements, Trust};
use proto::desktop::Tree;
use proto::{Error, ErrorCode, NAME};

/// The script that makes the program. A newer script has a program of its own, named by a hash of
/// what the script holds, and the older ones are cleared away.
const SCRIPT: &str = include_str!("uia.ps1");
/// How long a look at the desktop gets, and acting on it.
const LOOK: Duration = Duration::from_secs(30);
const ACT: Duration = Duration::from_secs(30);
/// How long the helper gets to be made, the first time.
const COMPILE: Duration = Duration::from_secs(240);
/// Keeps PowerShell from showing a window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The longest that an error from the script is told in.
const MOST_SAID: usize = 600;

fn failed(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::Guest, message)
}

/// Where Windows PowerShell 5.1 is, which every Windows has.
fn powershell() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

fn hash(text: &str) -> String {
    // FNV-1a: only to tell scripts apart.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in text.bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// What PowerShell is told to make the program with.
fn compile_arguments(script: &std::path::Path, program: &std::path::Path) -> Vec<String> {
    [
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ]
    .iter()
    .map(|argument| argument.to_string())
    .chain([
        script.to_string_lossy().into_owned(),
        "-Output".to_string(),
        program.to_string_lossy().into_owned(),
    ])
    .collect()
}

/// The program that reads and works the desktop, made if it isn't there, where the account can
/// run it. Its path.
fn prepared() -> Result<PathBuf, Error> {
    static GATE: Mutex<()> = Mutex::new(());
    let _only_one = GATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // In the agent's own folder, where only administrators and SYSTEM may put a file: what is
    // made here is run by SYSTEM (the script) and by the account at the screen (the program),
    // and a folder that any account could write to would let one make the other run its own.
    let folder = std::env::current_exe()
        .ok()
        .and_then(|program| program.parent().map(|folder| folder.join("desktop")))
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into()))
                .join(NAME)
                .join("desktop")
        });
    let stem = format!("uia-{}", hash(SCRIPT));
    let script = folder.join(format!("{stem}.ps1"));
    let program = script.with_extension("exe");
    if program.is_file() {
        return Ok(program);
    }
    let said = |what: &str, error: std::io::Error| failed(format!("Couldn't {what}: {error}."));
    std::fs::create_dir_all(&folder).map_err(|error| said("make a folder for the desktop reader", error))?;
    // What an older agent left, which nothing runs any more.
    for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("uia-") && !name.starts_with(&stem) {
            _ = std::fs::remove_file(entry.path());
        }
    }
    // With the byte order mark that makes Windows PowerShell read it as UTF-8.
    let mut bytes = b"\xEF\xBB\xBF".to_vec();
    bytes.extend_from_slice(SCRIPT.as_bytes());
    std::fs::write(&script, bytes).map_err(|error| said("write the desktop reader", error))?;
    let log = folder.join("compile.log");
    let errors = std::fs::File::create(&log).map_err(|error| said("write a log", error))?;
    let mut compile = Command::new(powershell())
        .args(compile_arguments(&script, &program))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| said("start PowerShell", error))?;
    let deadline = Instant::now() + COMPILE;
    let status = loop {
        match compile.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                _ = compile.kill();
                return Err(failed("Making the desktop reader took too long."));
            }
            Err(error) => return Err(said("wait for PowerShell", error)),
        }
    };
    if !status.success() || !program.is_file() {
        let log = std::fs::read_to_string(&log).unwrap_or_default();
        return Err(failed(format!(
            "Couldn't make the desktop reader: {}",
            trimmed(&log)
        )));
    }
    Ok(program)
}

fn trimmed(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(MOST_SAID) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// Runs the program in `mode` as `user`, at the guest's screen, and what it says.
fn run_program(
    user: &str,
    mode: &str,
    environment: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<Vec<u8>, Error> {
    let program = prepared()?;
    let done = console::run(user, &program, &[mode.to_string()], environment, timeout)?;
    if done.timed_out {
        return Err(failed(format!(
            "The screen didn't answer in {} seconds.",
            timeout.as_secs()
        )));
    }
    if done.status != 0 {
        let errors = String::from_utf8_lossy(&done.errors);
        let said = trimmed(&errors);
        return Err(failed(if said.is_empty() {
            format!("Reading the screen failed (status {}).", done.status)
        } else {
            said
        }));
    }
    Ok(done.output)
}

pub fn elements(request: &Elements) -> Result<Tree, Error> {
    let mut environment = BTreeMap::new();
    environment.insert(
        "SVM_FRONT".to_string(),
        if request.front { "1" } else { "0" }.to_string(),
    );
    if let Some(app) = &request.app {
        environment.insert("SVM_APP".to_string(), app.clone());
    }
    let said = run_program(&request.user, "look", &environment, LOOK)?;
    serde_json::from_slice(&said)
        .map_err(|error| failed(format!("Couldn't read what the screen shows: {error}.")))
}

pub fn act(request: &Act) -> Result<(), Error> {
    let mut environment = BTreeMap::new();
    environment.insert("SVM_KEY".to_string(), request.key.clone());
    let action = match request.action {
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
    environment.insert("SVM_ACTION".to_string(), action.to_string());
    if let Some(text) = &request.text {
        environment.insert("SVM_TEXT".to_string(), text.clone());
    }
    run_program(&request.user, "act", &environment, ACT)
        .map(|_| ())
        .map_err(|error| {
            // What the reader says of a part that has no value to set: the host types it instead.
            if error.message.contains("It doesn't take text this way") {
                Error::new(ErrorCode::Unsupported, error.message)
            } else {
                error
            }
        })
}

pub fn trust(_request: &Trust) -> Result<Vec<u8>, Error> {
    Ok(serde_json::to_vec(&proto::desktop::Trusted {
        accessibility: true,
        session: true,
        ..Default::default()
    })
    .expect("plain data"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_are_told_apart_by_what_they_hold() {
        assert_eq!(hash("a"), hash("a"));
        assert_ne!(hash("a"), hash("b"));
        assert_eq!(hash("").len(), 16);
    }

    #[test]
    fn what_a_script_says_is_cut_short() {
        assert_eq!(trimmed("  bad \n"), "bad");
        let long = "é".repeat(MOST_SAID + 5);
        assert_eq!(trimmed(&long).chars().count(), MOST_SAID + 1);
    }
}
