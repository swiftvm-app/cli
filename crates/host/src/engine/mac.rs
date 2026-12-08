//! Machines on Apple's Virtualization framework.
//!
//! A machine lives on a dispatch queue of its own: the framework wants every call to it made
//! there, and reports back there. A native guest window lives on the process main thread.

#[cfg(target_arch = "aarch64")]
mod desk;
#[cfg(target_arch = "aarch64")]
pub(super) mod guest;
#[cfg(target_arch = "aarch64")]
mod window;

use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, Message, define_class, msg_send};
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSError, NSFileHandle, NSObject, NSObjectProtocol, NSString, NSURL,
};
use objc2_virtualization::*;

use super::{DiskAttachment, Engine, SHARES_TAG, Spec, Stopped};
use crate::store::{GuestOs, Share};
use crate::{Context, Error, ErrorCode, Result};

/// How long the framework gets to start a machine, or to cut its power.
const LIMIT: Duration = Duration::from_secs(60);
/// How long it gets to connect to a port in the guest. It says nothing when nothing listens
/// there, so this is how long that takes to tell.
const CONNECT_LIMIT: Duration = Duration::from_secs(5);
/// How long the framework waits for the server of the machine's disk to answer a request.
const DISK_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) struct Machine(Arc<Inner>);

struct Inner {
    os: GuestOs,
    #[cfg(target_arch = "aarch64")]
    gui: bool,
    #[cfg(target_arch = "aarch64")]
    provisioning: Option<(String, String)>,
    queue: DispatchRetained<DispatchQueue>,
    machine: Retained<VZVirtualMachine>,
    /// The machine only points to it, so it is kept here.
    _delegate: Retained<Delegate>,
}

// Safety: the machine is only ever used on its queue, which is what the framework asks for
// rather than one thread. The delegate holds a function that can be called from any thread.
unsafe impl Send for Inner {}
unsafe impl Sync for Inner {}

define_class!(
    // Safety: NSObject asks nothing of its subclasses, and this one has no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Stopped]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl VZVirtualMachineDelegate for Delegate {
        #[unsafe(method(guestDidStopVirtualMachine:))]
        fn guest_did_stop(&self, _machine: &VZVirtualMachine) {
            (self.ivars())(None);
        }

        #[unsafe(method(virtualMachine:didStopWithError:))]
        fn did_stop_with_error(&self, _machine: &VZVirtualMachine, error: &NSError) {
            (self.ivars())(Some(error.localizedDescription().to_string()));
        }
    }
);

fn failed(what: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Engine, what.to_string())
}

/// `VZErrorVirtualMachineLimitExceeded` of `VZErrorDomain`: too many machines are running.
const LIMIT_EXCEEDED: isize = 6;

/// The error that an error of the framework says it was caused by, if it says.
fn underlying(error: &NSError) -> Option<Retained<NSError>> {
    // Safety: the key is a constant of Foundation.
    let key = unsafe { objc2_foundation::NSUnderlyingErrorKey };
    error.userInfo().objectForKey(key)?.downcast::<NSError>().ok()
}

/// Whether the framework refused because too many machines run, in `error` or in what it says
/// caused it: the installer reports that as a failure to start, with the limit under it.
fn is_limit(error: &NSError) -> bool {
    let mut next = Some(error.retain());
    for _ in 0..4 {
        let Some(error) = next else {
            return false;
        };
        if error.code() == LIMIT_EXCEEDED && error.domain().to_string() == "VZErrorDomain" {
            return true;
        }
        next = underlying(&error);
    }
    false
}

/// What the framework's error says, as an error of ours: the framework's refusal to run another
/// machine than it allows is a `limit`, which a retry gets past once one has stopped.
fn engine_error(error: &NSError) -> Error {
    if is_limit(error) {
        let cause = underlying(error).map_or_else(
            || error.localizedDescription(),
            |cause| cause.localizedDescription(),
        );
        return Error::new(
            ErrorCode::Limit,
            format!(
                "This Mac runs as many virtual machines as it allows already: {cause} Stop one, then try again."
            ),
        );
    }
    failed(error.localizedDescription())
}

fn said(error: Retained<NSError>) -> Error {
    engine_error(&error)
}

