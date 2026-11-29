//! The first SSH login goes over an Ethernet socket pair attached only to this VM. IPv6
//! link-local addressing needs no DHCP server, routes or host networking privileges.

use std::io::{self, Read, Write};
use std::net::{Ipv6Addr, Shutdown};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, EthernetFrame, EthernetProtocol, IpCidr, Ipv6Packet};

use crate::{Context, Error, ErrorCode, Result};

const MTU: usize = 1514; // Ethernet header plus a 1500-byte IP packet.
const HOST: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);

struct Ethernet {
    wire: UnixDatagram,
    buffer: [u8; MTU],
    peer: Option<Ipv6Addr>,
}

struct Frame<'a>(&'a [u8]);
impl RxToken for Frame<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, read: F) -> R {
        read(self.0)
    }
}

struct Transmit<'a>(&'a UnixDatagram);
impl TxToken for Transmit<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, write: F) -> R {
        let mut frame = [0; MTU];
        let result = write(&mut frame[..len]);
        // A full datagram queue drops a frame. TCP handles retransmission.
        _ = self.0.send(&frame[..len]);
        result
    }
}

impl Device for Ethernet {
    type RxToken<'a> = Frame<'a>;
    type TxToken<'a> = Transmit<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Frame<'_>, Transmit<'_>)> {
        let size = self.wire.recv(&mut self.buffer).ok()?;
        let bytes = &self.buffer[..size];
        if let Ok(frame) = EthernetFrame::new_checked(bytes)
            && frame.ethertype() == EthernetProtocol::Ipv6
            && let Ok(packet) = Ipv6Packet::new_checked(frame.payload())
            && packet.src_addr().is_unicast_link_local()
        {
            self.peer = Some(packet.src_addr());
        }
        Some((Frame(bytes), Transmit(&self.wire)))
    }

    fn transmit(&mut self, _: Instant) -> Option<Transmit<'_>> {
        Some(Transmit(&self.wire))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.max_transmission_unit = MTU;
        caps
    }
}

pub(crate) struct Link {
    device: Ethernet,
    interface: Interface,
    started: std::time::Instant,
    port: u16,
    path: PathBuf,
}

impl Link {
    pub fn new(directory: &Path) -> Result<(Self, OwnedFd)> {
        let owner = std::fs::metadata(directory).at("inspect", directory)?;
        // Safety: geteuid has no preconditions. The SSH proxy and pending credentials are
        // accessed relative to this same directory by the runner and its child.
        if owner.uid() != unsafe { libc::geteuid() } || owner.mode() & 0o077 != 0 {
            return Err(Error::new(
                ErrorCode::Io,
                "Unattended setup requires a machine directory owned by this user with permissions 0700.",
            ));
        }
        let (wire, guest) = UnixDatagram::pair().context("create the private guest network")?;
        wire.set_nonblocking(true)
            .context("configure the guest network")?;
        let mut device = Ethernet {
            wire,
            buffer: [0; MTU],
            peer: None,
        };
        let mut config = Config::new(EthernetAddress([2, 0, 0, 0, 0, 1]).into());
        config.random_seed = u64::from_str_radix(&crate::random_hex(8)?, 16).expect("eight hex bytes");
        let mut interface = Interface::new(config, &mut device, Instant::ZERO);
        interface.update_ip_addrs(|addresses| addresses.push(IpCidr::new(HOST.into(), 64)).unwrap());
        let path = directory.join("bootstrap.sock");
        // The machine lock excludes an earlier runner. Its socket can survive an abrupt exit.
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            result => result.at("remove", &path)?,
        }
        Ok((
            Self {
                device,
                interface,
                started: std::time::Instant::now(),
                port: 49152,
                path,
            },
            guest.into(),
        ))
    }

    fn poll(&mut self, sockets: &mut SocketSet<'_>) {
        let now = Instant::from_millis(self.started.elapsed().as_millis() as i64);
        self.interface.poll(now, &mut self.device, sockets);
    }

    pub fn ssh(&mut self) -> Result<Connection<'_>> {
        let mut sockets = SocketSet::new(Vec::new());
        self.poll(&mut sockets);
        let peer = self
            .device
            .peer
            .ok_or_else(|| Error::new(ErrorCode::Guest, "The Mac guest's private network is starting."))?;
        let buffer = || tcp::SocketBuffer::new(vec![0; 64 * 1024]);
        let mut socket = tcp::Socket::new(buffer(), buffer());
        socket
            .connect(self.interface.context(), (peer, 22), self.port)
            .map_err(|e| Error::new(ErrorCode::Guest, format!("Could not connect to the guest: {e}")))?;
        self.port = self.port.checked_add(1).unwrap_or(49152);
        let handle = sockets.add(socket);
        let listener = UnixListener::bind(&self.path).at("listen", &self.path)?;
        let connection = Connection {
            link: self,
            listener,
            client: None,
            sent_eof: false,
            sockets,
            handle,
        };
        connection
            .listener
            .set_nonblocking(true)
            .context("configure the SSH proxy")?;
        Ok(connection)
    }
}

