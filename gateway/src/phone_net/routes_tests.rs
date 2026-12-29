//! Made-up answers in the systems' formats, for every rule.

use super::checks::Kind;
use super::routes::{linux_kind, linux_routes, macos_kind, macos_routes};
use std::net::IpAddr;

#[test]
fn linux_kinds() {
    let wireguard = "DEVTYPE=wireguard\nINTERFACE=wg0\n";
    assert_eq!(linux_kind(Some("65534\n"), false, true, ""), Kind::Tunnel);
    assert_eq!(linux_kind(Some("65534"), false, false, wireguard), Kind::Tunnel);
    // A mobile modem: no link layer, but neither tun nor WireGuard.
    assert_eq!(linux_kind(Some("65534"), false, false, "DEVTYPE=wwan\n"), Kind::Unknown);
    assert_eq!(linux_kind(Some("65534"), false, false, ""), Kind::Unknown);
    assert_eq!(linux_kind(Some("772"), false, false, ""), Kind::Loopback);
    assert_eq!(linux_kind(Some("1"), true, false, ""), Kind::Wifi);
    assert_eq!(linux_kind(Some("1"), false, true, ""), Kind::Ethernet);
    assert_eq!(linux_kind(Some("512"), false, true, wireguard), Kind::Unknown);
    assert_eq!(linux_kind(None, false, true, wireguard), Kind::Unknown);
}

fn message(kind: u16, flags: u16, body: &[u8]) -> Vec<u8> {
    let mut out = ((16 + body.len()) as u32).to_ne_bytes().to_vec();
    out.extend(kind.to_ne_bytes());
    out.extend(flags.to_ne_bytes());
    out.extend([0; 8]);
    out.extend(body);
    out.resize(out.len().div_ceil(4) * 4, 0);
    out
}

fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
    let mut out = ((4 + value.len()) as u16).to_ne_bytes().to_vec();
    out.extend(kind.to_ne_bytes());
    out.extend(value);
    out
}

fn route(family: u8, prefix: u8, route_type: u8, attributes: &[u8]) -> Vec<u8> {
    // Table 200: not the main one.
    let mut body = vec![family, prefix, 0, 0, 200, 0, 0, route_type, 0, 0, 0, 0];
    body.extend(attributes);
    message(24, 0, &body)
}

type Entry = (u32, IpAddr, u8);

fn linux(messages: &[Vec<u8>]) -> (Option<bool>, Vec<Entry>) {
    let mut found = Vec::new();
    let done = linux_routes(&messages.concat(), &mut found);
    (done, found)
}

fn out_through(index: u32) -> Vec<u8> {
    attribute(4, &index.to_ne_bytes())
}

fn leading_to(address: &str, index: u32) -> Vec<u8> {
    let bytes = match address.parse().unwrap() {
        IpAddr::V4(a) => a.octets().to_vec(),
        IpAddr::V6(a) => a.octets().to_vec(),
    };
    [attribute(1, &bytes), out_through(index)].concat()
}

fn end(code: i32) -> Vec<u8> {
    message(3, 0, &code.to_ne_bytes())
}

fn at(index: u32, address: &str, prefix: u8) -> Entry {
    (index, address.parse().unwrap(), prefix)
}

#[test]
fn linux_routes_of_any_table_are_read() {
    let got = linux(&[
        route(2, 0, 1, &out_through(3)),
        route(10, 3, 1, &leading_to("2000::", 4)),
        route(2, 24, 1, &leading_to("10.0.0.0", 5)),
        // Unreachable, and not IPv4 or IPv6: no traffic goes through these.
        route(2, 0, 7, &out_through(6)),
        route(128, 0, 1, &out_through(7)),
        end(0),
    ]);
    let want = vec![at(3, "0.0.0.0", 0), at(4, "2000::", 3), at(5, "10.0.0.0", 24)];
    assert_eq!(got, (Some(true), want));
    assert_eq!(linux(&[route(2, 0, 1, &out_through(3))]).0, Some(false));
    // A private route that names no interface is no concern.
    let nameless = attribute(1, &[10, 0, 0, 0]);
    assert_eq!(linux(&[route(2, 8, 1, &nameless), end(0)]), (Some(true), Vec::new()));
}

