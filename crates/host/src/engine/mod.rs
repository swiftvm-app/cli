//! What runs a machine: the system's virtualization, behind one trait.
//!
//! On a Mac that is Apple's Virtualization framework, in this process. On Linux it is KVM, through
//! a cloud-hypervisor process and a passt process that this one starts ([`tools`] finds them).
//! Windows machines run on QEMU, on both, which this process starts too ([`qemu`]).

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod qemu;
pub(crate) mod tools;

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use proto::agent::{Mount, SHARED};
use proto::{Input, ScreenSize};

use crate::store::{GuestOs, Install, Share};
use crate::{Error, ErrorCode, Result};

/// What a machine is made of, for an engine to run.
pub(crate) struct Spec {
    pub os: GuestOs,
    /// Open a native display in the machine process.
    #[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
    pub gui: bool,
    /// Initial account credentials for Apple's first-boot provisioning.
    #[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
    pub provisioning: Option<(String, String)>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub bootstrap_network: Option<OwnedFd>,
    /// The machine's, which names the sockets that don't fit in its folder.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub id: String,
    pub cpus: u32,
    /// In bytes.
    pub memory: u64,
    pub disk: DiskAttachment,
    /// The disc that sets the guest up on its first start.
    pub seed: Option<PathBuf>,
    /// The discs that a Windows machine installs itself from, until it has.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub install: Option<Install>,
    pub mac_address: String,
    /// The machine's folder, where an engine keeps what it has to remember about the machine.
    pub directory: PathBuf,
    /// The guest's end of its serial console.
    pub console: ConsoleEnd,
    /// Whether the guest can run virtual machines of its own.
    pub nested: bool,
    /// Folders of this computer that the guest gets, whose folders are there.
    pub shares: Vec<Share>,
}

/// Where the machine's disk is.
pub(crate) enum DiskAttachment {
    /// A raw image.
    File(PathBuf),
    /// A network block device: `nbd+unix:///disk?socket=<path>`.
    Network(String),
    /// The socket of a vhost-user block device.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    VhostUser(PathBuf),
}

pub(crate) struct ConsoleEnd {
    /// The guest reads what is typed to it from this.
    pub input: OwnedFd,
    /// The guest writes what it prints to this.
    pub output: OwnedFd,
}

/// Called when a machine stops without having been stopped through its engine: `None` when the
/// guest turned itself off, and otherwise what went wrong.
pub(crate) type Stopped = Box<dyn Fn(Option<String>) + Send + Sync>;

/// A machine that an engine has put together.
pub(crate) trait Engine: Send + Sync {
    /// Called on the process main thread before boot.
    fn open_window(&self, _title: &str) -> Result<Option<Box<dyn Window>>> {
        Ok(None)
    }

    fn start(&self) -> Result<()>;

    /// Asks the guest to shut down, as pressing a computer's power button does. Returns once it
    /// has been asked, not once it is off.
    fn request_stop(&self) -> Result<()>;

    /// Cuts the power. Returns once the machine is off, also when it was off already.
    fn stop(&self) -> Result<()>;

    /// A connection to `port` of the guest's socket device.
    fn connect(&self, port: u32) -> Result<OwnedFd>;

    /// Shares these folders with the running guest, and no others. The guest mounts them as
    /// [`Engine::mounts`] says.
    fn share(&self, shares: &[Share]) -> Result<()>;

    /// What the guest's agent mounts to see `shares`, after they `changed` or not. `None` when
    /// the guest mounts them by itself.
    fn mounts(&self, shares: &[Share], changed: bool) -> Option<Vec<Mount>> {
        Some(mounts(shares, changed))
    }

    /// The guest's display as it is now, for an engine that shows it from outside the guest.
    /// A Linux guest shows its screen through a VNC server of its own instead ([`crate::screen`]).
    fn frame(&self) -> Result<Frame> {
        Err(no_screen())
    }

    /// Presses keys and moves the pointer on the guest's display, one event after the other, and
    /// says how large the display is.
    fn input(&self, _events: &[Input]) -> Result<ScreenSize> {
        Err(no_screen())
    }
}

/// A picture of a guest's display, in 8-bit RGB.
pub(crate) struct Frame {
    pub size: ScreenSize,
    pub rgb: Vec<u8>,
}

pub(crate) fn no_screen() -> Error {
    Error::new(ErrorCode::Unsupported, "This machine's engine shows no screen.")
}

