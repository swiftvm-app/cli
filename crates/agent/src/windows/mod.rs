//! A Windows guest's side of the agent's port. QEMU gives Windows no socket device: the host
//! reaches the agent over one virtio-serial port, whose channels ([`proto::mux`]) carry its
//! connections. Each channel that the host opens to the agent's port is served as a connection
//! of its own, through a loopback TCP connection that only this program holds both ends of.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};

use proto::agent::{AGENT_PORT, Answer};
use proto::mux::{Accept, Mux};
use proto::{Error, ErrorCode, NAME};
use windows_sys::Win32::Foundation::{
    ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LUID,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CreateEventW, DETACHED_PROCESS, GetCurrentProcess,
    OpenProcessToken,
};

use crate::instance::{Identity, Plan};
use crate::serve::Agent;

/// How long to wait before the port is opened again, when it isn't there or its stream ended.
const RETRY: Duration = Duration::from_secs(1);

/// `text` for Windows' wide-character functions, with the zero that ends it.
pub fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.as_ref().encode_wide().chain([0]).collect()
}

/// The text that a wide string ends in a zero at `pointer`.
///
/// # Safety
/// `pointer` is null, or a string that ends in a zero.
pub unsafe fn text(pointer: *const u16) -> String {
    if pointer.is_null() {
        return String::new();
    }
    let mut length = 0;
    // Safety: the string ends in a zero.
    while unsafe { *pointer.add(length) } != 0 {
        length += 1;
    }
    // Safety: `length` characters, which were read just now.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(pointer, length) })
}

/// The port that QEMU names `<NAME>.agent`, as virtio-win's driver gives it to programs.
fn port_path() -> String {
    format!(r"\\.\Global\{NAME}.agent")
}

/// One direction of the port. Each has an event of its own, and the port is opened for
/// overlapped transfers, so that a read that waits for the host doesn't hold up a write.
struct Direction {
    port: Arc<OwnedHandle>,
    event: OwnedHandle,
}

impl Direction {
    fn new(port: Arc<OwnedHandle>) -> io::Result<Self> {
        // Safety: a manual-reset event without a name.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // Safety: a handle that this program owns from here on.
        let event = unsafe { OwnedHandle::from_raw_handle(event) };
        Ok(Self { port, event })
    }

    /// One read into `buffer`, or one write of it, waited for.
    fn transfer(&mut self, buffer: *mut u8, length: usize, write: bool) -> io::Result<usize> {
        // Safety: an OVERLAPPED is plain data, which zero bytes make a valid one.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = self.event.as_raw_handle();
        let length = length.min(1 << 20) as u32;
        let port = self.port.as_raw_handle();
        let mut done = 0;
        // Safety: `buffer` has `length` bytes, and lives, with `overlapped`, until the transfer
        // has ended, which GetOverlappedResult waits for.
        let started = unsafe {
            if write {
                WriteFile(port, buffer, length, null_mut(), &mut overlapped)
            } else {
                ReadFile(port, buffer, length, null_mut(), &mut overlapped)
            }
        };
        if started == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
        }
        // Safety: as above.
        if unsafe { GetOverlappedResult(port, &overlapped, &mut done, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(done as usize)
    }
}

impl Read for Direction {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.transfer(buffer.as_mut_ptr(), buffer.len(), false)
    }
}

impl Write for Direction {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        // Only read from, though WriteFile's pointer isn't const in its binding.
        self.transfer(buffer.as_ptr().cast_mut(), buffer.len(), true)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn open_port() -> io::Result<OwnedHandle> {
    let path = wide(port_path());
    // Safety: a path that ends in a zero, and no template.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // Safety: a handle that this program owns from here on.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Two ends of a loopback TCP connection. Another program in the guest could connect to the
/// listener before this one does: what arrives from anywhere but this end is let go of.
fn loopback_pair() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mine = TcpStream::connect(listener.local_addr()?)?;
    let expected = mine.local_addr()?;
    for _ in 0..16 {
        let (theirs, from) = listener.accept()?;
        if from == expected {
            _ = mine.set_nodelay(true);
            _ = theirs.set_nodelay(true);
            return Ok((mine, theirs));
        }
    }
    Err(io::Error::other(
        "other programs kept connecting to the agent's listener",
    ))
}

/// Where the ID of the machine that the system was last set up as is kept.
fn noted_instance() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into()))
        .join(NAME)
        .join("instance")
}