/// OpenSSH's ProxyCommand connects once to this socket in the private machine directory.
pub(crate) struct Connection<'a> {
    link: &'a mut Link,
    listener: UnixListener,
    client: Option<UnixStream>,
    sent_eof: bool,
    sockets: SocketSet<'static>,
    handle: SocketHandle,
}

impl Connection<'_> {
    pub fn path(&self) -> &Path {
        &self.link.path
    }

    pub fn poll(&mut self) -> io::Result<()> {
        self.link.poll(&mut self.sockets);
        if self.client.is_none() {
            match self.listener.accept() {
                Ok((client, _)) => {
                    client.set_nonblocking(true)?;
                    self.client = Some(client);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        let client = self.client.as_mut().expect("accepted above");
        let socket = self.sockets.get_mut::<tcp::Socket>(self.handle);
        if socket.can_send() {
            let result = socket
                .send(|buffer| {
                    let read = client.read(buffer);
                    (read.as_ref().copied().unwrap_or(0), read)
                })
                .expect("can send");
            match result {
                Ok(0) => socket.close(),
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(e) => return Err(e),
            }
        }
        if socket.can_recv() {
            let result = socket
                .recv(|buffer| {
                    let written = client.write(buffer);
                    (written.as_ref().copied().unwrap_or(0), written)
                })
                .expect("can receive");
            match result {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                result => {
                    result?;
                }
            }
        }
        if !self.sent_eof && !socket.may_recv() && socket.state() != tcp::State::SynSent {
            match client.shutdown(Shutdown::Write) {
                Err(error) if error.kind() == io::ErrorKind::NotConnected => (),
                result => result?,
            }
            self.sent_eof = true;
        }
        Ok(())
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        self.sockets.get_mut::<tcp::Socket>(self.handle).abort();
        self.link.poll(&mut self.sockets);
        _ = std::fs::remove_file(&self.link.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn ssh_uses_only_its_vm_and_forwards_both_streams_through_eof() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let directory =
            Path::new("/private/tmp").join(format!("private-link-{}", crate::random_hex(4).unwrap()));
        std::fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(Link::new(&directory).is_err());
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (mut link, guest_end) = Link::new(&directory).unwrap();
        assert!(link.ssh().is_err());
        let wire = UnixDatagram::from(guest_end);
        wire.set_nonblocking(true).unwrap();
        let mut guest = Ethernet {
            wire,
            buffer: [0; MTU],
            peer: None,
        };
        let peer = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2);
        let mut interface = Interface::new(
            Config::new(EthernetAddress([2, 0, 0, 0, 0, 2]).into()),
            &mut guest,
            Instant::ZERO,
        );
        interface.update_ip_addrs(|addrs| addrs.push(IpCidr::new(peer.into(), 64)).unwrap());
        let buffer = || tcp::SocketBuffer::new(vec![0; 8192]);
        let mut announce = tcp::Socket::new(buffer(), buffer());
        announce.connect(interface.context(), (HOST, 9), 50000).unwrap();
        let mut guest_sockets = SocketSet::new(Vec::new());
        guest_sockets.add(announce);
        let mut server = tcp::Socket::new(buffer(), buffer());
        server.listen(22).unwrap();
        let server = guest_sockets.add(server);
        interface.poll(Instant::ZERO, &mut guest, &mut guest_sockets);

        let mut connection = link.ssh().unwrap();
        let mut client = UnixStream::connect(connection.path()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let data: Vec<_> = (0..160_000).map(|i| (i % 241) as u8).collect();
        let request = data.clone();
        let local = std::thread::spawn(move || {
            client.write_all(&request).unwrap();
            client.shutdown(Shutdown::Write).unwrap();
            let mut reply = Vec::new();
            client.read_to_end(&mut reply).unwrap();
            reply
        });
        let started = std::time::Instant::now();
        let mut received = Vec::new();
        let mut sent = 0;
        while !local.is_finished() {
            assert!(started.elapsed() < Duration::from_secs(5));
            let time = Instant::from_millis(started.elapsed().as_millis() as i64);
            interface.poll(time, &mut guest, &mut guest_sockets);
            let socket = guest_sockets.get_mut::<tcp::Socket>(server);
            if socket.can_recv() {
                socket
                    .recv(|part| {
                        received.extend_from_slice(part);
                        (part.len(), ())
                    })
                    .unwrap();
            }
            if received.len() == data.len() && socket.can_send() {
                sent += socket.send_slice(&received[sent..]).unwrap();
                if sent == received.len() {
                    socket.close();
                }
            }
            connection.poll().unwrap();
            std::thread::yield_now();
        }
        assert_eq!(received, data);
        assert_eq!(local.join().unwrap(), data);
        drop(connection);
        assert!(!link.path.exists());
        std::fs::remove_dir_all(directory).unwrap();
    }
}
