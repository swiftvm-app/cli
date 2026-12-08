//! Restore images and the platform state that identifies a virtual Mac across boots.

use objc2::runtime::AnyClass;
use objc2_foundation::NSProgress;

use super::*;
use crate::mac_storage::MacRequirements;

use crate::mac_storage::{AUX as AUXILIARY, DISK, MODEL as HARDWARE};
const IDENTIFIER: &str = "machine-identifier.bin";

/// The display's size in pixels and its density, as the guest is given them.
const DISPLAY: (isize, isize, isize) = (1920, 1200, 144);

/// How many pixels of the display make one of the guest's points, which is the unit that a look
/// counts in and a click is placed in. It is what the guest does with this density, and is only
/// what is said until the guest's own agent says how large its display is in points: the machine's
/// process counts by that when it has it.
pub(crate) const DISPLAY_SCALE: f64 = 2.0;

pub(crate) fn mac_supported() -> bool {
    // Safety: class query, available on all supported hosts.
    unsafe { VZVirtualMachine::isSupported() }
}

pub(crate) fn mac_validate_resources(cpus: u32, memory: u64) -> Result<()> {
    // Safety: these class methods report the framework limits for this host.
    let (min_cpus, max_cpus, min_memory, max_memory) = unsafe {
        (
            VZVirtualMachineConfiguration::minimumAllowedCPUCount(),
            VZVirtualMachineConfiguration::maximumAllowedCPUCount(),
            VZVirtualMachineConfiguration::minimumAllowedMemorySize(),
            VZVirtualMachineConfiguration::maximumAllowedMemorySize(),
        )
    };
    if !(min_cpus..=max_cpus).contains(&(cpus as usize))
        || !(min_memory..=max_memory).contains(&memory)
        || !memory.is_multiple_of(1 << 20)
    {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            format!(
                "This Mac supports {min_cpus} to {max_cpus} CPUs and {} to {} MiB of memory in whole MiB.",
                min_memory.div_ceil(1 << 20),
                max_memory >> 20
            ),
        ));
    }
    Ok(())
}

pub(crate) fn mac_provisioning() -> bool {
    AnyClass::get(c"VZMacGuestProvisioningOptions").is_some()
}

pub(super) fn start_options(
    user: &str,
    password: &str,
) -> Result<Retained<VZMacOSVirtualMachineStartOptions>> {
    let class = AnyClass::get(c"VZMacGuestProvisioningOptions").ok_or_else(|| {
        Error::new(
            ErrorCode::Unsupported,
            "Automatic macOS account setup requires macOS 27 or later on the host.",
        )
    })?;
    // Safety: these calls are the macOS 27 provisioning API. Dynamic lookup keeps older hosts usable.
    unsafe {
        let account: Retained<NSObject> = msg_send![class, new];
        let name = NSString::from_str(user);
        let (): () = msg_send![&*account, setFullName: &*name];
        let (): () = msg_send![&*account, setUsername: &*name];
        let (): () = msg_send![&*account, setPassword: &*NSString::from_str(password)];
        let (): () = msg_send![&*account, setEnablesRemoteLogin: true];
        let options = VZMacOSVirtualMachineStartOptions::new();
        let valid: std::result::Result<(), Retained<NSError>> =
            msg_send![&*options, setGuestProvisioningOptions: &*account, error: _];
        valid.map_err(|e| Error::new(ErrorCode::InvalidArgument, e.localizedDescription().to_string()))?;
        Ok(options)
    }
}

pub(crate) fn mac_validate_account(user: &str, password: &str) -> Result<()> {
    start_options(user, password).map(drop)
}

/// Copy the requested metadata to Rust-owned values before the framework's callback returns.
fn image_metadata<T: Send + 'static>(
    ipsw: Option<&Path>,
    read: impl Fn(&VZMacOSRestoreImage) -> Result<T> + Send + Sync + 'static,
) -> Result<T> {
    if !mac_supported() {
        return Err(super::super::unsupported_mac());
    }
    let (send, receive) = mpsc::channel();
    // Safety: the image and error belong to this callback; a local path is always a file URL.
    unsafe {
        let handler = RcBlock::new(move |image: *mut VZMacOSRestoreImage, error: *mut NSError| {
            let result = outcome(error).and_then(|()| {
                image
                    .as_ref()
                    .ok_or_else(|| failed("Apple returned no macOS restore image."))
                    .and_then(&read)
            });
            _ = send.send(result);
        });
        match ipsw {
            Some(path) => VZMacOSRestoreImage::loadFileURL_completionHandler(&file_url(path), &handler),
            None => VZMacOSRestoreImage::fetchLatestSupportedWithCompletionHandler(&handler),
        }
    }
    receive
        .recv()
        .map_err(|_| failed("Apple did not return the macOS restore image details."))?
}

