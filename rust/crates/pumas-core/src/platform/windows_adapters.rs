//! The addresses of every network adapter that is up on Windows.
//!
//! `sysinfo` leaves out adapters without a hardware address there, and with
//! them loopback and most VPNs.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, ERROR_SUCCESS};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6, SOCKET_ADDRESS,
};

/// One address of an adapter that is up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterAddress {
    /// The adapter's name as Windows shows it, such as `Wi-Fi`.
    pub adapter: String,
    pub address: IpAddr,
    /// The length of the subnet's prefix.
    pub prefix: u8,
}

/// Every address of the adapters that are up.
#[allow(unsafe_code)]
pub fn adapter_addresses() -> io::Result<Vec<AdapterAddress>> {
    // The size Microsoft recommends to start with.
    let mut size = 15 * 1024_u32;
    let mut buffer = Vec::new();
    let mut code = ERROR_BUFFER_OVERFLOW;
    // An adapter can appear between two calls.
    for _ in 0..5 {
        buffer = vec![0_u64; (size as usize).div_ceil(size_of::<u64>())];
        // SAFETY: `buffer` is writable, aligned to 8 bytes as the structures
        // need, and holds at least `size` bytes; `size` is a writable in/out
        // length.
        code = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC),
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                std::ptr::null(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if code != ERROR_BUFFER_OVERFLOW {
            break;
        }
    }
    match code {
        ERROR_SUCCESS => {}
        ERROR_NO_DATA => return Ok(Vec::new()),
        code => return Err(io::Error::from_raw_os_error(code as i32)),
    }
    let mut addresses = Vec::new();
    let mut next: *const IP_ADAPTER_ADDRESSES_LH = buffer.as_ptr().cast();
    // SAFETY: the call succeeded, so `next` starts a list of structures that
    // Windows wrote into `buffer`, which outlives this loop. Its pointers are
    // null at the end of a list, and otherwise point into the same buffer.
    while let Some(adapter) = unsafe { next.as_ref() } {
        next = adapter.Next;
        if adapter.OperStatus != IfOperStatusUp {
            continue;
        }
        // SAFETY: as above; Windows ends the name with a zero.
        let name = unsafe { wide_string(adapter.FriendlyName) };
        let mut unicast = adapter.FirstUnicastAddress.cast_const();
        // SAFETY: as above.
        while let Some(entry) = unsafe { unicast.as_ref() } {
            unicast = entry.Next;
            // SAFETY: as above; the entry's socket address is in the buffer.
            if let Some(address) = unsafe { ip_address(&entry.Address) } {
                addresses.push(AdapterAddress {
                    adapter: name.clone(),
                    address,
                    prefix: entry.OnLinkPrefixLength,
                });
            }
        }
    }
    Ok(addresses)
}

/// # Safety
///
/// `text` is null or points to UTF-16 that ends with a zero.
#[allow(unsafe_code)]
unsafe fn wide_string(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    let mut length = 0;
    // SAFETY: every unit up to the zero is readable, as the caller promises.
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: the loop above read these `length` units.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) })
}

/// # Safety
///
/// `address` points to a socket address of the length it states, or is null.
#[allow(unsafe_code)]
unsafe fn ip_address(address: &SOCKET_ADDRESS) -> Option<IpAddr> {
    let length = usize::try_from(address.iSockaddrLength).ok()?;
    // SAFETY: the caller promises a readable socket address, which starts
    // with its family.
    let family = unsafe { address.lpSockaddr.as_ref() }?.sa_family;
    if family == AF_INET && length >= size_of::<SOCKADDR_IN>() {
        // SAFETY: the family and the length say that this is a SOCKADDR_IN,
        // and every bit pattern of its address is an IPv4 address.
        let bits = unsafe {
            (*address.lpSockaddr.cast::<SOCKADDR_IN>())
                .sin_addr
                .S_un
                .S_addr
        };
        Some(Ipv4Addr::from(bits.to_ne_bytes()).into())
    } else if family == AF_INET6 && length >= size_of::<SOCKADDR_IN6>() {
        // SAFETY: as above, for a SOCKADDR_IN6.
        let bytes = unsafe {
            (*address.lpSockaddr.cast::<SOCKADDR_IN6>())
                .sin6_addr
                .u
                .Byte
        };
        Some(Ipv6Addr::from(bytes).into())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_is_listed_with_its_name_and_subnet() {
        let addresses = adapter_addresses().unwrap();
        let loopback = addresses
            .iter()
            .find(|entry| entry.address == IpAddr::from([127, 0, 0, 1]))
            .unwrap_or_else(|| panic!("{addresses:?}"));
        assert!(!loopback.adapter.is_empty());
        assert_eq!(loopback.prefix, 8);
    }
}
