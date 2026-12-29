//! Reading what Linux and macOS answer about interfaces and routes. Pure, so
//! it is tested on every system.
// Each system calls only its own part.
#![allow(dead_code)]

use super::checks::{reaches_public, Kind};
use std::net::IpAddr;

/// A route: the interface's number, where it leads and its prefix.
type Entry = (u32, IpAddr, u8);

/// Netlink: the end of a list.
const DONE: u16 = 3;
const NEW_ROUTE: u16 = 24;
/// The kernel's list changed while it was being sent.
const INTERRUPTED: u16 = 0x10;

fn number<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at + N)?.try_into().ok()
}

fn aligned(length: usize) -> usize {
    (length + 3) & !3
}

/// What `/sys/class/net/<name>` says an interface is. `tun`: it has a
/// `tun_flags` file.
pub fn linux_kind(type_number: Option<&str>, wireless: bool, tun: bool, uevent: &str) -> Kind {
    let wireguard = uevent.lines().any(|line| line == "DEVTYPE=wireguard");
    match type_number.map(str::trim) {
        // No link layer. Mobile modems have none either, so tun or WireGuard
        // must be said too.
        Some("65534") if tun || wireguard => Kind::Tunnel,
        Some("772") => Kind::Loopback,
        Some("1") if wireless => Kind::Wifi,
        Some("1") => Kind::Ethernet,
        _ => Kind::Unknown,
    }
}

/// One netlink answer. Adds the ordinary routes of every table. `Some(true)`:
/// the list is complete. `None`: it can't be relied on.
pub fn linux_routes(mut bytes: &[u8], found: &mut Vec<Entry>) -> Option<bool> {
    while !bytes.is_empty() {
        let length = u32::from_ne_bytes(number(bytes, 0)?) as usize;
        let kind = u16::from_ne_bytes(number(bytes, 4)?);
        let flags = u16::from_ne_bytes(number(bytes, 6)?);
        let body = bytes.get(16..length)?;
        if flags & INTERRUPTED != 0 {
            return None;
        }
        match kind {
            // The end carries an error number: negative, the list broke off.
            DONE => return (i32::from_ne_bytes(number(body, 0)?) >= 0).then_some(true),
            NEW_ROUTE => linux_route(body, found)?,
            _ => return None,
        }
        bytes = bytes.get(aligned(length)..).unwrap_or_default();
    }
    Some(false)
}

fn linux_route(body: &[u8], found: &mut Vec<Entry>) -> Option<()> {
    let [family, prefix, _, _, _, _, _, route_type] = number(body, 0)?;
    // IPv4 or IPv6, an ordinary (unicast) route.
    if !matches!(family, 2 | 10) || route_type != 1 {
        return Some(());
    }
    // Without a destination the route is for every address.
    let mut destination = if family == 2 { IpAddr::from([0; 4]) } else { IpAddr::from([0; 16]) };
    let mut through = Vec::new();
    let mut rest = body.get(12..)?;
    while !rest.is_empty() {
        let length = u16::from_ne_bytes(number(rest, 0)?) as usize;
        let value = rest.get(4..length)?;
        match u16::from_ne_bytes(number(rest, 2)?) {
            // Where the route leads.
            1 if family == 2 => destination = IpAddr::from(number::<4>(value, 0)?),
            1 => destination = IpAddr::from(number::<16>(value, 0)?),
            // The interface the route goes out through.
            4 => through.push(u32::from_ne_bytes(number(value, 0)?)),
            // Several next hops, each with its own interface.
            9 => {
                let mut hops = value;
                while !hops.is_empty() {
                    let length = u16::from_ne_bytes(number(hops, 0)?) as usize;
                    through.push(u32::from_ne_bytes(number(hops, 4)?));
                    if length < 8 {
                        return None;
                    }
                    hops = hops.get(aligned(length)..).unwrap_or_default();
                }
            }
            _ => {}
        }
        rest = rest.get(aligned(length)..).unwrap_or_default();
    }
    // A route to a public address that names no interface can't be placed.
    if through.is_empty() && reaches_public(destination, prefix) {
        return None;
    }
    found.extend(through.into_iter().map(|index| (index, destination, prefix)));
    Some(())
}

/// macOS: a tunnel is a point-to-point `utun`. Wi-Fi and Ethernet share their
/// names there, so anything else is unknown.
pub fn macos_kind(name: &str, loopback: bool, point_to_point: bool) -> Kind {
    if loopback {
        Kind::Loopback
    } else if point_to_point && name.starts_with("utun") {
        Kind::Tunnel
    } else {
        Kind::Unknown
    }
}

/// The macOS route list (`NET_RT_DUMP`); `header` is the size of `rt_msghdr`.
/// Routes tied to one interface (`RTF_IFSCOPE`) do not carry other traffic and
/// are left out.
pub fn macos_routes(mut bytes: &[u8], header: usize) -> Option<Vec<Entry>> {
    const HOST: i32 = 0x4;
    const SCOPED: i32 = 0x100_0000;
    let mut found = Vec::new();
    while !bytes.is_empty() {
        let length = u16::from_ne_bytes(number(bytes, 0)?) as usize;
        if length < header {
            return None;
        }
        let message = bytes.get(..length)?;
        bytes = bytes.get(length..)?;
        let index = u16::from_ne_bytes(number(message, 4)?);
        let flags = i32::from_ne_bytes(number(message, 8)?);
        let present = i32::from_ne_bytes(number(message, 12)?);
        if flags & SCOPED != 0 {
            continue;
        }
        // Destination, gateway and netmask follow in that order.
        let mut at = header;
        let mut family = 0;
        let mut to = [0u8; 16];
        let mut prefix = 0u32;
        for bit in 0..3 {
            if present & (1 << bit) == 0 {
                continue;
            }
            let size = *message.get(at)? as usize;
            let address = message.get(at..at + size)?;
            if bit == 0 {
                family = *address.get(1)?;
                let start = if family == 30 { 8 } else { 4 };
                for (into, from) in to.iter_mut().zip(address.iter().skip(start)) {
                    *into = *from;
                }
            } else if bit == 2 {
                // The mask's bytes start where the address of that family does.
                let start = if family == 30 { 8 } else { 4 };
                prefix = address.iter().skip(start).map(|b| b.count_ones()).sum();
            }
            at += if size == 0 { 4 } else { aligned(size) };
        }
        let (destination, width) = match family {
            2 => (IpAddr::from([to[0], to[1], to[2], to[3]]), 32),
            30 => (IpAddr::from(to), 128),
            _ => continue,
        };
        // A route to one host has no mask.
        let prefix = if flags & HOST != 0 { width } else { prefix.min(width) };
        found.push((u32::from(index), destination, prefix as u8));
    }
    Some(found)
}
