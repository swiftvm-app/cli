//! What a Windows guest is and how it is doing, and its clock.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::ptr::{null, null_mut};

use proto::agent::{Address, GuestInfo};
use proto::{Error, ErrorCode};
use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS, FILETIME, SYSTEMTIME};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::SystemInformation::SetSystemTime;
use windows_sys::Win32::System::Time::FileTimeToSystemTime;

use crate::windows::{text, wide};

/// Where Windows says which it is.
const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
/// 100-nanosecond intervals from 1601, where Windows' time starts, to 1970.
const FROM_1601: u64 = 116_444_736_000_000_000;

/// The guest's clock, in nanoseconds since 1970.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos() as u64)
}

pub fn set_clock(nanoseconds: u64) -> Result<(), Error> {
    let intervals = nanoseconds / 100 + FROM_1601;
    let time = FILETIME {
        dwLowDateTime: intervals as u32,
        dwHighDateTime: (intervals >> 32) as u32,
    };
    // Safety: plain data, which zero bytes make a valid one.
    let mut system: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // Safety: valid pointers to both. SetSystemTime takes UTC, and enables the privilege that
    // it needs, which SYSTEM has.
    let set = unsafe { FileTimeToSystemTime(&time, &mut system) != 0 && SetSystemTime(&system) != 0 };
    if !set {
        let error = std::io::Error::last_os_error();
        return Err(Error::new(
            ErrorCode::Io,
            format!("Couldn't set the clock: {error}."),
        ));
    }
    Ok(())
}

pub fn info() -> GuestInfo {
    let build = registry_text("CurrentBuildNumber");
    GuestInfo {
        agent: env!("CARGO_PKG_VERSION").to_string(),
        host_name: std::env::var("COMPUTERNAME").unwrap_or_default(),
        system: system_name(build.as_deref()),
        kernel: format!(
            "{}.{}.{}.{}",
            registry_number("CurrentMajorVersionNumber").unwrap_or(10),
            registry_number("CurrentMinorVersionNumber").unwrap_or(0),
            build.as_deref().unwrap_or("0"),
            registry_number("UBR").unwrap_or(0),
        ),
        arch: std::env::consts::ARCH.to_string(),
        addresses: addresses(),
        // The task scheduler starts the agent once Windows has started.
        booted: true,
        setup: None,
    }
}

/// `Windows 11 Pro 24H2`. The registry says Windows 10 on Windows 11, whose builds start at 22000.
fn system_name(build: Option<&str>) -> Option<String> {
    let mut name = registry_text("ProductName")?;
    if build
        .and_then(|build| build.parse::<u32>().ok())
        .is_some_and(|build| build >= 22000)
    {
        name = name.replacen("Windows 10", "Windows 11", 1);
    }
    if let Some(version) = registry_text("DisplayVersion") {
        name = format!("{name} {version}");
    }
    Some(name)
}

/// A value of [`CURRENT_VERSION`] of `kind`, as `size` bytes in `buffer`, or the size it needs.
fn registry_value(name: &str, kind: u32, buffer: &mut [u16]) -> Option<u32> {
    let (key, name) = (wide(CURRENT_VERSION), wide(name));
    let mut size = (buffer.len() * 2) as u32;
    let data = if buffer.is_empty() {
        null_mut()
    } else {
        buffer.as_mut_ptr().cast()
    };
    // Safety: names that end in a zero, and a buffer of `size` bytes, or none.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            kind,
            null_mut(),
            data,
            &mut size,
        )
    };
    (status == ERROR_SUCCESS).then_some(size)
}

fn registry_text(name: &str) -> Option<String> {
    let size = registry_value(name, RRF_RT_REG_SZ, &mut [])?;
    let mut buffer = vec![0u16; (size as usize).div_ceil(2) + 1];
    let size = registry_value(name, RRF_RT_REG_SZ, &mut buffer)?;
    let text = String::from_utf16_lossy(&buffer[..size as usize / 2]);
    let text = text.trim_end_matches('\0').trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn registry_number(name: &str) -> Option<u32> {
    let mut buffer = [0u16; 2];
    registry_value(name, RRF_RT_REG_DWORD, &mut buffer)?;
    Some(u32::from(buffer[0]) | u32::from(buffer[1]) << 16)
}

/// An address that is of use beyond its own link.
fn reachable(address: &IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => !address.is_loopback() && !address.is_link_local(),
        IpAddr::V6(address) => !address.is_loopback() && address.segments()[0] & 0xffc0 != 0xfe80,
    }
}

fn addresses() -> Vec<Address> {
    let mut found = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    // In eights, for the alignment of what is written in it.
    let mut buffer = vec![0u64; 2048];
    let status = loop {
        let mut size = (buffer.len() * 8) as u32;
        // Safety: a buffer of `size` bytes.
        let status = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC as u32,
                flags,
                null(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != ERROR_BUFFER_OVERFLOW {
            break status;
        }
        buffer.resize((size as usize).div_ceil(8), 0);
    };
    if status != ERROR_SUCCESS {
        return found;
    }
    let mut adapter = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // Safety: the list that GetAdaptersAddresses wrote in `buffer`, whose pointers point into it.
    unsafe {
        while let Some(current) = adapter.as_ref() {
            adapter = current.Next;
            if current.OperStatus != IfOperStatusUp {
                continue;
            }
            let interface = text(current.FriendlyName);
            let mut unicast = current.FirstUnicastAddress;
            while let Some(entry) = unicast.as_ref() {
                unicast = entry.Next;
                let socket = entry.Address.lpSockaddr.cast::<u8>().cast_const();
                if socket.is_null() {
                    continue;
                }
                // The family, then the port, then the address: after the flow label for IPv6.
                let family = u16::from_ne_bytes([*socket, *socket.add(1)]);
                let address = match family {
                    AF_INET => {
                        let bytes: [u8; 4] = std::slice::from_raw_parts(socket.add(4), 4).try_into().unwrap();
                        IpAddr::V4(Ipv4Addr::from(bytes))
                    }
                    AF_INET6 => {
                        let bytes: [u8; 16] =
                            std::slice::from_raw_parts(socket.add(8), 16).try_into().unwrap();
                        IpAddr::V6(Ipv6Addr::from(bytes))
                    }
                    _ => continue,
                };
                if reachable(&address) {
                    found.push(Address {
                        interface: interface.clone(),
                        address: address.to_string(),
                    });
                }
            }
        }
    }
    found
}