#[test]
fn linux_routes_with_several_next_hops() {
    let mut hops = Vec::new();
    for index in [8u32, 9] {
        hops.extend(8u16.to_ne_bytes());
        hops.extend([0, 0]);
        hops.extend(index.to_ne_bytes());
    }
    let got = linux(&[route(2, 0, 1, &attribute(9, &hops))]).1;
    assert_eq!(got, vec![at(8, "0.0.0.0", 0), at(9, "0.0.0.0", 0)]);
}

#[test]
fn a_linux_answer_that_cannot_be_relied_on() {
    let error = message(2, 0, &[0; 20]);
    let interrupted = message(3, 0x10, &[0; 4]);
    let nowhere = route(2, 0, 1, &[]);
    let mut short = route(2, 0, 1, &out_through(3));
    short.truncate(20);
    let broke_off = end(-4);
    let no_number = message(3, 0, &[]);
    for bad in [error, interrupted, nowhere, short, broke_off, no_number, vec![1, 2, 3]] {
        assert_eq!(linux(&[bad.clone()]).0, None, "{bad:?}");
    }
}

#[test]
fn macos_kinds() {
    assert_eq!(macos_kind("utun4", false, true), Kind::Tunnel);
    assert_eq!(macos_kind("utun4", false, false), Kind::Unknown);
    assert_eq!(macos_kind("ppp0", false, true), Kind::Unknown);
    assert_eq!(macos_kind("en0", false, false), Kind::Unknown);
    assert_eq!(macos_kind("lo0", true, false), Kind::Loopback);
}

const HEADER: usize = 92;

/// A route: interface, flags, destination and the netmask's bytes.
fn entry(index: u16, flags: i32, destination: &str, mask: &[u8]) -> Vec<u8> {
    let (family, bytes) = match destination.parse().unwrap() {
        IpAddr::V4(a) => (2u8, a.octets().to_vec()),
        IpAddr::V6(a) => (30u8, a.octets().to_vec()),
    };
    let mut out = vec![0u8; HEADER];
    out[4..6].copy_from_slice(&index.to_ne_bytes());
    out[8..12].copy_from_slice(&flags.to_ne_bytes());
    // Destination, gateway and netmask.
    out[12..16].copy_from_slice(&7i32.to_ne_bytes());
    let size = if family == 30 { 28 } else { 16 };
    for _ in 0..2 {
        let mut address = vec![0u8; size];
        address[0] = size as u8;
        address[1] = family;
        let start = if family == 30 { 8 } else { 4 };
        address[start..start + bytes.len()].copy_from_slice(&bytes);
        out.extend(address);
    }
    if mask.is_empty() {
        out.extend([0; 4]);
    } else {
        let start = if family == 30 { 8 } else { 4 };
        let mut netmask = vec![0u8; start];
        netmask.extend(mask);
        netmask[0] = netmask.len() as u8;
        netmask.resize(netmask.len().div_ceil(4) * 4, 0);
        out.extend(netmask);
    }
    let length = out.len() as u16;
    out[0..2].copy_from_slice(&length.to_ne_bytes());
    out
}

#[test]
fn macos_routes_are_read() {
    let list = [
        entry(1, 1, "0.0.0.0", &[]),
        entry(2, 1, "2000::", &[0xe0]),
        entry(3, 1, "10.1.0.0", &[255, 255]),
        // Tied to its interface: left out.
        entry(4, 0x100_0001, "0.0.0.0", &[]),
        // To one host.
        entry(5, 5, "8.8.8.8", &[]),
    ]
    .concat();
    let want = vec![at(1, "0.0.0.0", 0), at(2, "2000::", 3), at(3, "10.1.0.0", 16), at(5, "8.8.8.8", 32)];
    assert_eq!(macos_routes(&list, HEADER), Some(want));
}

#[test]
fn a_macos_list_that_is_cut_off() {
    let mut list = entry(1, 1, "0.0.0.0", &[]);
    list.truncate(list.len() - 1);
    assert_eq!(macos_routes(&list, HEADER), None);
    assert_eq!(macos_routes(&[0; 8], HEADER), None);
}
