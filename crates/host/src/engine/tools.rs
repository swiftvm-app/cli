//! The programs that run machines on Linux: cloud-hypervisor and its firmware, of versions that
//! are known to work, and passt.
//!
//! Each is taken from next to this program first, where an app that bundles the library puts
//! them. Otherwise cloud-hypervisor and the firmware are downloaded into the cache and checked
//! against the checksums below, and passt is looked for where the system keeps programs:
//! distributions build it, and no build of it is published for every processor.

use std::path::{Path, PathBuf};

use crate::download::{self, Digest, Wanted};
use crate::images::Algorithm;
use crate::{Context, Error, ErrorCode, Result};

/// A file of a release, as it was published.
struct Pinned {
    url: &'static str,
    /// Its name next to this program, and in the cache.
    file_name: &'static str,
    sha256: &'static str,
}

impl Pinned {
    fn wanted(&self) -> Wanted<'static> {
        Wanted {
            url: self.url,
            folder: "engine",
            file_name: self.file_name,
            algorithm: Algorithm::Sha256,
            digest: Digest::Known(self.sha256),
        }
    }
}

const HYPERVISOR: Pinned = if cfg!(target_arch = "aarch64") {
    Pinned {
        url: "https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/v55.0/cloud-hypervisor-static-aarch64",
        file_name: "cloud-hypervisor",
        sha256: "446de7552dacc83bc86d1137e7ffa7c2d204cdda4850eac4f2d2666d63c0f697",
    }
} else {
    Pinned {
        url: "https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/v55.0/cloud-hypervisor-static",
        file_name: "cloud-hypervisor",
        sha256: "ce7133bf535ed5a4e2a63ea1f26025445a5b1241f73ddfb81ff2fbcb2e803a59",
    }
};

/// UEFI for cloud-hypervisor, from its own build of EDK II.
const FIRMWARE: Pinned = if cfg!(target_arch = "aarch64") {
    Pinned {
        url: "https://github.com/cloud-hypervisor/edk2/releases/download/ch-97eeb7b09/CLOUDHV_EFI.fd",
        file_name: "CLOUDHV_EFI.fd",
        sha256: "13cf4eddc44f3fac4e223b54bcf958de99539297fee8b61cca2605ab5b5009fb",
    }
} else {
    Pinned {
        url: "https://github.com/cloud-hypervisor/edk2/releases/download/ch-97eeb7b09/CLOUDHV.fd",
        file_name: "CLOUDHV.fd",
        sha256: "dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624",
    }
};

/// The release of this repository that QEMU, which runs Windows machines, is downloaded from. Its
/// files are built by scripts/build-qemu.sh, and published with their checksums by
/// .github/workflows/qemu.yml, which tags the release so.
const QEMU_RELEASE: &str = "https://github.com/swiftvm-app/cli/releases/download/qemu-11.1.4-1";
/// The folder of the cache that it goes in, of its own for each release.
const QEMU_FOLDER: &str = "engine/qemu-11.1.4-1";

/// QEMU's program, as it is called, and on which system it runs.
const QEMU_PROGRAM: &str = if cfg!(target_arch = "aarch64") {
    "qemu-system-aarch64"
} else {
    "qemu-system-x86_64"
};
/// The UEFI firmware that QEMU boots, and the blank store of its variables that each machine
/// gets a copy of.
const QEMU_FIRMWARE: &str = if cfg!(target_arch = "aarch64") {
    "edk2-aarch64-code.fd"
} else {
    "edk2-x86_64-code.fd"
};
const QEMU_VARIABLES: &str = if cfg!(target_arch = "aarch64") {
    "edk2-arm-vars.fd"
} else {
    "edk2-i386-vars.fd"
};

