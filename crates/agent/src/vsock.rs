//! Listening on the machine's socket device (virtio-vsock).

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

pub struct Listener(OwnedFd);

fn checked(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

#[cfg(target_os = "macos")]
fn socket_type() -> libc::c_int {
    libc::SOCK_STREAM
}

#[cfg(target_os = "linux")]
fn socket_type() -> libc::c_int {
    libc::SOCK_STREAM | libc::SOCK_CLOEXEC
}

impl Listener {
    /// Listens on `port`, for connections from anywhere.
    pub fn bind(port: u32) -> io::Result<Self> {
        // Safety: plain system calls, with an address that lives through them.
        unsafe {
            let socket = OwnedFd::from_raw_fd(checked(libc::socket(libc::AF_VSOCK, socket_type(), 0))?);
            let mut address: libc::sockaddr_vm = std::mem::zeroed();
            #[cfg(target_os = "macos")]
            {
                checked(libc::fcntl(socket.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC))?;
                address.svm_len = size_of::<libc::sockaddr_vm>() as u8;
            }
            address.svm_family = libc::AF_VSOCK as libc::sa_family_t;
            address.svm_cid = libc::VMADDR_CID_ANY;
            address.svm_port = port;
            checked(libc::bind(
                socket.as_raw_fd(),
                (&raw const address).cast(),
                size_of::<libc::sockaddr_vm>() as libc::socklen_t,
            ))?;
            checked(libc::listen(socket.as_raw_fd(), 64))?;
            Ok(Self(socket))
        }
    }

    /// The next connection, and the machine it comes from: `VMADDR_CID_HOST` for the host.
    pub fn accept(&self) -> io::Result<(UnixStream, u32)> {
        // Safety: an address and its length that live through the call.
        unsafe {
            let mut address: libc::sockaddr_vm = std::mem::zeroed();
            let mut length = size_of::<libc::sockaddr_vm>() as libc::socklen_t;
            let connection = loop {
                #[cfg(target_os = "linux")]
                let fd = libc::accept4(
                    self.0.as_raw_fd(),
                    (&raw mut address).cast(),
                    &mut length,
                    libc::SOCK_CLOEXEC,
                );
                #[cfg(target_os = "macos")]
                let fd = libc::accept(self.0.as_raw_fd(), (&raw mut address).cast(), &mut length);
                match checked(fd) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    other => break other?,
                }
            };
            let connection = OwnedFd::from_raw_fd(connection);
            #[cfg(target_os = "macos")]
            checked(libc::fcntl(
                connection.as_raw_fd(),
                libc::F_SETFD,
                libc::FD_CLOEXEC,
            ))?;
            // A stream socket like any other, for reading, writing and shutting down.
            Ok((UnixStream::from(connection), address.svm_cid))
        }
    }
}
