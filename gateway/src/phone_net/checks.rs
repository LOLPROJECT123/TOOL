//! Which addresses count as private, and which network interfaces TOOL accepts.
//! Pure: nothing here reads or changes the computer.

use std::net::IpAddr;

/// What the system says an interface is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
// Other systems don't read the list.
#[cfg_attr(not(any(windows, target_os = "linux", target_os = "macos")), allow(dead_code))]
pub enum Kind {
    Tunnel,
    Wifi,
    Ethernet,
    Loopback,
    Unknown,
}

/// A route: where it leads and how many leading bits of that count.
pub type Route = (IpAddr, u8);

/// One interface as the system reports it.
#[derive(Debug, Clone)]
#[cfg_attr(not(any(windows, target_os = "linux", target_os = "macos")), allow(dead_code))]
pub struct Interface {
    pub name: String,
    pub kind: Kind,
    pub addresses: Vec<IpAddr>,
    /// The routes through it. `None`: they could not be read.
    pub routes: Option<Vec<Route>>,
}

/// The private ranges [`private_address`] accepts, and the ranges that only
/// reach this computer or its neighbours: loopback, link-local, group and
/// broadcast addresses.
const NOT_PUBLIC: [Route; 12] = [
    (v4(10, 0, 0, 0), 8),
    (v4(172, 16, 0, 0), 12),
    (v4(192, 168, 0, 0), 16),
    (v4(100, 64, 0, 0), 10),
    (v6(0xfc00, 0), 7),
    (v4(127, 0, 0, 0), 8),
    (v6(0, 1), 128),
    (v4(169, 254, 0, 0), 16),
    (v6(0xfe80, 0), 10),
    (v4(224, 0, 0, 0), 4),
    (v6(0xff00, 0), 8),
    (v4(255, 255, 255, 255), 32),
];

const fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
    IpAddr::V4(std::net::Ipv4Addr::new(a, b, c, d))
}

const fn v6(first: u16, last: u16) -> IpAddr {
    IpAddr::V6(std::net::Ipv6Addr::new(first, 0, 0, 0, 0, 0, 0, last))
}

fn bits(address: IpAddr) -> (u128, u32) {
    match address {
        IpAddr::V4(a) => (u32::from(a).into(), 32),
        IpAddr::V6(a) => (a.into(), 128),
    }
}

/// Whether a route leads to any public address, so also when its range is only
/// partly public.
pub fn reaches_public(destination: IpAddr, prefix: u8) -> bool {
    let (destination, width) = bits(destination);
    !NOT_PUBLIC.iter().any(|(range, range_prefix)| {
        let (range, range_width) = bits(*range);
        width == range_width
            && prefix >= *range_prefix
            && (destination ^ range) >> (width - u32::from(*range_prefix)) == 0
    })
}

/// Whether traffic to public addresses can go through this interface. Its
/// route to its own address does not count.
pub fn carries_other_traffic(interface: &Interface) -> Option<bool> {
    let routes = interface.routes.as_ref()?;
    Some(routes.iter().any(|(destination, prefix)| {
        let own = u32::from(*prefix) == bits(*destination).1 && interface.addresses.contains(destination);
        !own && reaches_public(*destination, *prefix)
    }))
}

/// The routes through the interface numbered by `indexes` (0: no number).
/// `None` when the table was not read or the interface has no number.
#[cfg_attr(not(any(windows, target_os = "linux", target_os = "macos")), allow(dead_code))]
pub fn routes_of(table: Option<&[(u32, IpAddr, u8)]>, indexes: &[u32]) -> Option<Vec<Route>> {
    if indexes.iter().all(|i| *i == 0) {
        return None;
    }
    let through = |index: &u32| *index != 0 && indexes.contains(index);
    Some(table?.iter().filter(|(i, ..)| through(i)).map(|(_, d, p)| (*d, *p)).collect())
}

/// `Ok` for a private address, otherwise why not. An IPv4 address written as
/// IPv6 is refused whatever it holds.
pub fn private_address(address: IpAddr) -> Result<(), &'static str> {
    if matches!(address, IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some()) {
        return Err("an IPv4 address written as IPv6");
    }
    if address.is_unspecified() {
        return Err("no particular address");
    }
    if address.is_loopback() {
        return Err("an address for this computer only");
    }
    if address.is_multicast() {
        return Err("a group address");
    }
    let (private, link_local) = match address {
        IpAddr::V4(v4) => {
            if v4.is_broadcast() {
                return Err("a broadcast address");
            }
            let [first, second, ..] = v4.octets();
            // 100.64.0.0/10 is the shared range private networks hand out.
            let shared = first == 100 && (64..128).contains(&second);
            (v4.is_private() || shared, v4.is_link_local())
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            (first & 0xfe00 == 0xfc00, first & 0xffc0 == 0xfe80)
        }
    };
    if link_local {
        Err("a link-local address")
    } else if private {
        Ok(())
    } else {
        Err("a public address")
    }
}

/// The addresses TOOL accepts on this interface, or why it accepts none.
pub fn accepted(interface: &Interface) -> Result<Vec<IpAddr>, String> {
    let refuse = |why: &str| Err(why.to_string());
    match interface.kind {
        Kind::Tunnel => {}
        Kind::Wifi => return refuse("This is Wi-Fi. Only a private network's tunnel is accepted."),
        Kind::Ethernet => return refuse("This is Ethernet. Only a private network's tunnel is accepted."),
        Kind::Loopback => return refuse("This stays inside this computer."),
        Kind::Unknown => return refuse("TOOL can't tell what kind of interface this is."),
    }
    match carries_other_traffic(interface) {
        Some(false) => {}
        Some(true) => return refuse("This computer's traffic to public addresses can go through it."),
        None => return refuse("TOOL can't tell whether other traffic goes through it."),
    }
    let private: Vec<IpAddr> = interface.addresses.iter().copied().filter(|a| private_address(*a).is_ok()).collect();
    if private.is_empty() {
        let why = interface.addresses.first().and_then(|a| private_address(*a).err());
        return Err(match why {
            Some(why) => format!("It has no private address; the first one is {why}."),
            None => "It has no address.".to_string(),
        });
    }
    Ok(private)
}
