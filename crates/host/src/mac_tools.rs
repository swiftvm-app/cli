//! Guest tools for Mac guests. The tools volume also lets a person finish setup from Terminal.

use std::path::Path;

use crate::{Context, Error, ErrorCode, Result};
use std::collections::BTreeMap;
use std::io::{Read, Write};

/// Writes the guest tools disc in the machine's folder.
pub(crate) fn write(directory: &Path, user: &str) -> Result<()> {
    crate::iso::write(
        &directory.join(crate::process::SEED_FILE),
        "SVMTOOLS",
        &files(user)?,
    )
}

fn files(user: &str) -> Result<BTreeMap<String, Vec<u8>>> {
    crate::seed::check_user(user)?;
    Ok([
        ("agent".into(), program()?.to_vec()),
        ("account".into(), user.as_bytes().to_vec()),
        (
            "install.sh".into(),
            crate::scripts::guest_text(include_str!("../guest/macos/install.sh")).into_bytes(),
        ),
        (
            "agent.plist".into(),
            crate::scripts::guest_text(include_str!("../guest/macos/agent.plist")).into_bytes(),
        ),
    ]
    .into_iter()
    .collect())
}

pub(crate) fn program() -> Result<&'static [u8]> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return Ok(crate::MAC_AGENT);
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    return Err(crate::engine::unsupported_mac());
}

/// An IPv4 lease for this virtual Ethernet card in Apple's /var/db/dhcpd_leases.
/// bootpd strips the leading zeroes from the MAC address and writes expirations in hex.
fn leased_address(text: &str, mac: &str, now: u64) -> Option<std::net::Ipv4Addr> {
    fn octets(mac: &str) -> Option<[u8; 6]> {
        mac.split(':')
            .map(|octet| u8::from_str_radix(octet, 16).ok())
            .collect::<Option<Vec<_>>>()?
            .try_into()
            .ok()
    }
    let wanted = octets(mac)?;
    text.split('{')
        .skip(1)
        .filter_map(|record| {
            let (record, _) = record.split_once('}')?;
            let mut address = None;
            let mut hardware = None;
            let mut expiry = None;
            for line in record.lines().map(str::trim) {
                if let Some(value) = line.strip_prefix("ip_address=") {
                    address = value.parse().ok();
                } else if let Some(value) = line.strip_prefix("hw_address=1,") {
                    hardware = octets(value);
                } else if let Some(value) = line.strip_prefix("lease=0x") {
                    expiry = u64::from_str_radix(value, 16).ok();
                }
            }
            let expiry = expiry?;
            if hardware? != wanted || expiry <= now {
                return None;
            }
            Some((expiry, address?))
        })
        .max_by_key(|(expiry, _)| *expiry)
        .map(|(_, address)| address)
}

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
dir=$(/usr/bin/mktemp -d /private/tmp/svm-tools.XXXXXXXX)
trap "/bin/rm -rf \"$dir\"" EXIT
cd "$dir"
/usr/bin/tar -xf -
/bin/sh ./install.sh
'"#;

/// One attempt to sign in with the provisioned account and install the tools. The caller
/// retries while the guest starts Remote Login. ssh pins the key across DHCP address changes.
pub(crate) fn bootstrap(directory: &Path, user: &str, password: &str, mac_address: &str) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let leases = Path::new("/var/db/dhcpd_leases");
    let text = std::fs::read_to_string(leases).at("read", leases)?;
    let address = leased_address(&text, mac_address, crate::now())
        .ok_or_else(|| Error::new(ErrorCode::Guest, "The Mac guest has no DHCP lease yet."))?;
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
        .write_all(b"#!/bin/sh\nexec /usr/bin/jq -er . \"$SVM_ACCOUNT_FILE\"\n")
        .at("write", &askpass)?;
    drop(helper);
    let marker = crate::random_hex(16)?;
    let input = install_input(user, password, &marker)?;
    let mut ssh = Command::new("/usr/bin/ssh")
        .current_dir(directory)
        .env("SSH_ASKPASS", &askpass)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env(
            "SVM_ACCOUNT_FILE",
            directory.join(crate::process::PENDING_ACCOUNT),
        )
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
            "HostKeyAlias=svm-guest",
            "-o",
            "UserKnownHostsFile=./bootstrap-known-hosts",
            "-o",
            "GlobalKnownHostsFile=/dev/null",
            "-l",
            user,
            "--",
        ])
        .arg(address.to_string())
        .arg(INSTALL.replace("MARKER", &marker))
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
        match ssh.try_wait().context("wait for guest setup") {
            Ok(Some(status)) => break Ok(status),
            Err(error) => break Err(error),
            Ok(None) if Instant::now() >= deadline => {
                break Err(Error::new(ErrorCode::TimedOut, "SSH guest setup timed out."));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
        }
    };
    if status.is_err() {
        _ = ssh.kill();
        _ = ssh.wait();
    }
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
            format!("SSH guest setup at {address} exited with {status}. {reason}"),
        ));
    }
    sent.context("send the guest tools")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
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

    #[test]
    fn selects_latest_unexpired_ethernet_lease_for_the_guest() {
        let lease = |ip, hw, expiry| {
            format!("{{\n ip_address=192.168.64.{ip}\n hw_address={hw}\n lease=0x{expiry:x}\n}}\n")
        };
        let mac = "02:00:fa:00:11:b5";
        let text = lease(2, "1,2:0:fa:0:11:b5", 40)
            + &lease(3, "1,2:0:fa:0:11:b5", 50)
            + &lease(4, "1,2:0:fa:0:11:b6", 60)
            + &lease(5, "ff,2:0:fa:0:11:b5", 70);
        assert_eq!(leased_address(&text, mac, 45), Some([192, 168, 64, 3].into()));
        assert_eq!(leased_address(&text, mac, 50), None);
    }
}