fn outcome(error: *mut NSError) -> Result<()> {
    // Safety: the framework passes nil or an error that lives for the length of the call.
    match unsafe { error.as_ref() } {
        None => Ok(()),
        Some(error) => Err(engine_error(error)),
    }
}

/// Whether this Mac lets machines run machines of their own.
pub(crate) fn nested_supported() -> bool {
    // Safety: a class method without arguments. Before macOS 15 the class doesn't answer it.
    unsafe {
        let class = <VZGenericPlatformConfiguration as objc2::ClassType>::class();
        let selector = objc2::sel!(isNestedVirtualizationSupported);
        let answers: bool = msg_send![class, respondsToSelector: selector];
        answers && VZGenericPlatformConfiguration::isNestedVirtualizationSupported()
    }
}

fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// What tells this machine from every other to its guest. Made once, and kept with the machine.
fn identifier(directory: &Path) -> Result<Retained<VZGenericMachineIdentifier>> {
    let path = directory.join("machine-identifier.bin");
    // Safety: plain calls with objects that live through them.
    unsafe {
        let kept = std::fs::read(&path).ok().and_then(|bytes| {
            VZGenericMachineIdentifier::initWithDataRepresentation(
                VZGenericMachineIdentifier::alloc(),
                &NSData::with_bytes(&bytes),
            )
        });
        if let Some(kept) = kept {
            return Ok(kept);
        }
        let new = VZGenericMachineIdentifier::new();
        std::fs::write(&path, new.dataRepresentation().to_vec()).at("write", &path)?;
        Ok(new)
    }
}

/// Where the guest's firmware keeps its settings, such as what to boot.
fn firmware_variables(directory: &Path) -> Result<Retained<VZEFIVariableStore>> {
    let path = directory.join("efi-vars.fd");
    // Safety: plain calls with objects that live through them.
    unsafe {
        if path.exists() {
            return Ok(VZEFIVariableStore::initWithURL(
                VZEFIVariableStore::alloc(),
                &file_url(&path),
            ));
        }
        VZEFIVariableStore::initCreatingVariableStoreAtURL_options_error(
            VZEFIVariableStore::alloc(),
            &file_url(&path),
            VZEFIVariableStoreInitializationOptions(0),
        )
        .map_err(said)
    }
}

/// The folders of `shares`, as the one device that holds them all serves them: each a folder of
/// its own, under its name.
fn directory_share(shares: &[Share]) -> Retained<VZDirectoryShare> {
    // Safety: plain calls with objects that live through them.
    unsafe {
        let names: Vec<Retained<NSString>> = shares
            .iter()
            .map(|share| NSString::from_str(&share.name))
            .collect();
        let folders: Vec<Retained<VZSharedDirectory>> = shares
            .iter()
            .map(|share| {
                VZSharedDirectory::initWithURL_readOnly(
                    VZSharedDirectory::alloc(),
                    &file_url(&share.path),
                    share.read_only,
                )
            })
            .collect();
        let names: Vec<&NSString> = names.iter().map(|name| &**name).collect();
        let directories = NSDictionary::from_retained_objects(&names, &folders);
        Retained::into_super(VZMultipleDirectoryShare::initWithDirectories(
            VZMultipleDirectoryShare::alloc(),
            &directories,
        ))
    }
}

fn block_device(attachment: &DiskAttachment) -> Result<Retained<VZStorageDeviceConfiguration>> {
    // Safety: each attachment is initialized from a file or a validated NBD URL.
    unsafe {
        let disk: Retained<VZStorageDeviceAttachment> = match attachment {
            DiskAttachment::File(path) => Retained::into_super(
                VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_cachingMode_synchronizationMode_error(
                    VZDiskImageStorageDeviceAttachment::alloc(),
                    &file_url(path),
                    false,
                    VZDiskImageCachingMode::Automatic,
                    VZDiskImageSynchronizationMode::Full,
                )
                .map_err(said)?,
            ),
            DiskAttachment::Network(address) => {
                let url = NSURL::URLWithString(&NSString::from_str(address))
                    .ok_or_else(|| failed("The address of the machine's disk isn't a URL."))?;
                Retained::into_super(
                    VZNetworkBlockDeviceStorageDeviceAttachment::initWithURL_timeout_forcedReadOnly_synchronizationMode_error(
                        VZNetworkBlockDeviceStorageDeviceAttachment::alloc(),
                        &url,
                        DISK_TIMEOUT.as_secs_f64(),
                        false,
                        VZDiskSynchronizationMode::Full,
                    )
                    .map_err(said)?,
                )
            }
            DiskAttachment::VhostUser(_) => {
                return Err(failed("The framework can't take a disk from a vhost-user device."));
            }
        };
        Ok(Retained::into_super(
            VZVirtioBlockDeviceConfiguration::initWithAttachment(
                VZVirtioBlockDeviceConfiguration::alloc(),
                &disk,
            ),
        ))
    }
}

