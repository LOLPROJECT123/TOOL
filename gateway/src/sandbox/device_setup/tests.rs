//! Unit tests; they read and change nothing on the computer.

use super::*;
use sha2::{Digest, Sha256};

#[test]
fn the_sid_constant_matches_the_derivation() {
    let name: Vec<u8> = CAPABILITY_NAME.to_uppercase().encode_utf16().flat_map(u16::to_le_bytes).collect();
    let parts: Vec<String> = Sha256::digest(name).chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap()).to_string()).collect();
    assert_eq!(CAPABILITY_SID, format!("S-1-15-3-1024-{}", parts.join("-")));
    let bytes = sid_bytes(CAPABILITY_SID).unwrap();
    assert_eq!(bytes.len(), 8 + 4 * 10);
    assert_eq!(&bytes[..12], [1, 10, 0, 0, 0, 0, 0, 15, 3, 0, 0, 0]);
}

#[cfg(windows)]
#[test]
fn windows_derives_the_same_sid() {
    use std::ffi::c_void;
    type Derive = unsafe extern "system" fn(*const u16, *mut *mut *mut c_void, *mut u32, *mut *mut *mut c_void, *mut u32) -> i32;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    unsafe {
        let module = GetModuleHandleW(wide("kernelbase.dll").as_ptr());
        let f = GetProcAddress(module, b"DeriveCapabilitySidsFromName\0".as_ptr());
        assert!(!f.is_null());
        let derive: Derive = std::mem::transmute(f);
        let (mut groups, mut sids) = (std::ptr::null_mut(), std::ptr::null_mut());
        let (mut ng, mut ns) = (0u32, 0u32);
        assert_ne!(derive(wide(CAPABILITY_NAME).as_ptr(), &mut groups, &mut ng, &mut sids, &mut ns), 0);
        assert_eq!(ns, 1);
        let want = sid_bytes(CAPABILITY_SID).unwrap();
        assert_eq!(std::slice::from_raw_parts(*sids as *const u8, want.len()), want.as_slice());
        for (list, n) in [(groups, ng), (sids, ns)] {
            for i in 0..n as usize {
                LocalFree(*list.add(i));
            }
            LocalFree(list.cast());
        }
    }
}

fn sid(text: &str) -> Vec<u8> {
    sid_bytes(text).unwrap()
}

fn sample() -> Descriptor {
    let admins = sid("S-1-5-32-544");
    Descriptor {
        control: 0x8014,
        owner: Some(admins.clone()),
        group: Some(sid("S-1-5-18")),
        sacl: Some(Acl { revision: 2, aces: vec![vec![0x11, 0, 20, 0, 1, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 16, 0, 16, 0, 0]] }),
        dacl: Some(Acl { revision: 2, aces: vec![allow_ace(&sid("S-1-1-0"), 0x1201bf), allow_ace(&admins, 0x1f01ff)] }),
    }
}

#[test]
fn a_descriptor_survives_reading_and_writing() {
    let d = sample();
    assert_eq!(Descriptor::parse(&d.to_bytes()).unwrap(), d);
    assert!(differences(&d.to_bytes(), &d.to_bytes()).is_empty());
    assert!(d.names(&sid("S-1-1-0")) && !d.names(&sid(CAPABILITY_SID)));
}

#[test]
fn the_comparison_rejects_every_change() {
    let before = sample().to_bytes();
    let changed = |f: &dyn Fn(&mut Descriptor)| {
        let mut d = sample();
        f(&mut d);
        d.to_bytes()
    };
    let cases: [(&str, Vec<u8>); 5] = [
        ("reorder", changed(&|d| d.dacl.as_mut().unwrap().aces.reverse())),
        ("mask", changed(&|d| d.dacl.as_mut().unwrap().aces[0][4] ^= 1)),
        ("extra entry", changed(&|d| d.dacl.as_mut().unwrap().aces.push(allow_ace(&sid("S-1-15-2-1"), 1)))),
        ("owner", changed(&|d| d.owner = Some(sid("S-1-5-18")))),
        ("label", changed(&|d| d.sacl.as_mut().unwrap().aces[0][17] = 32)),
    ];
    let ours = sid(CAPABILITY_SID);
    for (what, after) in cases {
        assert!(!differences(&before, &after).is_empty(), "{}", what);
        // Not accepted as "only our entry was added" either.
        let mut with = Descriptor::parse(&after).unwrap();
        with.dacl.as_mut().unwrap().aces.push(allow_ace(&ours, 0x1200a0));
        assert!(only_added(&before, &with.to_bytes(), &ours, 0x1200a0).is_err(), "{}", what);
    }
}

#[test]
fn only_one_plain_entry_within_the_mask_is_accepted() {
    let before = sample().to_bytes();
    let ours = sid(CAPABILITY_SID);
    let with = |masks: &[u32]| {
        let mut d = sample();
        masks.iter().for_each(|m| d.dacl.as_mut().unwrap().aces.push(allow_ace(&ours, *m)));
        d.to_bytes()
    };
    assert_eq!(only_added(&before, &with(&[0x1200a0]), &ours, 0x1200a0), Ok(0x1200a0));
    assert_eq!(only_added(&before, &with(&[0x100080]), &ours, 0x1200a0), Ok(0x100080));
    assert!(only_added(&before, &with(&[]), &ours, 0x1200a0).is_err());
    assert!(only_added(&before, &with(&[0x80, 0x20]), &ours, 0x1200a0).is_err());
    assert!(only_added(&before, &with(&[0x1601bf]), &ours, 0x1201bf).is_err());
}
