//! Windows machines, on QEMU: with Hypervisor.framework on a Mac, KVM on Linux.
//!
//! Each machine has a QEMU process of its own, a child of the machine's process. It is told what
//! to do over QMP, its JSON control socket, and takes the machine's disk from the machine's
//! process over NBD, as an NVMe drive, which Windows has a driver for of its own. The installation
//! discs are USB drives. The guest's agent is reached over one virtio-serial port, which
//! [`Mux`] carries many connections over. The firmware's serial port is the machine's console.
//!
//! Until Windows is installed, the machine boots from Microsoft's disc, whose boot loader waits
//! for a key before it starts. Keys are pressed for it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use proto::agent::{Mount, WINDOWS_SHARED};
use proto::mux::Mux;
use proto::{Input, ScreenSize};
use serde_json::{Value, json};

use super::tools::{self, Qemu};
use super::{DiskAttachment, Engine, Frame, Spec, Stopped};
use crate::keymap::{self, Action, Button, Held};
use crate::paths::socket_path;
use crate::store::Share;
use crate::{Context, Error, ErrorCode, Result};

/// How long QEMU gets to start, or to end.
const LIMIT: Duration = Duration::from_secs(60);
/// How long a port of the guest gets to answer.
const CONNECT_LIMIT: Duration = Duration::from_secs(5);
/// How long QEMU gets to take what is written to the agent's port. It doesn't while nothing in
/// the guest reads the port, as while Windows restarts.
const AGENT_WRITE_LIMIT: Duration = Duration::from_secs(5);
/// What the agent's port holds of what QEMU hasn't read: the mux's first write, and the hellos
/// of the better part of an hour.
const AGENT_BUFFER: libc::c_int = 256 * 1024;
/// How long to wait before connecting to the agent's port again, after that failed.
const AGENT_RETRY: Duration = Duration::from_secs(1);
/// How long keys are pressed for the installation disc's boot loader, from the start, at most:
/// they stop when Setup's screen shows, which a loaded computer takes longer to get to than a
/// minute, after which the boot loader has given up on a key and left for the UEFI shell.
const KEYS_FOR: Duration = Duration::from_secs(150);
const KEY_INTERVAL: Duration = Duration::from_millis(400);
/// What is kept of what QEMU says on its standard error, to say why it failed.
const ERROR_TAIL: usize = 4096;
/// This computer, as QEMU's user network shows it to the guest: its loopback address.
const HOST_ADDRESS: &str = "10.0.2.2";
/// The name of the guest's virtio-serial port that its agent opens: `\\.\Global\<name>`.
pub(crate) fn agent_port_name() -> String {
    format!("{}.agent", proto::NAME)
}

fn failed(what: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Engine, what.to_string())
}

/// The files of a machine that its QEMU uses besides its disk.
pub(crate) struct Layout {
    /// QMP's socket.
    pub qmp: PathBuf,
    /// The socket of the agent's virtio-serial port.
    pub agent: PathBuf,
    /// Where QEMU writes its process ID, so that one left behind can be ended.
    pub pid_file: PathBuf,
    /// The machine's copy of the firmware's variables, which says what to boot.
    pub variables: PathBuf,
}

/// A value of a QEMU option, whose commas are doubled so that they aren't taken as separators.
fn option_value(path: &Path) -> Result<String> {
    let text = path.to_str().ok_or_else(|| {
        failed(format_args!(
            "QEMU can't take {}, which isn't UTF-8.",
            path.display()
        ))
    })?;
    Ok(text.replace(',', ",,"))
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| {
        failed(format_args!(
            "QEMU can't take {}, which isn't UTF-8.",
            path.display()
        ))
    })
}

/// The socket of an NBD URL as the disk's server gives it: `nbd+unix:///disk?socket=<path>`,
/// percent-encoded.
fn nbd_socket(url: &str) -> Result<(String, PathBuf)> {
    let rest = url
        .strip_prefix("nbd+unix:///")
        .ok_or_else(|| failed(format_args!("\"{url}\" isn't the URL of a local NBD server.")))?;
    let (export, query) = rest
        .split_once("?socket=")
        .ok_or_else(|| failed(format_args!("\"{url}\" doesn't say where the NBD server is.")))?;
    let mut bytes = Vec::with_capacity(query.len());
    let mut encoded = query.bytes();
    while let Some(byte) = encoded.next() {
        if byte == b'%' {
            let digits = [encoded.next().unwrap_or(b'0'), encoded.next().unwrap_or(b'0')];
            let digits = std::str::from_utf8(&digits).unwrap_or("00");
            bytes.push(u8::from_str_radix(digits, 16).unwrap_or(0));
        } else {
            bytes.push(byte);
        }
    }
    use std::os::unix::ffi::OsStringExt;
    Ok((
        export.to_string(),
        PathBuf::from(std::ffi::OsString::from_vec(bytes)),
    ))
}