pub(crate) fn mac_latest() -> Result<String> {
    image_metadata(None, |image| {
        // Safety: a fetched restore image has a download URL.
        unsafe { image.URL().absoluteString() }
            .map(|url| url.to_string())
            .ok_or_else(|| failed("Apple returned a restore image without a download URL."))
    })
}

pub(crate) fn mac_image_version(ipsw: &Path) -> Result<u32> {
    image_metadata(Some(ipsw), |image| {
        // Safety: this reads the version of the image returned by the framework.
        u32::try_from(unsafe { image.operatingSystemVersion() }.majorVersion)
            .map_err(|_| failed("The restore image has an invalid macOS version."))
    })
}

pub(crate) fn mac_new_identifier(directory: &Path) -> Result<()> {
    let path = directory.join(IDENTIFIER);
    // Safety: a freshly generated identifier can be retained as this opaque data representation.
    let bytes = unsafe { VZMacMachineIdentifier::new().dataRepresentation().to_vec() };
    std::fs::write(&path, bytes).at("write", &path)
}

fn read_data(directory: &Path, name: &str) -> Result<Retained<NSData>> {
    let path = directory.join(name);
    Ok(NSData::with_bytes(&std::fs::read(&path).at("read", &path)?))
}

pub(super) fn configuration(
    directory: &Path,
    cpus: u32,
    memory: u64,
    address: &str,
) -> Result<Retained<VZVirtualMachineConfiguration>> {
    if !mac_supported() {
        return Err(super::super::unsupported_mac());
    }
    // Safety: all setters precede VM construction. Platform identity and firmware belong to this VM.
    unsafe {
        let model = VZMacHardwareModel::initWithDataRepresentation(
            VZMacHardwareModel::alloc(),
            &*read_data(directory, HARDWARE)?,
        )
        .ok_or_else(|| failed("The machine's saved Mac hardware model is invalid."))?;
        if !model.isSupported() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "This Mac does not support the machine's saved hardware model.",
            ));
        }
        let id = VZMacMachineIdentifier::initWithDataRepresentation(
            VZMacMachineIdentifier::alloc(),
            &*read_data(directory, IDENTIFIER)?,
        )
        .ok_or_else(|| failed("The machine's saved Mac identifier is invalid."))?;
        let path = directory.join(AUXILIARY);
        std::fs::metadata(&path).at("read", &path)?;
        let auxiliary = VZMacAuxiliaryStorage::initWithURL(VZMacAuxiliaryStorage::alloc(), &file_url(&path));
        let platform = VZMacPlatformConfiguration::new();
        platform.setHardwareModel(&model);
        platform.setMachineIdentifier(&id);
        platform.setAuxiliaryStorage(Some(&auxiliary));
        let config = VZVirtualMachineConfiguration::new();
        config.setPlatform(&platform);
        config.setBootLoader(Some(&VZMacOSBootLoader::new()));
        config.setCPUCount(cpus as usize);
        config.setMemorySize(memory);
        set_network(&config, address)?;
        let graphics = VZMacGraphicsDeviceConfiguration::new();
        let display = VZMacGraphicsDisplayConfiguration::initWithWidthInPixels_heightInPixels_pixelsPerInch(
            VZMacGraphicsDisplayConfiguration::alloc(),
            DISPLAY.0,
            DISPLAY.1,
            DISPLAY.2,
        );
        graphics.setDisplays(&NSArray::from_retained_slice(&[display]));
        config.setGraphicsDevices(&NSArray::from_retained_slice(&[Retained::into_super(graphics)]));
        config.setKeyboards(&NSArray::from_retained_slice(&[Retained::into_super(
            VZUSBKeyboardConfiguration::new(),
        )]));
        config.setPointingDevices(&NSArray::from_retained_slice(&[Retained::into_super(
            VZUSBScreenCoordinatePointingDeviceConfiguration::new(),
        )]));
        Ok(config)
    }
}

pub(crate) fn mac_restore_configuration(ipsw: &Path) -> Result<(MacRequirements, Vec<u8>)> {
    // Safety: requirements and hardware model live through the image callback.
    let (min_cpus, min_memory, model) = image_metadata(Some(ipsw), |image| unsafe {
        let requirements = image.mostFeaturefulSupportedConfiguration().ok_or_else(|| {
            Error::new(
                ErrorCode::Unsupported,
                "This macOS restore image does not support this Mac.",
            )
        })?;
        Ok((
            requirements.minimumSupportedCPUCount(),
            requirements.minimumSupportedMemorySize(),
            requirements.hardwareModel().dataRepresentation().to_vec(),
        ))
    })?;
    let requirements = MacRequirements {
        cpus: u32::try_from(min_cpus).map_err(|_| failed("The restore image requires too many CPUs."))?,
        memory: min_memory,
    };
    Ok((requirements, model))
}