/// A native guest display, serviced by the process main thread.
pub(crate) trait Window {
    fn pump(&self);
    /// Replies on the UI thread after a requested shutdown has finished or failed.
    fn quit_reply(&self) -> Box<dyn Fn(bool) + Send>;
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use mac::guest::{
    mac_image_version, mac_install, mac_latest, mac_new_identifier, mac_provisioning,
    mac_restore_configuration, mac_supported, mac_validate_account, mac_validate_resources,
};

pub(crate) fn unsupported_mac() -> Error {
    Error::new(
        ErrorCode::Unsupported,
        "macOS guests require an Apple silicon Mac with virtualization support.",
    )
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
mod unsupported {
    use super::*;
    pub(crate) fn mac_supported() -> bool {
        false
    }
    pub(crate) fn mac_validate_resources(_: u32, _: u64) -> Result<()> {
        Err(unsupported_mac())
    }
    pub(crate) fn mac_provisioning() -> bool {
        false
    }
    pub(crate) fn mac_validate_account(_: &str, _: &str) -> Result<()> {
        Err(unsupported_mac())
    }
    pub(crate) fn mac_latest() -> Result<String> {
        Err(unsupported_mac())
    }
    pub(crate) fn mac_image_version(_: &Path) -> Result<u32> {
        Err(unsupported_mac())
    }
    pub(crate) fn mac_restore_configuration(
        _: &Path,
    ) -> Result<(crate::mac_storage::MacRequirements, Vec<u8>)> {
        Err(unsupported_mac())
    }
    pub(crate) fn mac_new_identifier(_: &Path) -> Result<()> {
        Err(unsupported_mac())
    }
    pub(crate) fn mac_install(
        _: &Path,
        _: u64,
        _: &Path,
        _: u32,
        _: u64,
        _: &str,
        _: &mut dyn FnMut(f64),
    ) -> Result<crate::mac_storage::MacRequirements> {
        Err(unsupported_mac())
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub(crate) use unsupported::*;

/// The tag of the device that holds all of a machine's shares, each a folder in it, on a Mac.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const SHARES_TAG: &str = proto::NAME;

/// What the guest mounts to see `shares` in [`SHARED`], after they `changed` or not. On a Mac
/// one device holds them all, and whatever it held before is forgotten when they change.
/// cloud-hypervisor has a device for each, tagged with its name, which stays as it is.
pub(crate) fn mounts(shares: &[Share], changed: bool) -> Vec<Mount> {
    if cfg!(target_os = "macos") {
        if shares.is_empty() {
            return Vec::new();
        }
        return vec![Mount {
            tag: SHARES_TAG.into(),
            path: SHARED.into(),
            read_only: false,
            fresh: changed,
        }];
    }
    shares
        .iter()
        .map(|share| Mount {
            tag: share.name.clone(),
            path: crate::shares::guest_path(GuestOs::Linux, &share.name),
            read_only: share.read_only,
            fresh: false,
        })
        .collect()
}

/// The name of the socket that serves the share called `name`, on Linux.
pub(crate) fn share_socket_name(name: &str) -> String {
    format!("fs-{name}")
}

#[cfg(target_os = "macos")]
pub(crate) fn new(spec: Spec, stopped: Stopped) -> Result<Box<dyn Engine>> {
    if spec.os == GuestOs::Windows {
        return Ok(Box::new(qemu::Machine::new(spec, stopped)?));
    }
    Ok(Box::new(mac::Machine::new(spec, stopped)?))
}

#[cfg(target_os = "linux")]
pub(crate) fn new(spec: Spec, stopped: Stopped) -> Result<Box<dyn Engine>> {
    match spec.os {
        GuestOs::Macos => Err(unsupported_mac()),
        GuestOs::Windows => Ok(Box::new(qemu::Machine::new(spec, stopped)?)),
        GuestOs::Linux => Ok(Box::new(linux::Machine::new(spec, stopped)?)),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn new(_spec: Spec, _stopped: Stopped) -> Result<Box<dyn Engine>> {
    Err(Error::new(
        ErrorCode::Unsupported,
        "Machines can't be started on this system.",
    ))
}

/// Fails unless machines on this computer can run machines of their own.
pub(crate) fn check_nested() -> Result<()> {
    #[cfg(target_os = "macos")]
    if mac::nested_supported() {
        return Ok(());
    }
    Err(no_nesting())
}

/// Why machines on this computer can't run machines of their own.
pub(crate) fn no_nesting() -> Error {
    Error::new(
        ErrorCode::Unsupported,
        if cfg!(target_os = "macos") {
            "This Mac can't let a machine run machines of its own: that takes an M3 or later and macOS 15 or later."
        } else {
            "Machines on this system can't run machines of their own."
        },
    )
}

/// Has what the engine of `os` needs ready, downloading it into `cache` if it isn't there yet.
/// `progress` is told how many bytes have arrived, and of how many if the server said.
pub(crate) fn prepare(os: GuestOs, cache: &Path, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<()> {
    // Tests don't download the engine: they start no machines.
    if cfg!(test) {
        return Ok(());
    }
    match os {
        GuestOs::Windows => tools::fetch_qemu(cache, progress).map(drop),
        GuestOs::Linux if cfg!(target_os = "linux") => tools::fetch(cache, progress),
        _ => Ok(()),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use qemu::end_machine_left_behind;

/// Whether this computer can run Windows machines, and this build has the agent they need.
pub(crate) fn windows_supported() -> bool {
    tools::qemu_supported() && !crate::WINDOWS_AGENT.is_empty()
}