fn set_network(configuration: &VZVirtualMachineConfiguration, mac_address: &str) -> Result<()> {
    // Safety: setters are called before the configuration is used by any virtual machine.
    unsafe {
        let address = VZMACAddress::initWithString(VZMACAddress::alloc(), &NSString::from_str(mac_address))
            .ok_or_else(|| {
            failed(format_args!(
                "\"{}\" isn't the address of a network card.",
                mac_address
            ))
        })?;
        let network = VZVirtioNetworkDeviceConfiguration::new();
        network.setMACAddress(&address);
        network.setAttachment(Some(&VZNATNetworkDeviceAttachment::new()));
        configuration.setNetworkDevices(&NSArray::from_retained_slice(&[Retained::into_super(network)]));

        Ok(())
    }
}

fn set_disks(
    configuration: &VZVirtualMachineConfiguration,
    disk: &DiskAttachment,
    seed: Option<&Path>,
) -> Result<()> {
    // Safety: storage devices are configured before boot, and retain their attachments.
    unsafe {
        let mut disks = vec![block_device(disk)?];
        if let Some(seed) = seed {
            let seed = VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_error(
                VZDiskImageStorageDeviceAttachment::alloc(),
                &file_url(seed),
                true,
            )
            .map_err(said)?;
            disks.push(Retained::into_super(
                VZVirtioBlockDeviceConfiguration::initWithAttachment(
                    VZVirtioBlockDeviceConfiguration::alloc(),
                    &seed,
                ),
            ));
        }
        configuration.setStorageDevices(&NSArray::from_retained_slice(&disks));

        Ok(())
    }
}

/// What the guest's folder-sharing device is tagged: for a Linux guest the tag that its agent
/// mounts, and for a macOS guest the one that macOS mounts by itself, at
/// `/Volumes/My Shared Files`, without the agent.
fn shares_tag(os: GuestOs) -> Retained<NSString> {
    match os {
        // Safety: a class property with no arguments.
        GuestOs::Macos => unsafe { VZVirtioFileSystemDeviceConfiguration::macOSGuestAutomountTag() },
        _ => NSString::from_str(SHARES_TAG),
    }
}

fn set_guest_devices(configuration: &VZVirtualMachineConfiguration, os: GuestOs, shares: &[Share]) {
    // Safety: configuration and shares are valid throughout these calls.
    unsafe {
        // What the host reaches programs in the guest through, with no network between them.
        configuration.setSocketDevices(&NSArray::from_retained_slice(&[Retained::into_super(
            VZVirtioSocketDeviceConfiguration::new(),
        )]));

        // Always there, also without shares, so that folders can be shared while the machine
        // runs: devices can't be added then.
        let sharing = VZVirtioFileSystemDeviceConfiguration::initWithTag(
            VZVirtioFileSystemDeviceConfiguration::alloc(),
            &shares_tag(os),
        );
        sharing.setShare(Some(&directory_share(shares)));
        configuration
            .setDirectorySharingDevices(&NSArray::from_retained_slice(&[Retained::into_super(sharing)]));
    }
}