/// A USB CD drive with the disc at `path` in it. A CD drive, rather than a USB disk, so that the
/// machine's only disk is its own, which the installation takes as disk 0. The firmware boots
/// only from the drives that have a `boot_index`, in its order, and doesn't even look at others.
fn usb_disc(arguments: &mut Vec<String>, name: &str, path: &Path, boot_index: Option<u32>) -> Result<()> {
    arguments.push("-blockdev".into());
    arguments.push(
        json!({
            "driver": "raw",
            "node-name": name,
            "read-only": true,
            "file": { "driver": "file", "filename": utf8(path)?, "read-only": true },
        })
        .to_string(),
    );
    arguments.push("-device".into());
    arguments.push(format!("usb-bot,bus=usb.0,id={name}-drive"));
    arguments.push("-device".into());
    let mut device = format!("scsi-cd,bus={name}-drive.0,drive={name}");
    if let Some(index) = boot_index {
        device.push_str(&format!(",bootindex={index}"));
    }
    arguments.push(device);
    Ok(())
}

/// What QEMU is started with, for the machine of `spec`.
pub(crate) fn arguments(spec: &Spec, qemu: &Qemu, layout: &Layout) -> Result<Vec<String>> {
    let aarch64 = cfg!(target_arch = "aarch64");
    let mut arguments: Vec<String> = vec![
        "-nodefaults".into(),
        "-no-user-config".into(),
        "-display".into(),
        "none".into(),
        "-accel".into(),
        if cfg!(target_os = "macos") { "hvf" } else { "kvm" }.into(),
        "-machine".into(),
        if aarch64 {
            "virt,highmem=on,gic-version=3,pflash0=firmware,pflash1=variables"
        } else {
            "q35,pflash0=firmware,pflash1=variables"
        }
        .into(),
        "-cpu".into(),
        if aarch64 {
            "host"
        } else {
            // What Hyper-V gives Windows, which it runs better with.
            "host,hv-relaxed,hv-vapic,hv-spinlocks=0x1fff,hv-time,hv-vpindex,hv-synic,hv-stimer"
        }
        .into(),
        "-smp".into(),
        spec.cpus.max(1).to_string(),
        "-m".into(),
        format!("{}M", (spec.memory >> 20).max(1024)),
        // Windows keeps the clock in UTC, as its setup tells it to.
        "-rtc".into(),
        "base=utc".into(),
        "-blockdev".into(),
        json!({
            "driver": "file", "node-name": "firmware", "filename": utf8(&qemu.firmware)?, "read-only": true,
        })
        .to_string(),
        "-blockdev".into(),
        json!({ "driver": "file", "node-name": "variables", "filename": utf8(&layout.variables)? })
            .to_string(),
        // A screen, which Windows boots more happily with, though nobody sees it yet.
        "-device".into(),
        if aarch64 { "ramfb" } else { "VGA" }.into(),
        "-device".into(),
        "qemu-xhci,id=usb".into(),
        "-device".into(),
        "usb-kbd,bus=usb.0".into(),
        "-device".into(),
        "usb-tablet,bus=usb.0".into(),
    ];

    let (export, socket) = match &spec.disk {
        DiskAttachment::Network(url) => nbd_socket(url)?,
        _ => return Err(failed("A Windows machine's disk is served over NBD.")),
    };
    arguments.push("-blockdev".into());
    arguments.push(
        json!({
            "driver": "nbd",
            "node-name": "disk",
            "export": export,
            "server": { "type": "unix", "path": utf8(&socket)? },
        })
        .to_string(),
    );
    arguments.push("-device".into());
    // The serial number is at most 20 characters.
    let serial: String = spec.id.chars().take(20).collect();
    arguments.push(format!("nvme,drive=disk,serial={serial},bootindex=0"));

    if let Some(install) = &spec.install {
        // After the disk, which has nothing to boot until the setup has copied Windows to it,
        // and then boots it from the setup's first restart on.
        usb_disc(&mut arguments, "windows", &install.iso, Some(1))?;
        usb_disc(&mut arguments, "drivers", &install.drivers, None)?;
    }
    if let Some(seed) = &spec.seed {
        usb_disc(&mut arguments, "seed", seed, None)?;
    }

    arguments.extend([
        "-netdev".into(),
        "user,id=network".into(),
        "-device".into(),
        // Without the option ROM that boots from the network, which the build doesn't have, and
        // which a machine that boots from its disk has no use for.
        format!("virtio-net-pci,netdev=network,mac={},romfile=", spec.mac_address),
        "-chardev".into(),
        format!(
            "socket,id=agent,path={},server=on,wait=off",
            option_value(&layout.agent)?
        ),
        "-device".into(),
        "virtio-serial-pci".into(),
        "-device".into(),
        format!("virtserialport,chardev=agent,name={}", agent_port_name()),
        "-chardev".into(),
        format!(
            "socket,id=qmp,path={},server=on,wait=off",
            option_value(&layout.qmp)?
        ),
        "-object".into(),
        "monitor-qmp,id=monitor,chardev=qmp".into(),
        // The firmware's serial port, and Windows' if it is told to use one, is the console.
        "-chardev".into(),
        "stdio,id=console,signal=off".into(),
        "-serial".into(),
        "chardev:console".into(),
        "-pidfile".into(),
        utf8(&layout.pid_file)?.into(),
    ]);
    Ok(arguments)
}

