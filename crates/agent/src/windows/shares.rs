//! A Windows guest's shared folders: a drive that Windows' own WebDAV client maps, from where
//! the host serves them ([`proto::agent::WINDOWS_SHARED`]). The agent maps it as SYSTEM, whose
//! drives are those of every account, and maps it again at each start of Windows, until the host
//! says otherwise.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use proto::agent::Mount;
use proto::{Error, ErrorCode};

/// How long a mapping that was kept from before is tried again for, as Windows starts.
const RESTORING: Duration = Duration::from_secs(180);
/// How long a mapping that the host asks for is tried for: Windows' network and its WebDAV client
/// may not be ready yet, as it starts. The host waits a minute for the answer.
const MAPPING: Duration = Duration::from_secs(45);
/// Between tries.
const AGAIN: Duration = Duration::from_secs(5);

/// One change of the drive at a time.
static CHANGING: Mutex<()> = Mutex::new(());
/// Counts what the host asked for, so that restoring gives way to it.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// Where what the host asked for last is kept: by this program, in Program Files, which only
/// administrators and SYSTEM may change. What is kept there SYSTEM maps as Windows starts.
pub fn saved() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("shares.json"))
}

/// What the host asked for last, if it was kept.
fn kept() -> Option<Mount> {
    let bytes = std::fs::read(saved()?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The location `\\host@port\path` that Windows maps for `http://host:port/path/`, and the drive.
/// Only plain names, numbers and the secret's hexadecimal: nothing that `net use` could take for
/// something else.
fn parse(mount: &Mount) -> Option<(String, String)> {
    let drive = &mount.path;
    let letter = drive.strip_suffix(':')?;
    if letter.len() != 1 || !letter.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    let rest = mount.tag.strip_prefix("http://")?;
    let (authority, path) = rest.split_once('/')?;
    let (host, port) = authority.split_once(':')?;
    let plain = |text: &str, extra: &[u8]| {
        !text.is_empty()
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || extra.contains(&byte))
    };
    if !plain(host, b".-") || port.parse::<u16>().is_err() {
        return None;
    }
    let names: Vec<&str> = path.split('/').filter(|name| !name.is_empty()).collect();
    if names.is_empty() || !names.iter().all(|name| plain(name, b"")) {
        return None;
    }
    Some((
        format!(r"\\{host}@{port}\{}", names.join(r"\")),
        drive.to_ascii_uppercase(),
    ))
}

/// The name that the host's address goes by in the guest. Windows puts a UNC path with an address
/// in the Internet zone: a program on it asks first, which no one is there to answer, and
/// SmartScreen looks at it. A path with a name is in the Local intranet, as a file server's is.
const HOST_NAME: &str = "svm-host";

/// `location` with the host's name in place of its address, once the name is in the hosts file.
/// What isn't an address is left as it is.
fn named(location: &str) -> String {
    let Some(rest) = location.strip_prefix(r"\\") else {
        return location.to_string();
    };
    let Some((address, after)) = rest.split_once('@') else {
        return location.to_string();
    };
    if address.parse::<std::net::Ipv4Addr>().is_err() {
        return location.to_string();
    }
    let hosts =
        std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join(r"System32\drivers\etc\hosts");
    if write_name(&hosts, address).is_err() {
        // Without the name, the address still maps: the programs on it ask first.
        return location.to_string();
    }
    format!(r"\\{HOST_NAME}@{after}")
}

/// Has the hosts file at `path` give `address` the name, and no other address.
fn write_name(path: &std::path::Path, address: &str) -> std::io::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut lines = Vec::new();
    let mut named = false;
    for line in text.lines() {
        let words: Vec<&str> = line.split('#').next().unwrap_or("").split_whitespace().collect();
        if !words
            .iter()
            .skip(1)
            .any(|word| word.eq_ignore_ascii_case(HOST_NAME))
        {
            lines.push(line.to_string());
        } else if !named && words == [address, HOST_NAME] {
            lines.push(line.to_string());
            named = true;
        }
    }
    if !named {
        lines.push(format!("{address} {HOST_NAME}"));
    }
    let mut new = lines.join("\r\n");
    new.push_str("\r\n");
    if new == text {
        return Ok(());
    }
    std::fs::write(path, new)
}

fn run(program: &str, arguments: &[&str]) -> std::io::Result<Output> {
    Command::new(program).args(arguments).output()
}

/// Maps `location` as `drive`, in place of whatever it was.
fn map(location: &str, drive: &str) -> Result<(), Error> {
    // The redirector of WebDAV to drives is a service of its own, which is off until it is needed.
    _ = run("sc.exe", &["config", "WebClient", "start=", "auto"]);
    _ = run("net.exe", &["start", "WebClient"]);
    unmap(drive);
    let location = &named(location);
    let output = run("net.exe", &["use", drive, location, "/persistent:no"])
        .map_err(|error| Error::new(ErrorCode::Guest, format!("Couldn't run net.exe: {error}.")))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let said = if said.trim().is_empty() {
            String::from_utf8_lossy(&output.stdout)
        } else {
            said
        };
        return Err(Error::new(
            ErrorCode::Guest,
            format!(
                "Windows didn't map the shared folders as {drive}: {}",
                said.trim()
            ),
        ));
    }
    Ok(())
}

fn unmap(drive: &str) {
    _ = run("net.exe", &["use", drive, "/delete", "/y"]);
}

/// Maps the drive that `mounts` says, or none: what the host shares now.
pub fn mount(mounts: &[Mount]) -> Result<(), Error> {
    ASKED.fetch_add(1, Ordering::SeqCst);
    let _changing = CHANGING.lock().unwrap();
    let Some(mount) = mounts.first() else {
        // What was mapped before, if anything, which only the kept note says.
        if let Some((_, drive)) = kept().and_then(|mount| parse(&mount)) {
            unmap(&drive);
        }
        if let Some(path) = saved() {
            _ = std::fs::remove_file(path);
        }
        return Ok(());
    };
    let (location, drive) = parse(mount).ok_or_else(|| {
        Error::new(
            ErrorCode::InvalidArgument,
            "The shared folders' location isn't one that the agent maps.",
        )
    })?;
    // The server lists what it shares afresh whenever Windows looks: a drive that is mapped
    // already, to the same place, stays as it is, and so do the files open on it.
    let same = kept().and_then(|kept| parse(&kept)) == Some((location.clone(), drive.clone()));
    // Kept first: a Windows that starts again maps this, whether it was mapped now or not.
    if let Some(path) = saved() {
        _ = std::fs::write(path, serde_json::to_vec(mount).expect("plain data"));
    }
    if same && mapped(&drive) {
        return Ok(());
    }
    let deadline = Instant::now() + MAPPING;
    loop {
        match map(&location, &drive) {
            Err(_) if Instant::now() + AGAIN < deadline => std::thread::sleep(AGAIN),
            result => return result,
        }
    }
}

/// Whether `drive` is there, mapped by an agent that ran before this one.
fn mapped(drive: &str) -> bool {
    std::path::Path::new(&format!("{drive}\\")).exists()
}

/// Maps the drive that the host asked for last, as Windows starts: the network and the WebDAV
/// client may take a while. Gives way to what the host asks for meanwhile.
pub fn restore() {
    // Before the note is read: what the host asks for meanwhile wins.
    let asked = ASKED.load(Ordering::SeqCst);
    let Some(mount) = kept() else { return };
    let Some((location, drive)) = parse(&mount) else {
        return;
    };
    let deadline = Instant::now() + RESTORING;
    while Instant::now() < deadline {
        {
            let _changing = CHANGING.lock().unwrap();
            if ASKED.load(Ordering::SeqCst) != asked {
                return;
            }
            // An agent that starts again, as it does when it is updated, finds the drive mapped:
            // the files open on it stay open.
            if mapped(&drive) {
                return;
            }
            match map(&location, &drive) {
                Ok(()) => return,
                Err(error) => eprintln!("{}", error.message),
            }
        }
        std::thread::sleep(AGAIN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hosts_file_names_the_host_once() {
        let folder = std::env::temp_dir().join(format!("svm-hosts-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let hosts = folder.join("hosts");
        let read = || std::fs::read_to_string(&hosts).unwrap();

        // No file, and a file that has other names.
        write_name(&hosts, "10.0.2.2").unwrap();
        assert_eq!(read(), "10.0.2.2 svm-host\r\n");
        std::fs::write(&hosts, "# names\r\n127.0.0.1 localhost\r\n").unwrap();
        write_name(&hosts, "10.0.2.2").unwrap();
        assert_eq!(read(), "# names\r\n127.0.0.1 localhost\r\n10.0.2.2 svm-host\r\n");
        // Again: nothing changes. Another address for the name replaces the first.
        write_name(&hosts, "10.0.2.2").unwrap();
        assert_eq!(read(), "# names\r\n127.0.0.1 localhost\r\n10.0.2.2 svm-host\r\n");
        write_name(&hosts, "10.0.2.3").unwrap();
        assert_eq!(read(), "# names\r\n127.0.0.1 localhost\r\n10.0.2.3 svm-host\r\n");
        // A commented line isn't one.
        std::fs::write(&hosts, "#10.0.2.2 svm-host\r\n").unwrap();
        write_name(&hosts, "10.0.2.2").unwrap();
        assert_eq!(read(), "#10.0.2.2 svm-host\r\n10.0.2.2 svm-host\r\n");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn only_an_address_gets_the_name() {
        assert_eq!(named(r"\\host.example@80\a"), r"\\host.example@80\a");
        assert_eq!(named("not a location"), "not a location");
    }

    fn mount(tag: &str, path: &str) -> Mount {
        Mount {
            tag: tag.into(),
            path: path.into(),
            read_only: false,
            fresh: false,
        }
    }

    #[test]
    fn locations_become_webdav_drives_and_nothing_else() {
        assert_eq!(
            parse(&mount("http://10.0.2.2:51234/0123abcd/", "Z:")),
            Some((r"\\10.0.2.2@51234\0123abcd".into(), "Z:".into()))
        );
        assert_eq!(parse(&mount("http://10.0.2.2:80/a/b", "y:")).unwrap().1, "Y:");
        for (tag, drive) in [
            ("https://10.0.2.2:80/a/", "Z:"),
            ("http://10.0.2.2/a/", "Z:"),
            ("http://10.0.2.2:80/", "Z:"),
            ("http://10.0.2.2:80/a b/", "Z:"),
            ("http://10.0.2.2:80/a&b/", "Z:"),
            ("http://10.0.2.2:99999/a/", "Z:"),
            ("http://10.0.2.2:80/a/", "ZZ:"),
            ("http://10.0.2.2:80/a/", "Z"),
            ("http://10.0.2.2:80/a/", "/mnt/shared"),
        ] {
            assert_eq!(parse(&mount(tag, drive)), None, "{tag} {drive}");
        }
    }
}