fn configuration(spec: Spec) -> Result<Retained<VZVirtualMachineConfiguration>> {
    // Safety: setters on objects that nothing else holds yet, with arguments that live through
    // the calls.
    unsafe {
        let configuration = VZVirtualMachineConfiguration::new();
        configuration.setCPUCount((spec.cpus as usize).clamp(
            VZVirtualMachineConfiguration::minimumAllowedCPUCount(),
            VZVirtualMachineConfiguration::maximumAllowedCPUCount(),
        ));
        // Whole mebibytes, which is what the framework takes.
        let memory = spec.memory.clamp(
            VZVirtualMachineConfiguration::minimumAllowedMemorySize(),
            VZVirtualMachineConfiguration::maximumAllowedMemorySize(),
        );
        configuration.setMemorySize(memory >> 20 << 20);

        let platform = VZGenericPlatformConfiguration::new();
        let identifier = identifier(&spec.directory)?;
        platform.setMachineIdentifier(&identifier);
        if spec.nested {
            if !nested_supported() {
                return Err(super::no_nesting());
            }
            platform.setNestedVirtualizationEnabled(true);
        }
        configuration.setPlatform(&platform);
        let loader = VZEFIBootLoader::new();
        let variables = firmware_variables(&spec.directory)?;
        loader.setVariableStore(Some(&variables));
        configuration.setBootLoader(Some(&loader));

        set_disks(&configuration, &spec.disk, spec.seed.as_deref())?;

        // The guest's serial port, `hvc0` in Linux. The handles close their descriptors when the
        // machine lets go of them.
        let handle = |descriptor: std::os::fd::OwnedFd| {
            NSFileHandle::initWithFileDescriptor_closeOnDealloc(
                NSFileHandle::alloc(),
                descriptor.into_raw_fd(),
                true,
            )
        };
        let console = VZVirtioConsoleDeviceSerialPortConfiguration::new();
        console.setAttachment(Some(
            &VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
                VZFileHandleSerialPortAttachment::alloc(),
                Some(&handle(spec.console.input)),
                Some(&handle(spec.console.output)),
            ),
        ));
        configuration.setSerialPorts(&NSArray::from_retained_slice(&[Retained::into_super(console)]));

        set_network(&configuration, &spec.mac_address)?;

        configuration.setEntropyDevices(&NSArray::from_retained_slice(&[Retained::into_super(
            VZVirtioEntropyDeviceConfiguration::new(),
        )]));
        set_guest_devices(&configuration, GuestOs::Linux, &spec.shares);

        configuration.validateWithError().map_err(said)?;
        Ok(configuration)
    }
}

impl Machine {
    pub fn new(spec: Spec, stopped: Stopped) -> Result<Self> {
        let os = spec.os;
        #[cfg(target_arch = "aarch64")]
        let (gui, provisioning) = (spec.gui, spec.provisioning.clone());
        let configuration = match spec.os {
            GuestOs::Linux => configuration(spec)?,
            #[cfg(target_arch = "aarch64")]
            GuestOs::Macos => {
                let configuration =
                    guest::configuration(&spec.directory, spec.cpus, spec.memory, &spec.mac_address)?;
                if let Some(wire) = spec.bootstrap_network {
                    // Safety: this connected datagram socket's only peer belongs to the runner.
                    // The attachment retains the handle for the lifetime of the private NIC.
                    unsafe {
                        let handle = NSFileHandle::initWithFileDescriptor_closeOnDealloc(
                            NSFileHandle::alloc(),
                            wire.into_raw_fd(),
                            true,
                        );
                        let attachment = VZFileHandleNetworkDeviceAttachment::initWithFileHandle(
                            VZFileHandleNetworkDeviceAttachment::alloc(),
                            &handle,
                        );
                        let nic = VZVirtioNetworkDeviceConfiguration::new();
                        // Stable across interrupted first boots. Each VM has its own private wire.
                        let address = if spec.mac_address == "02:00:00:00:00:02" {
                            "02:00:00:00:00:03"
                        } else {
                            "02:00:00:00:00:02"
                        };
                        let mac =
                            VZMACAddress::initWithString(VZMACAddress::alloc(), &NSString::from_str(address))
                                .expect("valid MAC");
                        nic.setMACAddress(&mac);
                        nic.setAttachment(Some(&attachment));
                        configuration
                            .setNetworkDevices(&configuration.networkDevices().arrayByAddingObject(&nic));
                    }
                }
                set_disks(&configuration, &spec.disk, spec.seed.as_deref())?;
                set_guest_devices(&configuration, GuestOs::Macos, &spec.shares);
                // Safety: the assembled configuration has not been used to create a machine yet.
                unsafe { configuration.validateWithError() }.map_err(said)?;
                configuration
            }
            #[cfg(not(target_arch = "aarch64"))]
            GuestOs::Macos => return Err(super::unsupported_mac()),
            GuestOs::Windows => return Err(failed("Windows machines run on QEMU.")),
        };
        let queue = DispatchQueue::new("machine", DispatchQueueAttr::SERIAL);
        let delegate: Retained<Delegate> = {
            let delegate = Delegate::alloc().set_ivars(stopped);
            // Safety: NSObject's `init` is the one that the class inherits.
            unsafe { msg_send![super(delegate), init] }
        };
        // Safety: a machine is made off its queue and used on it.
        let machine = unsafe {
            VZVirtualMachine::initWithConfiguration_queue(VZVirtualMachine::alloc(), &configuration, &queue)
        };
        let inner = Arc::new(Inner {
            os,
            #[cfg(target_arch = "aarch64")]
            gui,
            #[cfg(target_arch = "aarch64")]
            provisioning,
            queue,
            machine,
            _delegate: delegate,
        });
        let on_queue = inner.clone();
        inner.queue.exec_sync(move || {
            // Safety: on the machine's queue, with a delegate that lives as long as the machine.
            unsafe {
                on_queue
                    .machine
                    .setDelegate(Some(ProtocolObject::from_ref(&*on_queue._delegate)))
            };
        });
        Ok(Self(inner))
    }