/// A connection to QMP.
struct Qmp {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Qmp {
    fn connect(path: &Path) -> Result<Self> {
        let stream = UnixStream::connect(path).at("connect to", path)?;
        _ = stream.set_read_timeout(Some(LIMIT));
        let mut qmp = Self {
            reader: BufReader::new(stream.try_clone().context("use QEMU's control socket")?),
            writer: stream,
        };
        // Its greeting, and then the commands it takes.
        qmp.read()?;
        qmp.execute("qmp_capabilities", json!({}))?;
        Ok(qmp)
    }

    fn read(&mut self) -> Result<Value> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => Err(failed("QEMU hung up its control socket.")),
            Ok(_) => serde_json::from_str(&line)
                .map_err(|error| failed(format_args!("QEMU said what isn't JSON: {error}."))),
            Err(error) => Err(failed(format_args!("QEMU's control socket failed: {error}."))),
        }
    }

    /// Runs a command, and returns what it returned.
    fn execute(&mut self, command: &str, arguments: Value) -> Result<Value> {
        let request = json!({ "execute": command, "arguments": arguments });
        let mut line = request.to_string();
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .map_err(|error| failed(format_args!("QEMU's control socket failed: {error}.")))?;
        loop {
            let answer = self.read()?;
            // Events come in between.
            if let Some(value) = answer.get("return") {
                return Ok(value.clone());
            }
            if let Some(error) = answer.get("error") {
                let said = error
                    .get("desc")
                    .and_then(Value::as_str)
                    .unwrap_or("it didn't say why");
                return Err(failed(format_args!("QEMU couldn't {command}: {said}")));
            }
        }
    }
}

pub(crate) struct Machine {
    inner: Arc<Inner>,
    /// What QEMU is started with. Taken when it is.
    command: Mutex<Option<Command>>,
}

struct Inner {
    qmp: PathBuf,
    /// Where QEMU writes the picture of the screen that is asked for.
    screen: PathBuf,
    /// The keyboard and the pointer hold what they are told to: one request at a time.
    desk: Mutex<Desk>,
    agent: PathBuf,
    pid_file: PathBuf,
    program: PathBuf,
    /// Keys are pressed for the installation disc's boot loader.
    press_keys: bool,
    stopped: Stopped,
    state: Mutex<Run>,
    changed: Condvar,
    /// The end of what QEMU said on its standard error.
    said: Arc<Mutex<Vec<u8>>>,
    /// The connections to the guest's agent, once QEMU is running.
    mux: Mutex<Option<Mux<UnixStream>>>,
    /// The shared folders, which the guest maps as a drive.
    folders: crate::webdav::Server,
}

