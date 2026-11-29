//! Guest tools for Mac guests. The tools volume also lets a person finish setup from Terminal.

use std::path::Path;

use crate::Result;
use std::collections::BTreeMap;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod bootstrap;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use bootstrap::bootstrap;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod link;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use link::Link;

pub(crate) fn volume() -> String {
    // A Joliet volume label fits sixteen characters. Keep room for the TOOLS suffix.
    let prefix: String = proto::NAME
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(11)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    format!("{prefix}TOOLS")
}

/// Writes the guest tools disc in the machine's folder.
pub(crate) fn write(directory: &Path, user: &str) -> Result<()> {
    crate::iso::write(
        &directory.join(crate::process::SEED_FILE),
        &volume(),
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