    /// Does `work` with the display, for a guest that has one to read: a Mac, in a login session.
    #[cfg(target_arch = "aarch64")]
    fn display<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.0.os != GuestOs::Macos {
            return Err(super::no_screen());
        }
        if !desk::is_open() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "This Mac has no login session to draw the guest's display in: the machine was started from one that has none, such as over ssh. Start it from a terminal on the Mac itself.",
            ));
        }
        work()
    }

    /// Runs `work` on the machine's queue and waits for what it reports, for `limit` at most.
    fn ask<T: Send + 'static>(
        &self,
        limit: Duration,
        work: impl FnOnce(&VZVirtualMachine, mpsc::Sender<T>) + Send + 'static,
    ) -> Result<T> {
        let (sender, receiver) = mpsc::channel();
        let inner = self.0.clone();
        self.0.queue.exec_async(move || work(&inner.machine, sender));
        receiver
            .recv_timeout(limit)
            .map_err(|_| failed("The virtualization framework didn't answer in time."))
    }
}

impl Engine for Machine {
    #[cfg(target_arch = "aarch64")]
    fn open_window(&self, title: &str) -> Result<Option<Box<dyn super::Window>>> {
        // A Mac guest's screen and input are reached through a view of its display, which takes
        // a login session on this Mac to draw in: without one there are none.
        if self.0.os == GuestOs::Macos && (self.0.gui || desk::has_session()) {
            return Ok(Some(Box::new(window::Display::open(
                &self.0.machine,
                title,
                self.0.gui,
            )?)));
        }
        Ok(None)
    }

    #[cfg(target_arch = "aarch64")]
    fn frame(&self) -> Result<super::Frame> {
        self.display(|| desk::frame(guest::DISPLAY_SCALE))
    }

    #[cfg(target_arch = "aarch64")]
    fn input(&self, events: &[proto::Input]) -> Result<proto::ScreenSize> {
        self.display(|| desk::input(events, guest::DISPLAY_SCALE))
    }

    fn start(&self) -> Result<()> {
        #[cfg(target_arch = "aarch64")]
        let provisioning = self.0.provisioning.clone();
        self.ask(LIMIT, move |machine, done| {
            #[cfg(target_arch = "aarch64")]
            if let Some((user, password)) = provisioning {
                match guest::start_options(&user, &password) {
                    Ok(options) => {
                        let handler = RcBlock::new(move |error: *mut NSError| _ = done.send(outcome(error)));
                        // Safety: validated start options, on the machine's queue.
                        unsafe { machine.startWithOptions_completionHandler(&options, &handler) };
                    }
                    Err(error) => {
                        _ = done.send(Err(error));
                    }
                }
                return;
            }
            let handler = RcBlock::new(move |error: *mut NSError| _ = done.send(outcome(error)));
            // Safety: on the machine's queue.
            unsafe { machine.startWithCompletionHandler(&handler) };
        })?
    }

    fn request_stop(&self) -> Result<()> {
        self.ask(LIMIT, |machine, done| {
            // Safety: on the machine's queue.
            _ = done.send(unsafe { machine.requestStopWithError() }.map_err(said));
        })?
    }

