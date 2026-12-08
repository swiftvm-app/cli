//! Creation of a Windows machine from Microsoft's disc, which is downloaded from Microsoft unless
//! the user gives one. The machine installs Windows on its first start, unattended
//! ([`crate::windows`]).

use super::{
    CreateOptions, DEFAULT_CPUS, DISK_FILE, GuestOs, Host, Machine, Minimum, Progress, SavedImage, Source,
    mac_address,
};
use crate::images::ARCH;
use crate::store::{Config, DiskConfig, DiskFormat, Install, WINDOWS_CONFIG_VERSION};
use crate::{
    Context, Error, ErrorCode, NAME, Result, download, engine, images, layers, microsoft, now, random_hex,
    saved, seed, windows,
};

const DEFAULT_WINDOWS_MEMORY: u64 = 8 << 30;
const SMALLEST_WINDOWS_MEMORY: u64 = 2 << 30;
const DEFAULT_WINDOWS_DISK: u64 = 64 << 30;
const SMALLEST_WINDOWS_DISK: u64 = 32 << 30;

/// Where Windows is installed from.
enum Disc {
    /// The user's file.
    Given(std::path::PathBuf),
    /// Microsoft's download, which goes in the cache.
    Microsoft(microsoft::Release),
}

/// The least that a Windows machine has: what its setup needs, as the library enforces it.
pub(super) fn minimum() -> Minimum {
    Minimum {
        cpus: Some(1),
        memory: Some(SMALLEST_WINDOWS_MEMORY),
        disk: Some(SMALLEST_WINDOWS_DISK),
    }
}

/// Fails unless this build and this computer can run Windows machines.
fn check_host() -> Result<()> {
    if crate::WINDOWS_AGENT.is_empty() {
        return Err(Error::new(
            ErrorCode::Unsupported,
            format!(
                "This build of {NAME} has no agent for Windows guests: it was built without zig, which builds it."
            ),
        ));
    }
    if !engine::windows_supported() {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Windows machines need a Mac with Apple silicon, or Linux.",
        ));
    }
    Ok(())
}