impl Inner {
    /// Waits for QEMU to listen on `socket`, and connects to it.
    fn connect_when_listening(&self, socket: &Path) -> Result<UnixStream> {
        let deadline = Instant::now() + LIMIT;
        loop {
            let ended = self.state.lock().unwrap().ended;
            if !ended && let Ok(stream) = UnixStream::connect(socket) {
                return Ok(stream);
            }
            if ended {
                std::thread::sleep(Duration::from_millis(50));
                return Err(failed(match last_line(&self.said.lock().unwrap()) {
                    Some(line) => format!("QEMU ended at once: {line}"),
                    None => "QEMU ended at once, and didn't say why.".into(),
                }));
            }
            if Instant::now() > deadline {
                return Err(failed("QEMU didn't start listening in time."));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Runs the connections to the guest's agent over `agent`, a connection to QEMU's end of
    /// its port. A write that QEMU doesn't take in time ends them all, rather than holding up
    /// the others until the guest reads again: they start over on a new connection, whose
    /// session the guest's agent meets as that of a new start of this side.
    fn run_agent(self: &Arc<Self>, agent: UnixStream) -> Result<()> {
        agent
            .set_write_timeout(Some(AGENT_WRITE_LIMIT))
            .context("use the agent's port")?;
        // A Mac buffers 8 KiB on a Unix socket. Each side's mux starts by writing more than that,
        // and QEMU reads nothing while Windows starts, so with the default every start of the
        // agent's connection would end in the write limit.
        let size: libc::c_int = AGENT_BUFFER;
        // SAFETY: `size` outlives the call, and the length passed is its own.
        let set = unsafe {
            libc::setsockopt(
                agent.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&raw const size).cast(),
                std::mem::size_of_val(&size) as libc::socklen_t,
            )
        };
        if set != 0 {
            return Err(std::io::Error::last_os_error()).context("use the agent's port");
        }
        let reading = agent.try_clone().context("use the agent's port")?;
        let ending = agent.try_clone().context("use the agent's port")?;
        let mux = Mux::start(reading, agent, None);
        *self.mux.lock().unwrap() = Some(mux.clone());
        let inner = self.clone();
        std::thread::spawn(move || {
            mux.wait_ended();
            // QEMU takes another connection once this one is gone, and drops what it hadn't
            // read of it.
            _ = ending.shutdown(Shutdown::Both);
            // Until QEMU ends: a machine whose agent can't be reached again is of no use.
            while !inner.state.lock().unwrap().ended {
                match inner
                    .connect_when_listening(&inner.agent)
                    .and_then(|agent| inner.run_agent(agent))
                {
                    Ok(()) => return,
                    Err(error) => {
                        crate::process::log(&format!("Can't reach the guest's agent again yet: {error}"));
                        std::thread::sleep(AGENT_RETRY);
                    }
                }
            }
        });
        Ok(())
    }
}

#[derive(Default)]
struct Run {
    pid: Option<u32>,
    /// The power was cut on purpose: QEMU's end is no failure.
    cut: bool,
    ended: bool,
}

/// Has the child end when this process does, whatever ends it, on Linux. On a Mac, a QEMU that
/// is left behind finds its disk gone, and is ended by the machine's next start.
fn end_with_parent(command: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // Safety: prctl is safe to call between fork and exec. Machines are started on the
        // process's main thread, which lasts.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        _ = command;
    }
}

/// The program that the process `pid` runs, if the system says.
fn program_of(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    return std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    #[cfg(target_os = "macos")]
    {
        let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // Safety: the buffer is as large as the call is told.
        let length =
            unsafe { libc::proc_pidpath(pid as i32, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
        if length <= 0 {
            return None;
        }
        buffer.truncate(length as usize);
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(buffer)))
    }
}

/// Ends the QEMU of the Windows machine in `directory` that a machine process that was killed
/// left running, which a Mac doesn't end with it: before the machine is deleted.
pub(crate) fn end_machine_left_behind(directory: &Path) {
    if let Ok(qemu) = crate::cache_directory().and_then(|cache| tools::find_qemu(&cache)) {
        end_left_behind(&directory.join("qemu.pid"), &qemu.program);
    }
}

/// Ends a QEMU of this machine that a process that was killed left running.
fn end_left_behind(pid_file: &Path, program: &Path) {
    let Some(pid) = std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
    else {
        return;
    };
    let same = |found: &Path| found.canonicalize().ok() == program.canonicalize().ok();
    if program_of(pid).is_some_and(|found| same(&found)) {
        // Safety: a plain call. The process is this machine's QEMU, as its program says.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while program_of(pid).is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    _ = std::fs::remove_file(pid_file);
}

/// Keeps the end of what `from` says in `kept`.
fn keep_end(mut from: impl Read, kept: Arc<Mutex<Vec<u8>>>) {
    let mut buffer = [0; 4096];
    while let Ok(count) = from.read(&mut buffer) {
        if count == 0 {
            return;
        }
        let mut kept = kept.lock().unwrap();
        kept.extend_from_slice(&buffer[..count]);
        let excess = kept.len().saturating_sub(ERROR_TAIL);
        kept.drain(..excess);
    }
}

fn last_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map(str::to_string)
}

impl Machine {
    pub fn new(spec: Spec, stopped: Stopped) -> Result<Self> {
        if spec.nested {
            return Err(super::no_nesting());
        }
        let qemu = tools::find_qemu(&crate::cache_directory()?)?;
        let socket = |name: &str| socket_path(&spec.directory, &spec.id, name);
        let layout = Layout {
            qmp: socket("qmp")?,
            agent: socket("agent")?,
            pid_file: spec.directory.join("qemu.pid"),
            variables: spec.directory.join("efi-vars.fd"),
        };
        // The first start gets a blank store of the firmware's variables, as a new computer has.
        if !layout.variables.exists() {
            let partial = spec.directory.join("efi-vars.fd.new");
            std::fs::copy(&qemu.variables, &partial).at("copy", &qemu.variables)?;
            std::fs::rename(&partial, &layout.variables).at("write", &layout.variables)?;
        }
        let mut command = Command::new(&qemu.program);
        command
            .args(arguments(&spec, &qemu, &layout)?)
            .stdin(Stdio::from(spec.console.input))
            .stdout(Stdio::from(spec.console.output))
            .stderr(Stdio::piped());
        end_with_parent(&mut command);
        let folders = crate::webdav::Server::start(&spec.directory.join("uploads"))
            .map_err(|error| failed(format!("Couldn't serve the shared folders: {error}.")))?;
        folders.share(&spec.shares);
        Ok(Self {
            inner: Arc::new(Inner {
                qmp: layout.qmp,
                screen: spec.directory.join("screen.ppm"),
                desk: Mutex::new(Desk::default()),
                agent: layout.agent,
                pid_file: layout.pid_file,
                program: qemu.program,
                press_keys: spec.install.is_some(),
                stopped,
                state: Mutex::new(Run::default()),
                changed: Condvar::new(),
                said: Arc::new(Mutex::new(Vec::new())),
                mux: Mutex::new(None),
                folders,
            }),
            command: Mutex::new(Some(command)),
        })
    }

