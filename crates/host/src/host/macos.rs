//! Creation of a Mac from an Apple restore image or a stopped Mac's saved disk.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use super::{CreateOptions, DEFAULT_CPUS, GuestOs, Host, Machine, Progress, SavedImage, Source, mac_address};
use crate::store::{Config, DiskConfig, DiskFormat, MAC_CONFIG_VERSION};
use crate::{
    Context, Error, ErrorCode, Result, download, engine, mac_storage, mac_tools, now, random_hex, seed,
};

const DEFAULT_MAC_DISK: u64 = 64 << 30;
const DEFAULT_MAC_MEMORY: u64 = 8 << 30;

pub(super) fn check_host() -> Result<()> {
    if engine::mac_supported() {
        Ok(())
    } else {
        Err(engine::unsupported_mac())
    }
}

/// Fails when a password is given for an unattended setup and `available` says that this host
/// can't do one.
fn check_provisioning(password_given: bool, available: bool) -> Result<()> {
    if password_given && !available {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Unattended account setup needs macOS 27 or later. Omit --password and use start --gui for Setup Assistant.",
        ));
    }
    Ok(())
}

/// How many virtual Macs Apple lets a Mac run at once.
const MOST_RUNNING: usize = 2;

/// Fails with `limit` when `running` virtual Macs are running already, which is as many as the
/// computer allows. The machine is `name`.
fn check_limit(name: &str, running: &[String]) -> Result<()> {
    if running.len() < MOST_RUNNING {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::Limit,
        format!(
            "A Mac runs two virtual Macs at most, and {} {} running. Stop one, then start \"{name}\" again.",
            running.join(" and "),
            if running.len() == 1 { "is" } else { "are" },
        ),
    ))
}

impl Host {
    /// Fails with `limit` if starting the Mac `name` would be a third running Mac of this store.
    /// Macs of other stores, and other programs, count too, which the framework reports when the
    /// machine starts.
    pub(super) fn check_mac_limit(&self, name: &str) -> Result<()> {
        let running: Vec<String> = self
            .store
            .names()?
            .into_iter()
            .filter(|other| other != name)
            .filter(|other| {
                let directory = self.store.directory(other);
                Config::load(&directory).is_ok_and(|config| config.os == GuestOs::Macos)
                    && super::running_process(&directory).is_some()
            })
            .collect();
        check_limit(name, &running)
    }

