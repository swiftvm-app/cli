//! Installs the tools through the VM's private first-boot connection.

use super::{Link, files};
use crate::{Context, Error, ErrorCode, Result};
use std::io::{Read, Write};
use std::path::Path;

/// Stdin for the remote installer. sudo normally reads the first line. The installer itself
/// skips up to the marker so that passwordless sudo also receives the archive intact.
fn install_input(user: &str, password: &str, marker: &str) -> Result<Vec<u8>> {
    let mut input = format!("{password}\n{marker}\n").into_bytes();
    let mut archive = tar::Builder::new(&mut input);
    for (name, contents) in files(user)? {
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o644);
        header.set_size(contents.len() as u64);
        archive
            .append_data(&mut header, name, contents.as_slice())
            .context("pack the guest tools")?;
    }
    archive.into_inner().context("pack the guest tools")?;
    Ok(input)
}

/// A headless Mac may have no mounted tools volume. Unpack the same tools as root into a
/// private temporary directory. Only an internally generated hexadecimal marker is substituted.
const INSTALL: &str = r#"exec /usr/bin/sudo -S -k -p "" /bin/sh -ec '
while IFS= read -r line; do [ "$line" = MARKER ] && break; done
dir=$(/usr/bin/mktemp -d /private/tmp/@NAME@-tools.XXXXXXXX)
trap "/bin/rm -rf \"$dir\"" EXIT
cd "$dir"
/usr/bin/tar -xf -
/bin/sh ./install.sh
'"#;

/// One attempt to sign in with the provisioned account and install the tools. The caller
/// retries while the guest starts Remote Login. Only the VM can answer on this link.
pub(crate) fn bootstrap(
    user: &str,
    password: &str,
    link: &mut Link,
    running: impl Fn() -> bool,
) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut connection = link.ssh()?;
    let directory = Path::new(".");
    let account_file = proto::variable("ACCOUNT_FILE");
    let proxy_socket = proto::variable("BOOTSTRAP_SOCKET");
    let askpass = directory.join("bootstrap-askpass");
    // Read the pending account file directly; neither argv nor the environment carries a
    // password. Unattended setup requires macOS 27, which ships jq in /usr/bin.
    let mut helper = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o700)
        .open(&askpass)
        .at("write", &askpass)?;
    helper
        .write_all(format!("#!/bin/sh\nexec /usr/bin/jq -er . \"${account_file}\"\n").as_bytes())
        .at("write", &askpass)?;
    drop(helper);
    let marker = crate::random_hex(16)?;
    let input = install_input(user, password, &marker)?;
    let mut ssh = Command::new("/usr/bin/ssh")
        .env("SSH_ASKPASS", &askpass)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env(account_file, directory.join(crate::process::PENDING_ACCOUNT))
        .env(&proxy_socket, connection.path())
        .args(["-o", &format!("ProxyCommand=/usr/bin/nc -U \"${proxy_socket}\"")])
        .args(["-o", &format!("HostKeyAlias={}-guest", proto::NAME)])
        .args([
            "-T",
            "-F",
            "/dev/null",
            "-o",
            "PreferredAuthentications=password",
            "-o",
            "NumberOfPasswordPrompts=1",
            "-o",
            "ConnectTimeout=5",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "UserKnownHostsFile=./bootstrap-private-known-hosts",
            "-o",
            "GlobalKnownHostsFile=/dev/null",
            "-l",
            user,
            "--",
        ])
        .arg("localhost")
        .arg(crate::scripts::guest_text(INSTALL).replace("MARKER", &marker))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("start ssh for guest setup")?;
    let mut stdin = ssh.stdin.take().expect("piped");
    let sending = std::thread::spawn(move || stdin.write_all(&input));
    let stderr = ssh.stderr.take().expect("piped");
    let reading = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.take(8192).read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(45);
    let status = loop {
        if !running() {
            break Err(Error::new(ErrorCode::Guest, "The Mac guest is stopping."));
        }
        if let Err(error) = connection.poll().context("forward the private SSH connection") {
            break Err(error);
        }
        match ssh.try_wait().context("wait for guest setup") {
            Ok(Some(status)) => break Ok(status),
            Err(error) => break Err(error),
            Ok(None) if Instant::now() >= deadline => {
                break Err(Error::new(ErrorCode::TimedOut, "SSH guest setup timed out."));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(3)),
        }
    };
    if status.is_err() {
        _ = ssh.kill();
        _ = ssh.wait();
    }
    // nc can outlive an SSH process killed on timeout. Close its socket before waiting for
    // inherited pipes to reach EOF.
    drop(connection);
    let sent = sending.join().expect("sending the tools doesn't panic");
    let errors = reading.join().expect("reading ssh output doesn't panic");
    let status = status?;
    if !status.success() {
        let errors = String::from_utf8_lossy(&errors).replace(password, "[redacted]");
        let reason = errors
            .lines()
            .rfind(|line| !line.trim().is_empty())
            .unwrap_or_default();
        let reason: String = reason.chars().filter(|ch| !ch.is_control()).take(240).collect();
        return Err(Error::new(
            ErrorCode::Guest,
            format!("SSH guest setup exited with {status}. {reason}"),
        ));
    }
    sent.context("send the guest tools")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn headless_install_stream_contains_the_same_files_as_the_tools_volume() {
        let password = "a ' \" \t $";
        let prefix = format!("{password}\nknown-marker\n");
        let input = install_input("builder", password, "known-marker").unwrap();
        let mut archive = tar::Archive::new(input.strip_prefix(prefix.as_bytes()).unwrap());
        let mut unpacked = BTreeMap::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().to_str().unwrap().to_owned();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();
            unpacked.insert(name, data);
        }
        assert_eq!(unpacked, files("builder").unwrap());
        assert_eq!(unpacked["account"], b"builder");
        assert_eq!(&unpacked["agent"][..4], &[0xcf, 0xfa, 0xed, 0xfe]);
        assert!(!String::from_utf8_lossy(&unpacked["agent.plist"]).contains("@NAME@"));
    }
}
