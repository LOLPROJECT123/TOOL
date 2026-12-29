//! A read-only list of this computer's network interfaces. No program is
//! started and no setting is changed.

use super::checks::Interface;
#[cfg(windows)]
use super::checks::{routes_of, Kind};

#[cfg(not(windows))]
pub fn read() -> Result<Vec<Interface>, String> {
    Err("TOOL can't tell what network interfaces this system has.".into())
}

/// What a Windows interface type number stands for. `raw_ip`: it carries IP
/// packets with no link layer, as WireGuard and similar adapters do.
#[cfg(windows)]
fn kind_of(interface_type: u32, raw_ip: bool) -> Kind {
    use windows::Win32::NetworkManagement::IpHelper as ip;
    match interface_type {
        ip::IF_TYPE_TUNNEL => Kind::Tunnel,
        ip::IF_TYPE_PROP_VIRTUAL if raw_ip => Kind::Tunnel,
        ip::IF_TYPE_IEEE80211 => Kind::Wifi,
        ip::IF_TYPE_ETHERNET_CSMACD => Kind::Ethernet,
        ip::IF_TYPE_SOFTWARE_LOOPBACK => Kind::Loopback,
        _ => Kind::Unknown,
    }
}

/// Whether the interface carries IP packets with no link layer. Not known
/// counts as no.
#[cfg(windows)]
fn raw_ip(luid: windows::Win32::NetworkManagement::Ndis::NET_LUID_LH) -> bool {
    use windows::Win32::NetworkManagement::{IpHelper as ip, Ndis};
    // SAFETY: the row is all numbers and arrays, so zero is a valid start, and
    // the system fills it for the interface named by `InterfaceLuid`.
    unsafe {
        let mut row: ip::MIB_IF_ROW2 = std::mem::zeroed();
        row.InterfaceLuid = luid;
        ip::GetIfEntry2(&mut row).0 == 0 && row.MediaType == Ndis::NdisMediumIP
    }
}

/// Every route: the interface's number, where it leads and its prefix.
#[cfg(windows)]
fn route_table() -> Option<Vec<(u32, std::net::IpAddr, u8)>> {
    use windows::Win32::NetworkManagement::IpHelper as ip;
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC};
    let mut table: *mut ip::MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
    // SAFETY: on success the system fills `table`, which is freed below.
    unsafe {
        if ip::GetIpForwardTable2(AF_UNSPEC, &mut table).0 != 0 || table.is_null() {
            return None;
        }
        // The rows run past the one-element array the type declares.
        let first = std::ptr::addr_of!((*table).Table).cast::<ip::MIB_IPFORWARD_ROW2>();
        let rows = std::slice::from_raw_parts(first, (*table).NumEntries as usize);
        let found = rows
            .iter()
            .map(|row| {
                let to = &row.DestinationPrefix.Prefix;
                let destination = if to.si_family == AF_INET {
                    std::net::IpAddr::from(to.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes())
                } else if to.si_family == AF_INET6 {
                    std::net::IpAddr::from(to.Ipv6.sin6_addr.u.Byte)
                } else {
                    return None;
                };
                Some((row.InterfaceIndex, destination, row.DestinationPrefix.PrefixLength))
            })
            // A row of another family means the table can't be relied on.
            .collect();
        ip::FreeMibTable(table as *const _);
        found
    }
}

#[cfg(windows)]
pub fn read() -> Result<Vec<Interface>, String> {
    use windows::Win32::NetworkManagement::IpHelper as ip;
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};
    const BUFFER_TOO_SMALL: u32 = 111;
    let flags = ip::GAA_FLAG_SKIP_ANYCAST | ip::GAA_FLAG_SKIP_MULTICAST | ip::GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 32 * 1024;
    // u64 keeps the buffer aligned for the records the system writes into it.
    let mut buffer: Vec<u64> = Vec::new();
    let mut code = BUFFER_TOO_SMALL;
    for _ in 0..3 {
        buffer.resize((size as usize).div_ceil(8), 0);
        let first = buffer.as_mut_ptr().cast::<ip::IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `first` points at `size` writable bytes.
        code = unsafe { ip::GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(first), &mut size) };
        if code != BUFFER_TOO_SMALL {
            break;
        }
    }
    if code != 0 {
        return Err(format!("Windows did not give the list of interfaces (error {code})."));
    }
    let table = route_table();
    let mut found = Vec::new();
    let mut next = buffer.as_ptr().cast::<ip::IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: the system wrote a linked list into `buffer`; every pointer in it
    // is null or points inside that buffer, which lives until the end.
    unsafe {
        while let Some(adapter) = next.as_ref() {
            let mut addresses = Vec::new();
            let mut unicast = adapter.FirstUnicastAddress;
            while let Some(entry) = unicast.as_ref() {
                let raw = entry.Address.lpSockaddr;
                if !raw.is_null() && (*raw).sa_family == AF_INET {
                    let v4 = &*raw.cast::<SOCKADDR_IN>();
                    addresses.push(std::net::IpAddr::from(v4.sin_addr.S_un.S_addr.to_ne_bytes()));
                } else if !raw.is_null() && (*raw).sa_family == AF_INET6 {
                    let v6 = &*raw.cast::<SOCKADDR_IN6>();
                    addresses.push(std::net::IpAddr::from(v6.sin6_addr.u.Byte));
                }
                unicast = entry.Next;
            }
            let indexes = [adapter.Anonymous1.Anonymous.IfIndex, adapter.Ipv6IfIndex];
            found.push(Interface {
                name: adapter.FriendlyName.to_string().unwrap_or_else(|_| "(unnamed)".into()),
                kind: kind_of(adapter.IfType, raw_ip(adapter.Luid)),
                addresses,
                routes: routes_of(table.as_deref(), &indexes),
            });
            next = adapter.Next;
        }
    }
    Ok(found)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_type_numbers() {
        assert_eq!(kind_of(131, false), Kind::Tunnel);
        assert_eq!(kind_of(53, true), Kind::Tunnel);
        assert_eq!(kind_of(53, false), Kind::Unknown);
        assert_eq!(kind_of(71, true), Kind::Wifi);
        assert_eq!(kind_of(6, true), Kind::Ethernet);
        assert_eq!(kind_of(24, false), Kind::Loopback);
        assert_eq!(kind_of(23, true), Kind::Unknown);
        assert_eq!(kind_of(243, true), Kind::Unknown);
    }

    /// Reads this computer's list once. No address is asserted or printed.
    #[test]
    fn the_real_list_can_be_read() {
        let list = read().unwrap();
        assert!(list.iter().any(|i| i.kind == Kind::Loopback));
        assert!(list.iter().any(|i| i.routes.is_some()));
        // The loopback interface's own routes, which a wrong reading of the
        // table's rows would lose.
        let loopback = |to: &std::net::IpAddr| matches!(to, std::net::IpAddr::V4(a) if a.octets()[0] == 127);
        assert!(list.iter().any(|i| {
            let through = i.routes.as_deref().unwrap_or_default();
            i.kind == Kind::Loopback && through.iter().any(|(to, _)| loopback(to))
        }));
    }
}