pub(crate) fn mac_install(
    directory: &Path,
    disk_size: u64,
    ipsw: &Path,
    cpus: u32,
    memory: u64,
    address: &str,
    progress: &mut dyn FnMut(f64),
) -> Result<MacRequirements> {
    let (requirements, model) = mac_restore_configuration(ipsw)?;
    requirements.check(cpus, memory)?;
    let disk = directory.join(DISK);
    std::fs::File::create_new(&disk)
        .and_then(|file| file.set_len(disk_size))
        .at("create", &disk)?;
    let path = directory.join(HARDWARE);
    std::fs::write(&path, &model).at("write", &path)?;
    mac_new_identifier(directory)?;
    // Safety: this model was returned by Apple for this installation. No existing firmware is overwritten.
    unsafe {
        let model = VZMacHardwareModel::initWithDataRepresentation(
            VZMacHardwareModel::alloc(),
            &NSData::with_bytes(&model),
        )
        .ok_or_else(|| failed("Could not load the Mac hardware model for installation."))?;
        VZMacAuxiliaryStorage::initCreatingStorageAtURL_hardwareModel_options_error(
            VZMacAuxiliaryStorage::alloc(),
            &file_url(&directory.join(AUXILIARY)),
            &model,
            VZMacAuxiliaryStorageInitializationOptions::empty(),
        )
        .map_err(said)?;
    }

    let auxiliary = directory.join(AUXILIARY);
    let queue = DispatchQueue::new("install-macos", DispatchQueueAttr::SERIAL);
    let vm_queue = queue.clone();
    let (directory, ipsw, address) = (directory.to_owned(), ipsw.to_owned(), address.to_owned());
    let (report, reported) = mpsc::channel::<Retained<NSProgress>>();
    let (done, finished) = mpsc::channel();
    queue.exec_async(move || {
        // Safety: installation begins on the VM's queue, on a stopped and validated machine.
        let start = || unsafe {
            let config = configuration(&directory, cpus, memory, &address)?;
            set_disks(&config, &DiskAttachment::File(disk), None)?;
            config.validateWithError().map_err(said)?;
            let machine =
                VZVirtualMachine::initWithConfiguration_queue(VZVirtualMachine::alloc(), &config, &vm_queue);
            let installer = VZMacOSInstaller::initWithVirtualMachine_restoreImageURL(
                VZMacOSInstaller::alloc(),
                &machine,
                &file_url(&ipsw),
            );
            let keep = std::cell::RefCell::new(Some(installer.clone()));
            let complete = done.clone();
            let handler = RcBlock::new(move |error: *mut NSError| {
                // The installer retains the VM throughout the restore.
                drop(keep.take());
                _ = complete.send(outcome(error));
            });
            installer.installWithCompletionHandler(&handler);
            _ = report.send(installer.progress());
            Ok::<_, Error>(())
        };
        if let Err(e) = start() {
            _ = done.send(Err(e));
        }
    });
    if let Ok(status) = reported.recv() {
        loop {
            progress(status.fractionCompleted());
            match finished.recv_timeout(Duration::from_secs(1)) {
                Ok(result) => {
                    result?;
                    // The restore service can still hold firmware open after the completion
                    // callback. A machine published now must be ready for an immediate start.
                    let _released = crate::lock::Lock::take_within(&auxiliary, Duration::from_secs(30))
                        .at("wait for the installer to release", &auxiliary)?
                        .ok_or_else(|| {
                            failed("The macOS installer did not release the machine's firmware.")
                        })?;
                    progress(1.0);
                    return Ok(requirements);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
        }
    }
    finished
        .recv()
        .map_err(|_| failed("The macOS installer stopped without reporting its result."))??;
    Ok(requirements)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_identifiers_survive_a_round_trip_and_clones_get_a_new_one() {
        let directory = std::env::temp_dir().join(format!("mac-id-{}", crate::random_hex(8).unwrap()));
        std::fs::create_dir(&directory).unwrap();
        mac_new_identifier(&directory).unwrap();
        let first = read_data(&directory, IDENTIFIER).unwrap();
        // Safety: input is the framework's own serialized data.
        let loaded = unsafe {
            VZMacMachineIdentifier::initWithDataRepresentation(VZMacMachineIdentifier::alloc(), &first)
                .unwrap()
                .dataRepresentation()
        };
        assert_eq!(loaded, first);
        mac_new_identifier(&directory).unwrap();
        assert_ne!(read_data(&directory, IDENTIFIER).unwrap(), first);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn first_boot_credentials_are_validated_before_restore() {
        if mac_provisioning() {
            mac_validate_account("developer", "FirstBoot9xyz").unwrap();
            assert_eq!(
                mac_validate_account("", "").unwrap_err().code,
                ErrorCode::InvalidArgument
            );
        } else {
            assert_eq!(
                mac_validate_account("developer", "FirstBoot9xyz")
                    .unwrap_err()
                    .code,
                ErrorCode::Unsupported
            );
        }
    }
}