    fn qmp(&self) -> Result<Qmp> {
        Qmp::connect(&self.inner.qmp)
    }
}

impl Engine for Machine {
    fn start(&self) -> Result<()> {
        let mut command = self
            .command
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| failed("The machine has been started already."))?;
        end_left_behind(&self.inner.pid_file, &self.inner.program);
        _ = std::fs::remove_file(&self.inner.qmp);
        _ = std::fs::remove_file(&self.inner.agent);
        let mut child: Child = command.spawn().at("start", &self.inner.program)?;
        if let Some(stderr) = child.stderr.take() {
            let kept = self.inner.said.clone();
            std::thread::spawn(move || keep_end(stderr, kept));
        }
        self.inner.state.lock().unwrap().pid = Some(child.id());
        {
            let inner = self.inner.clone();
            std::thread::spawn(move || {
                let status = child.wait();
                let cut = {
                    let mut state = inner.state.lock().unwrap();
                    state.ended = true;
                    state.pid = None;
                    inner.changed.notify_all();
                    state.cut
                };
                _ = std::fs::remove_file(&inner.pid_file);
                if cut {
                    return;
                }
                // What it said may still be on its way.
                std::thread::sleep(Duration::from_millis(50));
                let failure = match status {
                    Ok(status) if status.success() => None,
                    Ok(status) => Some(match last_line(&inner.said.lock().unwrap()) {
                        Some(line) => format!("QEMU ended ({status}): {line}"),
                        None => format!("QEMU ended ({status})."),
                    }),
                    Err(error) => Some(format!("Couldn't wait for QEMU: {error}")),
                };
                (inner.stopped)(failure);
            });
        }
        let started = (|| {
            // QMP, once it listens, says that QEMU is up.
            drop(self.inner.connect_when_listening(&self.inner.qmp)?);
            let agent = self.inner.connect_when_listening(&self.inner.agent)?;
            self.inner.run_agent(agent)
        })();
        if let Err(error) = started {
            _ = self.stop();
            return Err(error);
        }
        if self.inner.press_keys {
            let inner = self.inner.clone();
            std::thread::spawn(move || press_keys(&inner));
        }
        Ok(())
    }

    fn request_stop(&self) -> Result<()> {
        self.qmp()?.execute("system_powerdown", json!({})).map(drop)
    }

    fn stop(&self) -> Result<()> {
        let pid = {
            let mut state = self.inner.state.lock().unwrap();
            if state.ended || state.pid.is_none() {
                return Ok(());
            }
            state.cut = true;
            state.pid
        };
        // Asked first, so that it writes out what it holds; then ended.
        if let Ok(mut qmp) = self.qmp() {
            _ = qmp.execute("quit", json!({}));
        }
        let deadline = Instant::now() + LIMIT;
        let mut state = self.inner.state.lock().unwrap();
        while !state.ended {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if let Some(pid) = pid {
                    // Safety: a plain call, for the child that hasn't been waited for.
                    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                }
                let left = Duration::from_secs(5);
                state = self.inner.changed.wait_timeout(state, left).unwrap().0;
                if !state.ended {
                    return Err(failed("QEMU didn't end."));
                }
                break;
            }
            state = self.inner.changed.wait_timeout(state, left).unwrap().0;
        }
        Ok(())
    }

    fn connect(&self, port: u32) -> Result<OwnedFd> {
        let mux = self
            .inner
            .mux
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| failed("The machine hasn't started."))?;
        let (mine, theirs) = UnixStream::pair().context("make a connection")?;
        mux.open(port, theirs, CONNECT_LIMIT).map_err(|error| {
            Error::new(
                ErrorCode::Guest,
                match error.kind() {
                    std::io::ErrorKind::ConnectionRefused => {
                        format!("The guest refused port {port}: {error}.")
                    }
                    _ => format!("Nothing in the guest answers on port {port} of its agent's port."),
                },
            )
        })?;
        Ok(OwnedFd::from(mine))
    }

    fn share(&self, shares: &[Share]) -> Result<()> {
        self.inner.folders.share(shares);
        Ok(())
    }

    fn frame(&self) -> Result<Frame> {
        let mut desk = self.inner.desk.lock().unwrap();
        self.inner.frame(&mut desk)
    }

    fn input(&self, events: &[Input]) -> Result<ScreenSize> {
        self.inner.input(events)
    }

    /// The drive that Windows maps the folders to, from the server that QEMU's network shows it
    /// this computer's loopback address at.
    fn mounts(&self, shares: &[Share], changed: bool) -> Option<Vec<Mount>> {
        if shares.is_empty() {
            return Some(Vec::new());
        }
        Some(vec![Mount {
            tag: self.inner.folders.location(HOST_ADDRESS),
            path: WINDOWS_SHARED.into(),
            read_only: false,
            fresh: changed,
        }])
    }
}

