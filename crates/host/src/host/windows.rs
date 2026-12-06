//! Creation of a Windows machine from Microsoft's disc, which is downloaded from Microsoft unless
//! the user gives one. The machine installs Windows on its first start, unattended
//! ([`crate::windows`]).

use super::{CreateOptions, DEFAULT_CPUS, DISK_FILE, GuestOs, Host, Machine, Progress, mac_address};
use crate::store::{Config, DiskConfig, DiskFormat, Install, WINDOWS_CONFIG_VERSION};
use crate::{
    Context, Error, ErrorCode, NAME, Result, download, engine, images, microsoft, now, random_hex, seed,
    windows,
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

pub(super) fn no_saved_images() -> Error {
    Error::new(
        ErrorCode::Unsupported,
        "Windows machines can't be made from images yet: a copy of an installed Windows needs Sysprep first.",
    )
}

impl Host {
    pub(super) fn create_windows(
        &self,
        options: CreateOptions,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Machine> {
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
        let invalid = |message: String| Error::new(ErrorCode::InvalidArgument, message);
        if options.nested || !options.scripts.is_empty() || options.ipsw.is_some() {
            return Err(invalid(
                "--nested, --script and --ipsw don't apply to Windows machines.".into(),
            ));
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
        if cpus == 0 {
            return Err(invalid("A machine needs at least one processor.".into()));
        }
        let memory = options.memory.unwrap_or(DEFAULT_WINDOWS_MEMORY);
        if memory < SMALLEST_WINDOWS_MEMORY {
            return Err(invalid("Windows needs at least 2 GiB of memory.".into()));
        }
        let disk = match options.disk.map(|disk| disk.checked_next_multiple_of(1 << 20)) {
            Some(None) => return Err(invalid("The disk is too large.".into())),
            Some(Some(disk)) => disk,
            None => DEFAULT_WINDOWS_DISK,
        };
        if disk < SMALLEST_WINDOWS_DISK {
            return Err(invalid("Windows needs a disk of at least 32 GiB.".into()));
        }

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
}