    fn stop(&self) -> Result<()> {
        self.ask(LIMIT, |machine, done| {
            // Safety: on the machine's queue.
            unsafe {
                // A machine that is off already can't be stopped, and needn't be.
                if !machine.canStop() {
                    _ = done.send(Ok(()));
                    return;
                }
                let handler = RcBlock::new(move |error: *mut NSError| _ = done.send(outcome(error)));
                machine.stopWithCompletionHandler(&handler);
            }
        })?
    }

    fn share(&self, shares: &[Share]) -> Result<()> {
        let shares = shares.to_vec();
        self.ask(LIMIT, move |machine, done| {
            // Safety: on the machine's queue.
            unsafe {
                let device = machine
                    .directorySharingDevices()
                    .firstObject()
                    .and_then(|device| device.downcast::<VZVirtioFileSystemDevice>().ok());
                let Some(device) = device else {
                    _ = done.send(Err(failed(
                        "The machine has no device to share folders with. Stop it and start it again.",
                    )));
                    return;
                };
                device.setShare(Some(&directory_share(&shares)));
            }
            _ = done.send(Ok(()));
        })?
    }

    fn mounts(&self, shares: &[Share], changed: bool) -> Option<Vec<proto::agent::Mount>> {
        // macOS mounts the device by itself, by its tag.
        (self.0.os != GuestOs::Macos).then(|| super::mounts(shares, changed))
    }

    fn connect(&self, port: u32) -> Result<OwnedFd> {
        let unanswered = || {
            Error::new(
                ErrorCode::Guest,
                format!("Nothing in the guest answers on port {port} of its socket device."),
            )
        };
        let connected = self.ask(CONNECT_LIMIT, move |machine, done| {
            // Safety: on the machine's queue, with a handler that the framework calls there.
            unsafe {
                let devices = machine.socketDevices();
                let Some(device) = devices
                    .firstObject()
                    .and_then(|device| device.downcast::<VZVirtioSocketDevice>().ok())
                else {
                    _ = done.send(Err(failed("The machine has no socket device.")));
                    return;
                };
                let handler = RcBlock::new(
                    move |connection: *mut VZVirtioSocketConnection, error: *mut NSError| {
                        let result = match connection.as_ref() {
                            // The connection closes its descriptor when it is let go of, so the
                            // caller gets one of its own.
                            Some(connection) => match libc::dup(connection.fileDescriptor()) {
                                -1 => Err(failed(std::io::Error::last_os_error())),
                                descriptor => Ok(OwnedFd::from_raw_fd(descriptor)),
                            },
                            None => Err(match error.as_ref() {
                                Some(error) => {
                                    Error::new(ErrorCode::Guest, error.localizedDescription().to_string())
                                }
                                None => failed("The framework didn't connect, and didn't say why."),
                            }),
                        };
                        _ = done.send(result);
                    },
                );
                device.connectToPort_completionHandler(port, &handler);
            }
        });
        match connected {
            Ok(result) => result,
            // A guest that doesn't listen gets no answer at all.
            Err(_) => Err(unanswered()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frameworks_limit_of_machines_is_a_limit() {
        let error = |domain: &str, code: isize| {
            // Safety: a domain, a code and no user information.
            unsafe { NSError::errorWithDomain_code_userInfo(&NSString::from_str(domain), code, None) }
        };
        assert_eq!(
            engine_error(&error("VZErrorDomain", LIMIT_EXCEEDED)).code,
            ErrorCode::Limit
        );
        // The installer says that it couldn't start, and the limit is what it says caused that.
        let wrapped = unsafe {
            let key = objc2_foundation::NSUnderlyingErrorKey;
            let cause = error("VZErrorDomain", LIMIT_EXCEEDED);
            let info = NSDictionary::from_retained_objects(
                &[key],
                &[Retained::into_super(Retained::into_super(cause))],
            );
            NSError::errorWithDomain_code_userInfo(&NSString::from_str("VZErrorDomain"), 10007, Some(&info))
        };
        assert_eq!(engine_error(&wrapped).code, ErrorCode::Limit);
        // The same number of another domain, and another number of this one, are failures.
        assert_eq!(
            engine_error(&error("Other", LIMIT_EXCEEDED)).code,
            ErrorCode::Engine
        );
        assert_eq!(engine_error(&error("VZErrorDomain", 1)).code, ErrorCode::Engine);
    }
}