/// What the keyboard and the pointer of a machine hold, and how large its display was last.
#[derive(Default)]
struct Desk {
    held: Held,
    size: Option<(u32, u32)>,
}

/// The picture that `screendump` writes: a PPM, which is a header and then 8-bit RGB.
fn parse_ppm(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let bad = || failed("QEMU's picture of the screen isn't one that is read.");
    let mut position = 0;
    let mut word = || -> Option<&[u8]> {
        while bytes.get(position)?.is_ascii_whitespace() {
            position += 1;
        }
        let start = position;
        while !bytes.get(position)?.is_ascii_whitespace() {
            position += 1;
        }
        Some(&bytes[start..position])
    };
    let number = |word: Option<&[u8]>| {
        word.and_then(|word| std::str::from_utf8(word).ok())
            .and_then(|word| word.parse::<u32>().ok())
    };
    if word() != Some(b"P6") {
        return Err(bad());
    }
    let (width, height, maximum) = (number(word()), number(word()), number(word()));
    let (Some(width), Some(height), Some(255)) = (width, height, maximum) else {
        return Err(bad());
    };
    // One whitespace byte follows the header.
    let start = position + 1;
    let length = width as usize * height as usize * 3;
    match bytes.get(start..start + length) {
        Some(rgb) if width > 0 && height > 0 => Ok((width, height, rgb.to_vec())),
        _ => Err(bad()),
    }
}

impl Inner {
    /// The screen as it is now, and how large it is.
    fn frame(&self, desk: &mut Desk) -> Result<Frame> {
        let mut qmp = Qmp::connect(&self.qmp)?;
        _ = std::fs::remove_file(&self.screen);
        qmp.execute("screendump", json!({ "filename": utf8(&self.screen)? }))
            .map_err(|error| {
                if error.message.contains("has not been found") {
                    return failed(
                        "This machine runs a QEMU that can't dump its screen: it was built without pixman, as QEMU 11.1.4-1 was. Stop the machine and start it again to take the QEMU that this build downloads, or point SVM_QEMU at a build with pixman.",
                    );
                }
                error
            })?;
        let bytes = std::fs::read(&self.screen).at("read", &self.screen);
        _ = std::fs::remove_file(&self.screen);
        let (width, height, rgb) = parse_ppm(&bytes?)?;
        desk.size = Some((width, height));
        Ok(Frame {
            size: ScreenSize::pixels(width, height),
            rgb,
        })
    }

    /// The events QEMU takes for what `actions` ask of the keyboard and the pointer.
    fn events(actions: &[Action], size: (u32, u32)) -> Result<Vec<Value>> {
        let mut events = Vec::new();
        for action in actions {
            match *action {
                Action::Move { x, y } => {
                    if x >= size.0 || y >= size.1 {
                        return Err(Error::new(
                            ErrorCode::InvalidArgument,
                            format!(
                                "{x}, {y} is off the screen, which is {}x{}: places go from 0, 0 at its top left.",
                                size.0, size.1
                            ),
                        ));
                    }
                    for (axis, value) in [("x", keymap::tablet(x, size.0)), ("y", keymap::tablet(y, size.1))]
                    {
                        events.push(json!({ "type": "abs", "data": { "axis": axis, "value": value } }));
                    }
                }
                Action::Button { button, down } => events.push(json!({
                    "type": "btn",
                    "data": { "down": down, "button": match button {
                        Button::Left => "left",
                        Button::Middle => "middle",
                        Button::Right => "right",
                    } },
                })),
                Action::Wheel { x, y } => {
                    for (amount, less, more) in
                        [(x, "wheel-left", "wheel-right"), (y, "wheel-up", "wheel-down")]
                    {
                        if amount == 0 {
                            continue;
                        }
                        let button = if amount < 0 { less } else { more };
                        for down in [true, false] {
                            events.push(json!({ "type": "btn", "data": { "down": down, "button": button } }));
                        }
                    }
                }
                Action::Key { keysym, down } => {
                    let qcode = keymap::qcode(keysym).ok_or_else(|| failed("A key has no name for QEMU."))?;
                    events.push(json!({
                        "type": "key",
                        "data": { "down": down, "key": { "type": "qcode", "data": qcode } },
                    }));
                }
                Action::Pause { .. } => {}
            }
        }
        Ok(events)
    }