const PASST: &str = "passt";
const VIRTIOFSD: &str = "virtiofsd";
/// Where distributions put virtiofsd, which isn't on the `PATH`.
const VIRTIOFSD_PLACES: [&str; 3] = [
    "/usr/libexec/virtiofsd",
    "/usr/lib/qemu/virtiofsd",
    "/usr/lib/virtiofsd",
];

/// Where the engine's programs are.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct Tools {
    pub hypervisor: PathBuf,
    pub firmware: PathBuf,
    pub passt: PathBuf,
}

/// A file called `name` next to this program.
fn beside_program(name: &str) -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    let found = program.parent()?.join(name);
    found.is_file().then_some(found)
}

/// Has cloud-hypervisor and the firmware in the cache, unless they are next to this program.
pub(crate) fn fetch(cache: &Path, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<()> {
    for pinned in [&HYPERVISOR, &FIRMWARE] {
        if beside_program(pinned.file_name).is_none() {
            let file = download::fetch_file(cache, &pinned.wanted(), progress)?;
            if pinned.file_name == HYPERVISOR.file_name {
                make_runnable(&file)?;
            }
        }
    }
    Ok(())
}

fn make_runnable(file: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).at("make runnable", file)
}

fn pinned(cache: &Path, pinned: &Pinned) -> Result<PathBuf> {
    beside_program(pinned.file_name)
        .or_else(|| download::cached_file(cache, &pinned.wanted()))
        .ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                format!(
                    "{} isn't in the cache. Starting the machine again downloads it.",
                    pinned.file_name
                ),
            )
        })
}

/// Finds the engine's programs, without downloading anything.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn find(cache: &Path) -> Result<Tools> {
    Ok(Tools {
        hypervisor: pinned(cache, &HYPERVISOR)?,
        firmware: pinned(cache, &FIRMWARE)?,
        passt: passt()?,
    })
}

/// What runs Windows machines: QEMU, its firmware, and the blank store of the firmware's
/// variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Qemu {
    pub program: PathBuf,
    pub firmware: PathBuf,
    pub variables: PathBuf,
}

/// Whether a QEMU is built for this computer: a Mac with Apple silicon, or Linux.
pub(crate) fn qemu_supported() -> bool {
    cfg!(any(
        target_os = "linux",
        all(target_os = "macos", target_arch = "aarch64")
    ))
}

/// The files of a QEMU release for this computer: the name each is published under, compressed,
/// and its own name.
fn qemu_assets() -> [(String, &'static str); 3] {
    let system = if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    [
        (format!("{QEMU_PROGRAM}-{system}.zst"), QEMU_PROGRAM),
        (format!("{QEMU_FIRMWARE}.zst"), QEMU_FIRMWARE),
        (format!("{QEMU_VARIABLES}.zst"), QEMU_VARIABLES),
    ]
}

/// The SHA-256 of each file of [`QEMU_RELEASE`], from its SHA256SUMS, kept here so that a file
/// changed in the release, with its listed checksum, is still refused.
fn qemu_sha256(asset: &str) -> Option<&'static str> {
    Some(match asset {
        "qemu-system-aarch64-macos.zst" => "c9c29c15a246b510b2f193a2ded6b055803e9aa57b70a944f6ef3082c891e7ec",
        "qemu-system-aarch64-linux.zst" => "e5baa3cdaa9937ac5b840036bf1221dc7c678d46318ca8db7af6723477cae8dd",
        "qemu-system-x86_64-linux.zst" => "764da90e15fb2a1ce5d927cf19cbce4b29611697f5aa317c1deab60a8ae6f28f",
        "edk2-aarch64-code.fd.zst" => "093b6e33251b84e5c0247a7d88c2c623301c13146698a009e3c28beeeee7a513",
        "edk2-arm-vars.fd.zst" => "aa66876fd0b54e1e1878dc48e0747babfb2959535d1d7d0625bb7d96b1cd7bdd",
        "edk2-x86_64-code.fd.zst" => "f108878f3e8e44bd61bbc416cc6ef40d0a0ae4ad3a3d5452a5aa394b2704de04",
        "edk2-i386-vars.fd.zst" => "8f60c443182e3f48cee340dbed255df57e277543a964eaa4b9adec1aeafbad18",
        _ => return None,
    })
}