/// The identity that a disc in one of the drives holds, if one does.
fn disc_identity() -> Option<Identity> {
    let file = Identity::file_name();
    ('D'..='Z')
        .find_map(|letter| std::fs::read(format!(r"{letter}:\{file}")).ok())
        .and_then(|bytes| Identity::parse(&bytes))
}

/// Sets the system up as the machine that the disc names, if it hasn't been. Returns whether
/// Windows is restarting for it, which takes the new name.
fn set_up_identity() -> bool {
    let Some(identity) = disc_identity() else {
        return false;
    };
    let noted = std::fs::read_to_string(noted_instance()).ok();
    let name_now = std::env::var("COMPUTERNAME").unwrap_or_default();
    let plan = identity.plan(noted.as_deref(), &name_now);
    if plan == Plan::Nothing {
        return false;
    }
    eprintln!(
        "Setting the system up as {} ({}).",
        identity.computer_name, identity.instance
    );
    // The new name is passed through the environment, which no quoting can break out of.
    let script = "$ErrorActionPreference = 'Stop'; \
        Set-ItemProperty -Path 'HKLM:\\SOFTWARE\\Microsoft\\Cryptography' -Name MachineGuid -Value ([guid]::NewGuid().ToString()); \
        if ($env:COMPUTERNAME -ne $env:SVM_COMPUTER_NAME) { Rename-Computer -NewName $env:SVM_COMPUTER_NAME -Force }";
    let done = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .env("SVM_COMPUTER_NAME", &identity.computer_name)
        .status();
    if !done.is_ok_and(|status| status.success()) {
        eprintln!("Couldn't set the system up as {}.", identity.computer_name);
        return false;
    }
    // What the source machine mapped is no use to this one, which the host maps its own for.
    if let Some(saved) = crate::shares::saved() {
        _ = std::fs::remove_file(saved);
    }
    let noted_path = noted_instance();
    if let Some(folder) = noted_path.parent() {
        _ = std::fs::create_dir_all(folder);
    }
    if let Err(error) = std::fs::write(&noted_path, &identity.instance) {
        eprintln!("Couldn't note the ID: {error}");
        return false;
    }
    if plan == Plan::Rename {
        let restart = std::process::Command::new("shutdown.exe")
            .args(["/r", "/t", "0", "/f"])
            .status();
        return restart.is_ok_and(|status| status.success());
    }
    false
}

/// Serves the host's channels for as long as this program runs: the port is opened again
/// whenever its stream ends, as it does when the host's side goes away.
pub fn serve(agent: Arc<Agent>) -> ExitCode {
    enable_privileges();
    // Before the host's first connection: its commands are for the machine that it is to be.
    if set_up_identity() {
        // Windows restarts, and the scheduler starts this program again.
        std::thread::sleep(Duration::from_secs(300));
    }
    std::thread::spawn(remove_replaced);
    std::thread::spawn(crate::shares::restore);
    let mut said = false;
    loop {
        let port = match open_port() {
            Ok(port) => Arc::new(port),
            Err(error) => {
                // The driver may not be there yet this early, or the agent that this one
                // replaces may still have the port.
                if !said {
                    eprintln!("Waiting for {}: {error}", port_path());
                    said = true;
                }
                std::thread::sleep(RETRY);
                continue;
            }
        };
        said = false;
        let (reader, writer) = match (Direction::new(port.clone()), Direction::new(port.clone())) {
            (Ok(reader), Ok(writer)) => (reader, writer),
            (Err(error), _) | (_, Err(error)) => {
                eprintln!("Couldn't use {}: {error}", port_path());
                std::thread::sleep(RETRY);
                continue;
            }
        };
        eprintln!("Listening on {}.", port_path());
        let accept: Accept<TcpStream> = {
            let agent = agent.clone();
            Box::new(move |number| {
                if number != AGENT_PORT {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionRefused,
                        format!("Nothing in the guest serves port {number}."),
                    ));
                }
                let (mine, theirs) = loopback_pair()?;
                let agent = agent.clone();
                std::thread::spawn(move || agent.handle(theirs));
                Ok(mine)
            })
        };
        let mux = Mux::start(reader, writer, Some(accept));
        mux.wait_ended();
        drop(mux);
        // A read may still wait on the port, which keeps it from being opened again.
        // Safety: a handle that is open, as `port` holds it.
        unsafe { CancelIoEx(port.as_raw_handle(), null()) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&port) > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        eprintln!("The stream of {} ended.", port_path());
        std::thread::sleep(RETRY);
    }
}