    pub(super) fn create_mac(
        &self,
        options: CreateOptions,
        saved: Option<&SavedImage>,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Machine> {
        check_host()?;
        let invalid = |message: &str| Error::new(ErrorCode::InvalidArgument, message);
        if options.nested || !options.scripts.is_empty() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "--nested and --script need a Linux guest. A Mac can't run either.",
            ));
        }
        // Before anything is downloaded, installed or looked at: without it, the Mac would wait
        // for Setup Assistant, which nobody answers.
        check_provisioning(options.password.is_some(), engine::mac_provisioning())?;
        let shares = super::create_shares(&options)?;
        if saved.is_some() && options.password.is_some() {
            return Err(invalid(
                "A saved Mac keeps its account. Use --password with a fresh installation.",
            ));
        }
        let user = match (saved, &options.user) {
            (Some(image), Some(user)) if *user != image.user => {
                return Err(invalid("A saved Mac keeps its original account."));
            }
            (Some(image), _) => image.user.clone(),
            (None, Some(user)) => user.clone(),
            (None, None) => seed::user_from(&std::env::var("USER").unwrap_or_default()),
        };
        seed::check_user(&user)?;
        let mut recovered_model = None;
        let saved_requirements = match saved {
            None => None,
            Some(image) => Some(match (image.mac_requirements, options.ipsw.as_deref()) {
                (Some(requirements), None) => requirements,
                (Some(_), Some(_)) => {
                    return Err(invalid(
                        "This saved Mac already records its hardware requirements. Omit --ipsw.",
                    ));
                }
                (None, Some(ipsw)) => {
                    let path = ipsw.canonicalize().at("open", ipsw)?;
                    let (requirements, model) = engine::mac_restore_configuration(&path)?;
                    recovered_model = Some(model);
                    requirements
                }
                (None, None) => {
                    return Err(Error::new(
                        ErrorCode::Image,
                        format!(
                            "The saved Mac \"{}\" predates recorded hardware requirements. Add --ipsw with the original restore image, or save its original installation again.",
                            image.name
                        ),
                    ));
                }
            }),
        };
        let cpus = options.cpus.unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |n| DEFAULT_CPUS.min(n.get() as u32))
                .max(saved_requirements.map_or(1, |r| r.cpus))
        });
        let memory = options
            .memory
            .unwrap_or(DEFAULT_MAC_MEMORY.max(saved_requirements.map_or(0, |r| r.memory)));
        let disk_size = options
            .disk
            .unwrap_or_else(|| saved.map_or(DEFAULT_MAC_DISK, |image| image.disk_size));
        if let (Some(image), Some(requirements)) = (saved, saved_requirements) {
            // An older image has its requirements from the restore image that was given.
            let known = SavedImage {
                mac_requirements: Some(requirements),
                ..image.clone()
            };
            self.minimum(&Source::Saved(known))
                .check(&image.name, cpus, memory, disk_size)?;
        }
        if saved.is_none() && options.ipsw.is_none() {
            // The newest restore image that is cached is what `images` shows for "macos", and what
            // an installation without --ipsw starts from: less is refused before anything is
            // downloaded. A newer one from Apple may need more, which the installation says.
            self.minimum(&Source::Macos)
                .check("macos", cpus, memory, disk_size)?;
        }
        engine::mac_validate_resources(cpus, memory)?;
        if disk_size == 0 || !disk_size.is_multiple_of(512) || disk_size > i64::MAX as u64 {
            return Err(invalid(
                "Disk capacity must be a positive number of whole 512-byte sectors.",
            ));
        }

        if let Some(password) = &options.password {
            if password.is_empty() || password.contains(['\n', '\r', '\0']) {
                return Err(invalid("Use a nonempty single-line password."));
            }
            engine::mac_validate_account(&user, password)?;
        }
        let mut staged = self.store.stage()?;
        let directory = &staged.directory;
        let address = mac_address()?;
        let requirements = if let (Some(image), Some(requirements)) = (saved, saved_requirements) {
            mac_storage::create_from_image(
                &self.store,
                image,
                directory,
                disk_size,
                recovered_model.as_deref(),
            )?;
            requirements
        } else {
            let (ipsw, version) = match options.ipsw {
                Some(path) => {
                    let path = path.canonicalize().at("open", &path)?;
                    let version = engine::mac_image_version(&path)?;
                    (path, version)
                }
                None => download::fetch_ipsw(&self.cache, &engine::mac_latest()?, &mut |received, total| {
                    progress(Progress::Downloading { received, total });
                })?,
            };
            if options.password.is_some() && version < 27 {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "This restore image needs interactive setup. Omit --password and use start --gui.",
                ));
            }
            let requirements = engine::mac_install(
                directory,
                disk_size,
                &ipsw,
                cpus,
                memory,
                &address,
                &mut |fraction| {
                    progress(Progress::Installing { fraction });
                },
            )?;
            if let Some(password) = &options.password {
                write_password(directory, password)?;
            }
            requirements
        };
        requirements.write(directory)?;
        mac_tools::write(directory, &user)?;
        let config = Config {
            version: MAC_CONFIG_VERSION,
            id: random_hex(16)?,
            os: GuestOs::Macos,
            name: String::new(),
            image: options.image,
            arch: crate::images::ARCH.to_string(),
            cpus,
            memory,
            disk: DiskConfig {
                file: mac_storage::DISK.into(),
                format: DiskFormat::Raw,
                size: disk_size,
            },
            mac_address: address,
            user,
            created: now(),
            snapshots: Vec::new(),
            automatic: None,
            nested: false,
            shares,
            install: None,
        };
        self.publish_machine(&mut staged, config, options.name.as_deref(), |_, _| Ok(()))
    }
}

/// Kept only until the first successful tools installation. The store's public config never
/// contains the password.
fn write_password(directory: &Path, password: &str) -> Result<()> {
    let path = directory.join(crate::process::PENDING_ACCOUNT);
    let data = serde_json::to_vec(password).expect("a string can be serialized");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(&data))
        .at("write", &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_third_running_mac_is_over_the_limit() {
        let names = |list: &[&str]| list.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert!(check_limit("c", &[]).is_ok());
        assert!(check_limit("c", &names(&["a"])).is_ok());
        let error = check_limit("c", &names(&["a", "b"])).unwrap_err();
        assert_eq!(error.code, ErrorCode::Limit);
        assert!(error.message.contains("a and b are running"));
    }

    #[test]
    fn an_unattended_setup_needs_a_host_that_can_do_one() {
        assert_eq!(
            check_provisioning(true, false).unwrap_err().code,
            ErrorCode::Unsupported
        );
        assert!(check_provisioning(true, true).is_ok());
        assert!(check_provisioning(false, false).is_ok());
    }
}