/// The QEMU that the user chose with `<NAME>_QEMU`, whose firmware is next to it or where its
/// installation keeps it, `../share/qemu`, as Homebrew's and a build's do.
fn chosen_qemu() -> Result<Option<Qemu>> {
    let variable = proto::variable("QEMU");
    let Some(program) = std::env::var_os(&variable).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let program = PathBuf::from(program);
    if !program.is_file() {
        return Err(Error::new(
            ErrorCode::NotFound,
            format!("{variable} names {}, which isn't a program.", program.display()),
        ));
    }
    let folder = program.parent().unwrap_or(Path::new("."));
    let places = [folder.to_owned(), folder.join("../share/qemu")];
    let find = |name: &str| {
        places
            .iter()
            .map(|place| place.join(name))
            .find(|candidate| candidate.is_file())
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::NotFound,
                    format!(
                        "{name}, the firmware that {} boots, isn't next to it or in ../share/qemu.",
                        program.display()
                    ),
                )
            })
    };
    Ok(Some(Qemu {
        firmware: find(QEMU_FIRMWARE)?,
        variables: find(QEMU_VARIABLES)?,
        program,
    }))
}

/// QEMU and its firmware next to this program, where an app that bundles the library puts them.
fn qemu_beside_program() -> Option<Qemu> {
    Some(Qemu {
        program: beside_program(QEMU_PROGRAM)?,
        firmware: beside_program(QEMU_FIRMWARE)?,
        variables: beside_program(QEMU_VARIABLES)?,
    })
}

fn qemu_in_cache(cache: &Path) -> Option<Qemu> {
    let folder = cache.join(QEMU_FOLDER);
    let found = |name: &str| Some(folder.join(name)).filter(|path| path.is_file());
    Some(Qemu {
        program: found(QEMU_PROGRAM)?,
        firmware: found(QEMU_FIRMWARE)?,
        variables: found(QEMU_VARIABLES)?,
    })
}

fn no_qemu() -> Error {
    Error::new(
        ErrorCode::Unsupported,
        "Windows machines need a Mac with Apple silicon, or Linux.",
    )
}

/// Has QEMU ready for Windows machines, downloading it into `cache` unless the user chose one or
/// it is next to this program. `progress` is told how many bytes have arrived, and of how many.
pub(crate) fn fetch_qemu(cache: &Path, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<Qemu> {
    if !qemu_supported() {
        return Err(no_qemu());
    }
    if let Some(chosen) = chosen_qemu()? {
        return Ok(chosen);
    }
    if let Some(found) = qemu_beside_program() {
        return Ok(found);
    }
    for (asset, name) in qemu_assets() {
        let unpacked = cache.join(QEMU_FOLDER).join(name);
        if unpacked.is_file() {
            continue;
        }
        let url = format!("{QEMU_RELEASE}/{asset}");
        let sha256 = qemu_sha256(&asset)
            .ok_or_else(|| Error::new(ErrorCode::Io, format!("{asset} has no known checksum.")))?;
        let compressed = download::fetch_file(
            cache,
            &Wanted {
                url: &url,
                folder: QEMU_FOLDER,
                file_name: &asset,
                algorithm: Algorithm::Sha256,
                digest: Digest::Known(sha256),
            },
            progress,
        )?;
        unpack(&compressed, &unpacked)?;
        if name == QEMU_PROGRAM {
            make_runnable(&unpacked)?;
        }
    }
    qemu_in_cache(cache)
        .ok_or_else(|| Error::new(ErrorCode::Io, "QEMU was downloaded, and isn't in the cache."))
}

/// Writes what the zstd file `compressed` holds to `file`, which is never seen half written.
fn unpack(compressed: &Path, file: &Path) -> Result<()> {
    let partial = file.with_extension(format!("{}.partial", std::process::id()));
    let result = (|| {
        let input = std::fs::File::open(compressed).at("open", compressed)?;
        let mut output = std::fs::File::create(&partial).at("create", &partial)?;
        zstd::stream::copy_decode(input, &mut output).at("unpack", compressed)?;
        output.sync_all().at("write", &partial)?;
        std::fs::rename(&partial, file).at("write", file)
    })();
    if result.is_err() {
        _ = std::fs::remove_file(&partial);
    }
    result
}

/// Finds QEMU for a Windows machine, without downloading anything.
pub(crate) fn find_qemu(cache: &Path) -> Result<Qemu> {
    if !qemu_supported() {
        return Err(no_qemu());
    }
    if let Some(chosen) = chosen_qemu()? {
        return Ok(chosen);
    }
    qemu_beside_program()
        .or_else(|| qemu_in_cache(cache))
        .ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                "QEMU isn't in the cache. Starting the machine again downloads it.",
            )
        })
}