impl Host {
    pub(super) fn create_windows(
        &self,
        options: CreateOptions,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Machine> {
        check_host()?;
        let invalid = |message: String| Error::new(ErrorCode::InvalidArgument, message);
        if options.nested || !options.scripts.is_empty() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "--nested and --script need a Linux guest. A Windows machine can't run either.",
            ));
        }
        if options.ipsw.is_some() {
            return Err(invalid("--ipsw applies only to create macos.".into()));
        }
        let shares = super::create_shares(&options)?;
        // Microsoft's disc: the one given, or Microsoft's own download in the language asked for.
        let given = match (&options.iso, &options.language) {
            (Some(_), Some(_)) => {
                return Err(invalid(
                    "--language picks the Windows that is downloaded, and doesn't apply with --iso.".into(),
                ));
            }
            (Some(iso), None) => {
                let iso = iso.canonicalize().at("open", iso)?;
                if !iso.is_file() {
                    return Err(invalid(format!("{} isn't a file.", iso.display())));
                }
                windows::check_iso(&iso)?;
                Some(iso)
            }
            (None, language) => {
                if let Some(language) = language {
                    microsoft::language_name(language)?;
                }
                None
            }
        };

        let user = match &options.user {
            Some(user) => user.clone(),
            None => seed::user_from(&std::env::var("USER").unwrap_or_default()),
        };
        seed::check_user(&user)?;
        windows::check_user(&user)?;
        // Without one, nobody signs in with a password: the agent and ssh need none.
        let password = match options.password {
            Some(password) if password.is_empty() || password.contains(['\n', '\r', '\0']) => {
                return Err(invalid("Use a nonempty single-line password.".into()));
            }
            Some(password) => password,
            None => random_hex(16)?,
        };
        let edition = options
            .edition
            .clone()
            .unwrap_or_else(|| windows::DEFAULT_EDITION.to_string());
        if edition.trim().is_empty() || edition.len() > 100 || edition.contains(['\n', '\r', '\0']) {
            return Err(invalid(format!("\"{edition}\" can't be the name of an edition.")));
        }

        let cpus = options.cpus.unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(1, |count| DEFAULT_CPUS.min(count.get() as u32))
        });
        let memory = options.memory.unwrap_or(DEFAULT_WINDOWS_MEMORY);
        let disk = match options.disk.map(|disk| disk.checked_next_multiple_of(1 << 20)) {
            Some(None) => return Err(invalid("The disk is too large.".into())),
            Some(Some(disk)) => disk,
            None => DEFAULT_WINDOWS_DISK,
        };
        minimum().check("windows", cpus, memory, disk)?;

        // Asked first: Microsoft is the likeliest to refuse, and answers at once.
        let disc = match given {
            Some(iso) => Disc::Given(iso),
            None => Disc::Microsoft(microsoft::latest(options.language.as_deref())?),
        };
        engine::prepare(GuestOs::Windows, &self.cache, &mut |received, total| {
            progress(Progress::DownloadingEngine { received, total })
        })?;
        let mut downloading = |received, total| progress(Progress::Downloading { received, total });
        let drivers = download::fetch_file(&self.cache, &windows::DRIVERS, &mut downloading)?;
        let openssh = download::fetch_file(&self.cache, &windows::OPENSSH, &mut downloading)?;
        let openssh = std::fs::read(&openssh).at("read", &openssh)?;
        let iso = match disc {
            Disc::Given(iso) => iso,
            Disc::Microsoft(release) => {
                let iso = download::fetch_file(&self.cache, &release.wanted(), &mut downloading)?;
                windows::check_iso(&iso)?;
                iso
            }
        };
        let language = windows::iso_language(&iso)?;

        let mut staged = self.store.stage()?;
        // Empty: Windows' setup partitions it.
        let layer = staged.directory.join(DISK_FILE);
        disk::Layer::create(&layer, disk, None).at("create", &layer)?;
        let config = Config {
            version: WINDOWS_CONFIG_VERSION,
            os: GuestOs::Windows,
            id: random_hex(16)?,
            name: String::new(),
            image: options.image.clone(),
            arch: images::ARCH.to_string(),
            cpus,
            memory,
            disk: DiskConfig {
                file: DISK_FILE.to_string(),
                format: DiskFormat::Layer,
                size: disk,
            },
            mac_address: mac_address()?,
            user,
            created: now(),
            snapshots: Vec::new(),
            automatic: None,
            nested: false,
            shares,
            install: Some(Install { iso, drivers }),
        };
        self.publish_machine(
            &mut staged,
            config,
            options.name.as_deref(),
            |config, directory| {
                windows::Seed {
                    computer_name: &windows::computer_name(&config.name),
                    user: &config.user,
                    password: &password,
                    edition: &edition,
                    language: &language,
                    agent: crate::WINDOWS_AGENT,
                    openssh: &openssh,
                }
                .write(&directory.join(crate::process::SEED_FILE))
            },
        )
    }

    /// Creates a machine from an image that a Windows machine was saved as. It is the same
    /// installed Windows, with the same account, which starts as another computer: the disc that
    /// the machine starts with names it, and the agent renames the computer and gives it a new
    /// machine GUID when it first runs there ([`windows::Identity`]).
    pub(super) fn create_windows_saved(
        &self,
        options: CreateOptions,
        image: &SavedImage,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Machine> {
        check_host()?;
        let invalid = |message: String| Error::new(ErrorCode::InvalidArgument, message);
        if options.nested || !options.scripts.is_empty() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "--nested and --script need a Linux guest. A Windows machine can't run either.",
            ));
        }
        if options.iso.is_some() || options.edition.is_some() || options.language.is_some() {
            return Err(invalid(
                "--iso, --edition and --language apply only to create windows.".into(),
            ));
        }
        if options.ipsw.is_some() {
            return Err(invalid("--ipsw applies only to create macos.".into()));
        }
        if options.password.is_some() {
            return Err(invalid(format!(
                "Machines made from \"{}\" keep its account's password. --password sets one for a new installation.",
                image.name
            )));
        }
        if options.user.as_ref().is_some_and(|user| *user != image.user) {
            return Err(invalid(format!(
                "Machines made from \"{}\" have its account, \"{}\".",
                image.name, image.user
            )));
        }
        if image.arch != ARCH {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!(
                    "\"{}\" was made for {} processors, and this computer's is {ARCH}.",
                    image.name, image.arch
                ),
            ));
        }
        // The note may come from another computer: what it says is checked.
        seed::check_user(&image.user)?;
        windows::check_user(&image.user)?;
        let shares = super::create_shares(&options)?;
        let cpus = options.cpus.unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(1, |count| DEFAULT_CPUS.min(count.get() as u32))
        });
        let memory = options.memory.unwrap_or(DEFAULT_WINDOWS_MEMORY);
        let disk = match options.disk.map(|disk| disk.checked_next_multiple_of(1 << 20)) {
            Some(None) => return Err(invalid("The disk is too large.".into())),
            Some(Some(disk)) => disk,
            None => image.disk_size,
        };
        self.minimum(&Source::Saved(image.clone()))
            .check(&image.name, cpus, memory, disk)?;
        engine::prepare(GuestOs::Windows, &self.cache, &mut |received, total| {
            progress(Progress::DownloadingEngine { received, total })
        })?;

        let parent = image.hash()?;
        let parent_path = layers::path(&self.store, &parent);
        let mut staged = self.store.stage()?;
        let layer = staged.directory.join(DISK_FILE);
        disk::Layer::create(&layer, disk, Some(parent)).at("create", &layer)?;
        // An image deleted in the meantime took its layer and its variables along. With the
        // store's lock held, a sweep has either removed them, or sees the new disk.
        {
            let _changing = self.store.lock()?;
            if !parent_path.is_file() || saved::find(&self.store, &image.name)?.as_ref() != Some(image) {
                return Err(Error::new(
                    ErrorCode::NotFound,
                    format!("The image \"{}\" was deleted in the meantime.", image.name),
                ));
            }
            let variables = saved::variables(&self.store, &image.name);
            let copy = staged.directory.join(saved::VARIABLES);
            std::fs::copy(&variables, &copy).map_err(|error| {
                Error::new(
                    ErrorCode::Image,
                    format!(
                        "The image \"{}\" has no firmware variables to start with: {}: {error}.",
                        image.name,
                        variables.display()
                    ),
                )
            })?;
        }
        let config = Config {
            version: WINDOWS_CONFIG_VERSION,
            os: GuestOs::Windows,
            id: random_hex(16)?,
            name: String::new(),
            image: image.name.clone(),
            arch: ARCH.to_string(),
            cpus,
            memory,
            disk: DiskConfig {
                file: DISK_FILE.to_string(),
                format: DiskFormat::Layer,
                size: disk,
            },
            mac_address: mac_address()?,
            user: image.user.clone(),
            created: now(),
            snapshots: Vec::new(),
            automatic: None,
            nested: false,
            shares,
            install: None,
        };
        self.publish_machine(
            &mut staged,
            config,
            options.name.as_deref(),
            |config, directory| {
                windows::Identity {
                    instance: &config.id,
                    computer_name: &windows::computer_name(&config.name),
                }
                .write(&directory.join(crate::process::SEED_FILE))
            },
        )
    }
}
