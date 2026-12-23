//! Device access for the sandbox through our own capability (issue #111).
//!
//! The capability SID is derived from a name only this program uses. This
//! module holds the SID, reads a device's security descriptor and compares
//! two of them. It changes nothing.

// Used by the tests only so far.
#![allow(dead_code)]

/// The capability's name. Windows derives the SID from it.
pub const CAPABILITY_NAME: &str = "harness.null-device";
/// `DeriveCapabilitySidsFromName(CAPABILITY_NAME)`, capability SID.
pub const CAPABILITY_SID: &str = "S-1-15-3-1024-2635843445-4245081357-3764132707-1355949186-3496544455-4179989387-2474382908-3768353531";

const ACE_ALLOW: u8 = 0;
const SE_DACL_PRESENT: u16 = 0x0004;
const SE_SACL_PRESENT: u16 = 0x0010;
const SE_SELF_RELATIVE: u16 = 0x8000;

/// A SID given as text, in its binary form (`u32` words, so it is aligned).
pub fn sid_words(sid: &str) -> Option<Vec<u32>> {
    let mut parts = sid.strip_prefix("S-1-")?.split('-');
    let authority: u64 = parts.next()?.parse().ok()?;
    let subs: Vec<u32> = parts.map(|p| p.parse().ok()).collect::<Option<_>>()?;
    if subs.len() > 15 || authority >= 1 << 48 {
        return None;
    }
    let a = authority.to_be_bytes();
    let head = [1, subs.len() as u8, a[2], a[3], a[4], a[5], a[6], a[7]];
    let mut out: Vec<u32> = head.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    out.extend(subs.iter().map(|s| s.to_le()));
    Some(out)
}

pub fn sid_bytes(sid: &str) -> Option<Vec<u8>> {
    Some(sid_words(sid)?.iter().flat_map(|w| w.to_ne_bytes()).collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acl {
    pub revision: u8,
    /// Each entry's bytes, in order.
    pub aces: Vec<Vec<u8>>,
}

/// The parts of a self-relative security descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descriptor {
    pub control: u16,
    pub owner: Option<Vec<u8>>,
    pub group: Option<Vec<u8>>,
    /// Holds the integrity label.
    pub sacl: Option<Acl>,
    pub dacl: Option<Acl>,
}

/// An access-allowed entry with no flags.
pub fn allow_ace(sid: &[u8], mask: u32) -> Vec<u8> {
    let size = (8 + sid.len()) as u16;
    let mut out = vec![ACE_ALLOW, 0];
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&mask.to_le_bytes());
    out.extend_from_slice(sid);
    out
}

/// The SID bytes of an allow or deny entry.
pub fn ace_sid(ace: &[u8]) -> Option<&[u8]> {
    (ace.len() >= 16 && ace[0] <= 1).then(|| &ace[8..])
}

pub fn ace_mask(ace: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(ace.get(4..8)?.try_into().ok()?))
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn parse_sid(b: &[u8], at: usize) -> Option<Vec<u8>> {
    let len = 8 + 4 * usize::from(*b.get(at + 1)?);
    Some(b.get(at..at + len)?.to_vec())
}

fn parse_acl(b: &[u8], at: usize) -> Option<Acl> {
    let revision = *b.get(at)?;
    let count = u16_at(b, at + 4)?;
    let mut next = at + 8;
    let mut aces = Vec::new();
    for _ in 0..count {
        let len = usize::from(u16_at(b, next + 2)?);
        if len < 4 {
            return None;
        }
        aces.push(b.get(next..next + len)?.to_vec());
        next += len;
    }
    Some(Acl { revision, aces })
}

impl Descriptor {
    pub fn parse(b: &[u8]) -> Option<Self> {
        let control = u16_at(b, 2)?;
        if b.first() != Some(&1) || control & SE_SELF_RELATIVE == 0 {
            return None;
        }
        let offset = |at| u32_at(b, at).map(|o| o as usize);
        let (owner, group, sacl, dacl) = (offset(4)?, offset(8)?, offset(12)?, offset(16)?);
        let sid = |at: usize| if at == 0 { Some(None) } else { parse_sid(b, at).map(Some) };
        let acl = |at: usize, present: u16| if at == 0 || control & present == 0 { Some(None) } else { parse_acl(b, at).map(Some) };
        Some(Self {
            control,
            owner: sid(owner)?,
            group: sid(group)?,
            sacl: acl(sacl, SE_SACL_PRESENT)?,
            dacl: acl(dacl, SE_DACL_PRESENT)?,
        })
    }