    fn send(&self, qmp: &mut Qmp, actions: &[Action], size: (u32, u32)) -> Result<()> {
        if actions.is_empty() {
            return Ok(());
        }
        let events = Self::events(actions, size)?;
        qmp.execute("input-send-event", json!({ "events": events }))
            .map(drop)
    }

    fn input(&self, events: &[Input]) -> Result<ScreenSize> {
        keymap::typeable(events)?;
        let mut desk = self.desk.lock().unwrap();
        let size = match desk.size {
            Some(size) => size,
            None => {
                self.frame(&mut desk)?;
                desk.size.expect("the picture says it")
            }
        };
        let actions = keymap::translate(events, &mut desk.held);
        let mut qmp = Qmp::connect(&self.qmp)?;
        // What comes between two pauses goes in one command.
        let mut batch = Vec::new();
        for action in actions {
            if let Action::Pause { milliseconds } = action {
                self.send(&mut qmp, &batch, size)?;
                batch.clear();
                std::thread::sleep(Duration::from_millis(u64::from(milliseconds.min(10_000))));
            } else {
                batch.push(action);
            }
        }
        self.send(&mut qmp, &batch, size)?;
        Ok(ScreenSize::pixels(size.0, size.1))
    }
}

#[cfg(test)]
mod desk_tests {
    use super::*;

    #[test]
    fn a_ppm_is_read() {
        let mut ppm = b"P6\n2 1\n255\n".to_vec();
        ppm.extend([1, 2, 3, 4, 5, 6]);
        let (width, height, rgb) = parse_ppm(&ppm).unwrap();
        assert_eq!((width, height), (2, 1));
        assert_eq!(rgb, [1, 2, 3, 4, 5, 6]);
        assert!(parse_ppm(b"P6\n2 1\n255\n\x01").is_err());
        assert!(parse_ppm(b"P5\n2 1\n255\n").is_err());
    }

    #[test]
    fn the_pointer_goes_to_the_tablet_and_stays_on_the_screen() {
        let actions = [
            Action::Move { x: 0, y: 1 },
            Action::Button {
                button: Button::Right,
                down: true,
            },
            Action::Key {
                keysym: 0xff0d,
                down: true,
            },
            Action::Wheel { x: 0, y: -1 },
        ];
        let events = Inner::events(&actions, (4, 2)).unwrap();
        assert_eq!(events[0]["data"]["axis"], "x");
        assert_eq!(events[0]["data"]["value"], keymap::tablet(0, 4));
        assert_eq!(events[1]["data"]["value"], keymap::tablet(1, 2));
        assert_eq!(events[2]["data"]["button"], "right");
        assert_eq!(events[3]["data"]["key"]["data"], "ret");
        assert_eq!(events[4]["data"]["button"], "wheel-up");
        assert_eq!(events.len(), 6);
        let off = Inner::events(&[Action::Move { x: 4, y: 0 }], (4, 2)).unwrap_err();
        assert_eq!(off.code, ErrorCode::InvalidArgument);
    }
}

/// Presses the space bar now and then for a while, for the boot loader of Microsoft's disc, which
/// otherwise waits for a key and then boots something else. Windows' setup, which takes over
/// soon after, has nothing that a space does anything to but its Cancel button, which a space
/// presses and which asks whether to quit: so the keys stop as soon as the screen shows Setup's
/// blue, whenever that is, rather than when a fixed time is up.
fn press_keys(inner: &Inner) {
    let deadline = Instant::now() + KEYS_FOR;
    let mut pressed = 0u32;
    while Instant::now() < deadline && !inner.state.lock().unwrap().ended {
        // A connection for each key: QMP serves one at a time, and a stop shouldn't wait.
        if let Ok(mut qmp) = Qmp::connect(&inner.qmp) {
            _ = qmp.execute(
                "send-key",
                json!({ "keys": [{ "type": "qcode", "data": "spc" }] }),
            );
        }
        pressed += 1;
        // A look at the screen now and then: a QEMU that can't dump it leaves the time to stop it.
        if pressed.is_multiple_of(4)
            && inner
                .frame(&mut Desk::default())
                .is_ok_and(|frame| is_setup_screen(&frame.rgb))
        {
            return;
        }
        std::thread::sleep(KEY_INTERVAL);
    }
}