/// passt next to this program, or on the `PATH`. It has to be one that serves vhost-user, which
/// came in 2025: Debian 13, Fedora 42 and Ubuntu 25.04 have it, Ubuntu 24.04 doesn't.
fn passt() -> Result<PathBuf> {
    let found = beside_program(PASST).or_else(|| {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|directory| directory.join(PASST))
            .find(|candidate| candidate.is_file())
    });
    let Some(passt) = found else {
        return Err(Error::new(
            ErrorCode::NotFound,
            "passt isn't installed, and machines need it for their network. Install the passt package, or put passt next to this program.",
        ));
    };
    let help = std::process::Command::new(&passt)
        .arg("--help")
        .stdin(std::process::Stdio::null())
        .output()
        .at("run", &passt)?;
    let text = [help.stdout, help.stderr].concat();
    if !String::from_utf8_lossy(&text).contains("--vhost-user") {
        return Err(Error::new(
            ErrorCode::Unsupported,
            format!(
                "{} is too old: machines need a passt that has --vhost-user, from 2025 or later. Put a newer one next to this program.",
                passt.display()
            ),
        ));
    }
    Ok(passt)
}

/// virtiofsd, which serves a shared folder to a machine: next to this program, where the
/// release puts one, or the system's.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn virtiofsd() -> Result<PathBuf> {
    beside_program(VIRTIOFSD)
        .or_else(|| {
            VIRTIOFSD_PLACES
                .iter()
                .map(PathBuf::from)
                .chain(
                    std::env::var_os("PATH")
                        .map(|path| std::env::split_paths(&path).map(|directory| directory.join(VIRTIOFSD)).collect::<Vec<_>>())
                        .unwrap_or_default(),
                )
                .find(|candidate| candidate.is_file())
        })
        .ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                "virtiofsd isn't installed, and shared folders need it. Install the virtiofsd package, or put virtiofsd next to this program.",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_of_qemu_has_a_known_checksum() {
        for (asset, _) in qemu_assets() {
            let sha256 = qemu_sha256(&asset).unwrap_or_else(|| panic!("{asset}"));
            assert_eq!(sha256.len(), 64);
            assert!(sha256.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn the_pinned_files_are_for_this_processor() {
        for pinned in [&HYPERVISOR, &FIRMWARE] {
            assert!(pinned.url.starts_with("https://github.com/cloud-hypervisor/"));
            assert_eq!(pinned.sha256.len(), 64);
            assert!(pinned.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
        assert_eq!(
            HYPERVISOR.url.ends_with("-aarch64"),
            cfg!(target_arch = "aarch64")
        );
        assert_eq!(
            FIRMWARE.file_name == "CLOUDHV_EFI.fd",
            cfg!(target_arch = "aarch64")
        );
    }
}