/// Turns on what SYSTEM may do but doesn't by default, which running commands as an account
/// takes: signing it in, loading its profile and starting its process.
fn enable_privileges() {
    let mut token = null_mut();
    // Safety: this process's own token, closed below.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    } == 0
    {
        eprintln!("Couldn't open the agent's token: {}", io::Error::last_os_error());
        return;
    }
    // Safety: a handle that this program owns from here on.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    for name in [
        "SeTcbPrivilege",
        "SeAssignPrimaryTokenPrivilege",
        "SeIncreaseQuotaPrivilege",
        "SeBackupPrivilege",
        "SeRestorePrivilege",
    ] {
        let mut luid = LUID {
            LowPart: 0,
            HighPart: 0,
        };
        let wide_name = wide(name);
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // Safety: a name that ends in a zero, and valid pointers.
        let enabled = unsafe {
            LookupPrivilegeValueW(null(), wide_name.as_ptr(), &mut luid) != 0 && {
                let privileges = TOKEN_PRIVILEGES {
                    Privileges: [LUID_AND_ATTRIBUTES {
                        Luid: luid,
                        ..privileges.Privileges[0]
                    }],
                    ..privileges
                };
                AdjustTokenPrivileges(token.as_raw_handle(), 0, &privileges, 0, null_mut(), null_mut()) != 0
            }
        };
        if !enabled {
            eprintln!("Couldn't enable {name}: {}", io::Error::last_os_error());
        }
    }
}

/// Starts Windows' shutdown.
pub fn shut_down() -> Answer {
    match std::process::Command::new("shutdown.exe")
        .args(["/s", "/t", "0", "/f"])
        .spawn()
    {
        Ok(_) => Answer::yes(),
        Err(error) => Answer::no(Error::new(
            ErrorCode::Guest,
            format!("Couldn't start shutdown: {error}."),
        )),
    }
}

/// Where an update moves the program that it replaces.
pub fn replaced(program: &Path) -> PathBuf {
    let mut name = program.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

/// Removes what the last update replaced, once the agent that ran it has ended.
fn remove_replaced() {
    let Ok(program) = std::env::current_exe() else {
        return;
    };
    let old = replaced(&program);
    for _ in 0..60 {
        if !old.exists() || std::fs::remove_file(&old).is_ok() {
            return;
        }
        std::thread::sleep(RETRY);
    }
}

/// Starts the program that an update put at `program`, which takes the port once this one has
/// ended. Outside the task scheduler's job, which ends with this program, where it allows that.
pub fn start_replacement(program: &Path) {
    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    let started = std::process::Command::new(program)
        .creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| std::process::Command::new(program).creation_flags(flags).spawn());
    match started {
        Ok(_) => eprintln!("Replaced by a new build, which runs."),
        Err(error) => eprintln!("Couldn't start the new build: {error}. The system starts it."),
    }
}