/// Whether a picture is mostly the blue that Windows' Setup draws on, which the boot loader
/// before it never does.
fn is_setup_screen(rgb: &[u8]) -> bool {
    let pixels = rgb.len() / 3;
    if pixels == 0 {
        return false;
    }
    let blue = rgb
        .as_chunks::<3>()
        .0
        .iter()
        .step_by(7)
        .filter(|pixel| pixel[0] < 40 && (60..130).contains(&pixel[1]) && pixel[2] > 110)
        .count();
    blue * 7 * 2 > pixels
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ConsoleEnd;

    #[test]
    fn setup_is_the_screen_that_is_mostly_blue() {
        let picture = |pixel: [u8; 3], count: usize| pixel.repeat(count);
        // The blue of Windows' Setup, and the black of a boot loader's prompt.
        assert!(is_setup_screen(&picture([0, 90, 158], 4000)));
        assert!(!is_setup_screen(&picture([0, 0, 0], 4000)));
        let mut mixed = picture([0, 0, 0], 3000);
        mixed.extend(picture([0, 90, 158], 1000));
        assert!(!is_setup_screen(&mixed));
        assert!(!is_setup_screen(&[]));
    }
    use crate::store::{GuestOs, Install};

    fn spec(install: bool) -> Spec {
        let (input, output) = UnixStream::pair().unwrap();
        Spec {
            os: GuestOs::Windows,
            gui: false,
            provisioning: None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            bootstrap_network: None,
            id: "0123456789abcdef0123456789abcdef".into(),
            cpus: 4,
            memory: 8 << 30,
            disk: DiskAttachment::Network("nbd+unix:///disk?socket=/tmp/a%2Cb/disk.sock".into()),
            seed: install.then(|| PathBuf::from("/m/seed.iso")),
            install: install.then(|| Install {
                iso: "/isos/Win11.iso".into(),
                drivers: "/cache/virtio-win.iso".into(),
            }),
            mac_address: "02:00:00:00:00:01".into(),
            directory: "/m".into(),
            console: ConsoleEnd {
                input: input.into(),
                output: output.into(),
            },
            nested: false,
            shares: Vec::new(),
        }
    }

    fn layout() -> Layout {
        Layout {
            qmp: "/m/qmp.sock".into(),
            agent: "/m,x/agent.sock".into(),
            pid_file: "/m/qemu.pid".into(),
            variables: "/m/efi-vars.fd".into(),
        }
    }

    fn qemu() -> Qemu {
        Qemu {
            program: "/q/qemu".into(),
            firmware: "/q/code.fd".into(),
            variables: "/q/vars.fd".into(),
        }
    }

    #[test]
    fn the_disk_comes_from_the_nbd_server_and_paths_are_escaped() {
        let arguments = arguments(&spec(false), &qemu(), &layout()).unwrap();
        let joined = arguments.join(" ");
        assert!(
            joined.contains(r#""server":{"path":"/tmp/a,b/disk.sock","type":"unix"}"#),
            "{joined}"
        );
        assert!(joined.contains("nvme,drive=disk,serial=0123456789abcdef0123,bootindex=0"));
        assert!(joined.contains("socket,id=agent,path=/m,,x/agent.sock,server=on,wait=off"));
        assert!(joined.contains(&format!(
            "virtserialport,chardev=agent,name={}.agent",
            proto::NAME
        )));
        assert!(joined.contains("virtio-net-pci,netdev=network,mac=02:00:00:00:00:01,romfile="));
        assert!(joined.contains("monitor-qmp,id=monitor,chardev=qmp"));
        assert!(joined.contains("-m 8192M") && joined.contains("-smp 4"));
        // Without the installation, no discs.
        assert!(!joined.contains("scsi-cd"));
    }

    #[test]
    fn the_installation_has_its_discs() {
        let arguments = arguments(&spec(true), &qemu(), &layout()).unwrap();
        let discs: Vec<&String> = arguments
            .iter()
            .filter(|argument| argument.starts_with("scsi-cd"))
            .collect();
        assert_eq!(discs.len(), 3);
        // The firmware boots the disc, which it wouldn't look at without a boot index, after
        // the disk, and nothing else.
        assert!(
            arguments
                .iter()
                .any(|argument| argument.starts_with("nvme,") && argument.ends_with(",bootindex=0"))
        );
        assert_eq!(
            arguments
                .iter()
                .filter(|argument| argument.contains("bootindex="))
                .count(),
            2
        );
        assert!(discs.contains(&&"scsi-cd,bus=windows-drive.0,drive=windows,bootindex=1".to_string()));
        let joined = arguments.join(" ");
        for file in ["/isos/Win11.iso", "/cache/virtio-win.iso", "/m/seed.iso"] {
            assert!(joined.contains(file), "{file}");
        }
    }

    #[test]
    fn nbd_urls_are_read() {
        let (export, socket) = nbd_socket("nbd+unix:///disk?socket=/a%20b/c.sock").unwrap();
        assert_eq!(export, "disk");
        assert_eq!(socket, Path::new("/a b/c.sock"));
        assert!(nbd_socket("nbd://host/disk").is_err());
    }
}