    /// Self-relative bytes, with no spare room in the ACLs.
    pub fn to_bytes(&self) -> Vec<u8> {
        fn acl_bytes(a: &Acl) -> Vec<u8> {
            let size = 8 + a.aces.iter().map(Vec::len).sum::<usize>();
            let mut out = vec![a.revision, 0];
            out.extend_from_slice(&(size as u16).to_le_bytes());
            out.extend_from_slice(&(a.aces.len() as u16).to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            a.aces.iter().for_each(|x| out.extend_from_slice(x));
            out
        }
        let mut out = vec![0u8; 20];
        out[0] = 1;
        out[2..4].copy_from_slice(&(self.control | SE_SELF_RELATIVE).to_le_bytes());
        let parts = [
            (4, self.owner.clone()),
            (8, self.group.clone()),
            (12, self.sacl.as_ref().map(acl_bytes)),
            (16, self.dacl.as_ref().map(acl_bytes)),
        ];
        for (at, part) in parts {
            if let Some(part) = part {
                let offset = out.len() as u32;
                out[at..at + 4].copy_from_slice(&offset.to_le_bytes());
                out.extend_from_slice(&part);
                out.resize(out.len().next_multiple_of(4), 0);
            }
        }
        out
    }

    /// True if any entry of either ACL names `sid`.
    pub fn names(&self, sid: &[u8]) -> bool {
        [&self.sacl, &self.dacl].into_iter().flatten().flat_map(|a| &a.aces).any(|a| ace_sid(a) == Some(sid))
    }
}

/// What differs between two descriptors; empty only if the bytes are equal.
pub fn differences(before: &[u8], after: &[u8]) -> Vec<String> {
    if before == after {
        return Vec::new();
    }
    let (Some(a), Some(b)) = (Descriptor::parse(before), Descriptor::parse(after)) else {
        return vec!["a descriptor could not be read".into()];
    };
    let mut out = Vec::new();
    if a.control != b.control {
        out.push(format!("control flags 0x{:04x} -> 0x{:04x}", a.control, b.control));
    }
    for (what, same) in [("owner", a.owner == b.owner), ("group", a.group == b.group), ("label", a.sacl == b.sacl), ("DACL entries", a.dacl == b.dacl)] {
        if !same {
            out.push(format!("{} changed", what));
        }
    }
    if out.is_empty() {
        out.push(format!("same parts, different layout ({} -> {} bytes)", before.len(), after.len()));
    }
    out
}

/// `Ok(mask)` if `after` is `before` plus exactly one allow entry for `sid`,
/// with no flags and no right outside `max`, and nothing else differs.
pub fn only_added(before: &[u8], after: &[u8], sid: &[u8], max: u32) -> Result<u32, String> {
    let a = Descriptor::parse(before).ok_or("could not read the first descriptor")?;
    let b = Descriptor::parse(after).ok_or("could not read the second descriptor")?;
    if (a.control, &a.owner, &a.group, &a.sacl) != (b.control, &b.owner, &b.group, &b.sacl) {
        return Err(differences(before, after).join("; "));
    }
    let (Some(old), Some(mut new)) = (a.dacl, b.dacl) else { return Err("there is no DACL".into()) };
    let ours: Vec<usize> = (0..new.aces.len()).filter(|&i| ace_sid(&new.aces[i]) == Some(sid)).collect();
    let [at] = ours[..] else { return Err(format!("{} entries for the SID, expected 1", ours.len())) };
    let ace = new.aces.remove(at);
    if new != old {
        return Err("another entry was added, removed, changed or moved".into());
    }
    let mask = ace_mask(&ace).ok_or("short entry")?;
    if ace != allow_ace(sid, mask) || mask & !max != 0 {
        return Err(format!("the entry is not a plain allow within 0x{:x}: mask 0x{:x}", max, mask));
    }
    Ok(mask)
}

/// Read-only access to a device's security descriptor.
#[cfg(windows)]
pub mod read {
    use std::ffi::c_void;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    const READ_CONTROL: u32 = 0x0002_0000;
    /// Owner, group, DACL and the integrity label.
    const PARTS: u32 = 0x1 | 0x2 | 0x4 | 0x10;

    #[link(name = "advapi32")]
    extern "system" {
        fn GetKernelObjectSecurity(handle: *mut c_void, info: u32, sd: *mut c_void, len: u32, needed: *mut u32) -> i32;
        fn ConvertSecurityDescriptorToStringSecurityDescriptorW(sd: *mut c_void, revision: u32, info: u32, out: *mut *mut u16, len: *mut u32) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    /// The self-relative descriptor of `path`, opened with READ_CONTROL only.
    pub fn descriptor(path: &str) -> std::io::Result<Vec<u8>> {
        let file = std::fs::OpenOptions::new().access_mode(READ_CONTROL).open(path)?;
        let handle = file.as_raw_handle();
        let mut needed = 0u32;
        unsafe { GetKernelObjectSecurity(handle, PARTS, std::ptr::null_mut(), 0, &mut needed) };
        let mut buf = vec![0u32; (needed as usize).div_ceil(4).max(5)];
        let size = (buf.len() * 4) as u32;
        if unsafe { GetKernelObjectSecurity(handle, PARTS, buf.as_mut_ptr().cast(), size, &mut needed) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(buf.iter().flat_map(|w| w.to_ne_bytes()).take(needed as usize).collect())
    }

    pub fn sddl(sd: &[u8]) -> String {
        let words: Vec<u32> = sd.chunks(4).map(|c| {
            let mut w = [0u8; 4];
            w[..c.len()].copy_from_slice(c);
            u32::from_ne_bytes(w)
        }).collect();
        let mut out: *mut u16 = std::ptr::null_mut();
        let mut len = 0u32;
        unsafe {
            if ConvertSecurityDescriptorToStringSecurityDescriptorW(words.as_ptr() as *mut c_void, 1, PARTS, &mut out, &mut len) == 0 {
                return format!("(no SDDL: {})", std::io::Error::last_os_error());
            }
            let mut n = 0;
            while *out.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(out, n));
            LocalFree(out.cast());
            s
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(test, windows))]
mod ci_proof;
