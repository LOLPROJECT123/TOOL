//! Reads git's index file without starting git, so that no setting of a
//! repository has any say in what is read.
//!
//! Format: git's `Documentation/gitformat-index.txt`; versions 2 to 4, with
//! the `link` (split index) and `sdir` (sparse index) extensions. The file's
//! checksum is verified, because a cut file can otherwise read as a shorter
//! index. Anything that can't be read is an error, never "no entries". Only
//! a missing index file means there are none.
//!
//! The file is read as a stream. What is held is the entries the caller
//! keeps and, for a split index, the part that changes the shared one, both
//! up to `MAX_HELD`; and four bytes for each entry's place in the file.
//!
//! With `index.threads` git does not walk the file but goes where the `EOIE`
//! and `IEOT` records send it, so both have to agree with the walk.

use super::git_map::if_yours;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The largest index file that is read.
pub const MAX_FILE: u64 = 512 << 20;
/// The most entries an index may have.
pub const MAX_ENTRIES: u64 = 5_000_000;
/// Longer than any path a system takes.
const MAX_PATH: usize = 64 << 10;
/// Two bitmaps of `MAX_ENTRIES` bits and a hash, with room to spare.
const MAX_LINK: u64 = 4 << 20;
/// What the held entries may take: each counts its name and `HELD_EACH`.
/// Version 4 names can be far longer than the file that holds them.
const MAX_HELD: usize = 128 << 20;
const HELD_EACH: usize = 64;
const TOO_MANY_NAMES: &str = "its names take more than";
/// git looks at the type bits of a mode and no others.
const TYPE_BITS: u32 = 0o170000;
/// Set in an entry's place when a version 4 name keeps nothing of the one
/// before it. Places are below `MAX_FILE`, far below this.
const WHOLE_NAME: u32 = 1 << 31;

/// The object format of the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hash {
    Sha1,
    Sha256,
}

impl Hash {
    pub(super) fn len(self) -> usize {
        match self {
            Hash::Sha1 => 20,
            Hash::Sha256 => 32,
        }
    }
}

pub fn is_gitlink(mode: u32) -> bool {
    mode & TYPE_BITS == 0o160000
}

/// An entry for a whole folder, as a sparse index has them.
pub fn is_folder(mode: u32) -> bool {
    mode & TYPE_BITS == 0o040000
}

/// What git may go into by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// A submodule. git also enters one marked skip-worktree when its folder
    /// is there.
    Submodule { path: Vec<u8>, skipped: bool },
    /// A folder of a sparse index, ending in `/`, with the id of its tree.
    /// The tree is not read here, so the folder may hold submodules.
    SparseFolder { path: Vec<u8>, id: Vec<u8> },
}

/// The submodules of the index in `git_dir`, and the folders that may hold
/// some.
pub fn submodules(git_dir: &Path, hash: Hash) -> Result<Vec<Found>, Unreadable> {
    let entries = read(git_dir, hash, |e| is_gitlink(e.mode) || is_folder(e.mode))?;
    Ok(entries
        .into_iter()
        .map(|e| match is_folder(e.mode) {
            true => Found::SparseFolder { path: e.path, id: e.id },
            false => Found::Submodule { path: e.path, skipped: e.skip_worktree },
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub mode: u32,
    pub id: Vec<u8>,
    pub stage: u8,
    pub skip_worktree: bool,
    /// As git stores it: relative to the work tree, `/` between names. A
    /// sparse index has entries for whole folders, ending in `/`.
    pub path: Vec<u8>,
}

/// Which file could not be read, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub file: PathBuf,
    pub why: String,
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.file.display(), self.why)
    }
}

type Read1<T> = Result<T, String>;

fn damaged<T>() -> Read1<T> {
    Err("it is damaged or cut off".into())
}

/// The entries of the index in `git_dir` that `keep` accepts, in git's order.
pub fn read(git_dir: &Path, hash: Hash, keep: impl Fn(&Entry) -> bool) -> Result<Vec<Entry>, Unreadable> {
    let index = git_dir.join("index");
    let at = |file: &Path| {
        let file = file.to_path_buf();
        move |why| Unreadable { file, why }
    };
    let Some(mut input) = Input::open(&index, hash).map_err(at(&index))? else {
        return Ok(Vec::new());
    };

    let (mut kept, mut held) = (Vec::new(), Held::default());
    let first = input
        .parse(&mut |e| {
            if e.path.is_empty() || !keep(&e) {
                return Ok(e.path.is_empty());
            }
            held.add(&e)?;
            kept.push(e);
            Ok(false)
        })
        .map_err(at(&index))?;
    let (link, nameless) = (first.link, first.nameless);
    let Some(link) = link.filter(|l| l.shared.iter().any(|b| *b != 0)) else {
        // Only a split index has entries without a name.
        return if nameless { damaged().map_err(at(&index)) } else { Ok(kept) };
    };

    // A split index: its own entries, then the shared one they change.
    drop(kept);
    let (mut own, mut held) = (Vec::new(), Held::default());
    let again = Input::open(&index, hash)
        .map_err(at(&index))?
        .ok_or_else(|| at(&index)("it disappeared while being read".into()))?
        .parse(&mut |e| {
            held.add(&e)?;
            own.push(e);
            Ok(false)
        })
        .map_err(|why| at(&index)(one_file_helps(why)))?;
    if again.computed != first.computed {
        return Err(at(&index)("it changed while being read".into()));
    }
    let hex: String = link.shared.iter().map(|b| format!("{b:02x}")).collect();
    let shared = git_dir.join(format!("sharedindex.{hex}"));
    merge(&shared, hash, &link, own, held, &keep).map_err(|why| at(&shared)(one_file_helps(why)))
}

/// A split index holds more at once than the same index in one file.
fn one_file_helps(why: String) -> String {
    match why.starts_with(TOO_MANY_NAMES) {
        true => format!("{why}. {}", if_yours("git update-index --no-split-index")),
        false => why,
    }
}

/// The shared index with the changes of the split one: entries at the
/// positions of `delete` are gone, those at the positions of `replace` take
/// the data of the split index's nameless entries in turn, and its named
/// entries are added.
fn merge(
    shared: &Path,
    hash: Hash,
    link: &Link,
    own: Vec<Entry>,
    mut held: Held,
    keep: &impl Fn(&Entry) -> bool,
) -> Read1<Vec<Entry>> {
    let replacements = link.replace.count();
    if replacements > own.len() || own.iter().enumerate().any(|(i, e)| e.path.is_empty() != (i < replacements)) {
        return damaged();
    }
    let mut own = own.into_iter();
    let mut replacing: Vec<Entry> = own.by_ref().take(replacements).collect();
    replacing.reverse();
    let added: Vec<Entry> = own.collect();
    let named: HashSet<(&[u8], u8)> = added.iter().map(|e| (e.path.as_slice(), e.stage)).collect();

    let mut input = Input::open(shared, hash)?.ok_or("the shared index is missing")?;
    let mut kept = Vec::new();
    let (mut position, mut unnamed) = (0u64, false);
    let parsed = input.parse(&mut |base| {
        let at = position;
        position += 1;
        unnamed |= base.path.is_empty();
        let replaced = link.replace.has(at);
        if link.delete.has(at) {
            // A replacement left over by this is found below.
            return Ok(false);
        }
        let entry = match replaced.then(|| replacing.pop()).flatten() {
            Some(new) => Entry { path: base.path, ..new },
            None => base,
        };
        if keep(&entry) && !named.contains(&(entry.path.as_slice(), entry.stage)) {
            held.add(&entry)?;
            kept.push(entry);
        }
        Ok(false)
    })?;
    // The shared index is the one the split index names, and every change
    // had an entry to apply to.
    if parsed.link.is_some()
        || parsed.checksum != link.shared
        || unnamed
        || !replacing.is_empty()
        || link.delete.end() > position
        || link.replace.end() > position
    {
        return damaged();
    }
    drop(named);
    kept.extend(added.into_iter().filter(|e| keep(e)));
    kept.sort_by(|a, b| (&a.path, a.stage).cmp(&(&b.path, b.stage)));
    Ok(kept)
}

/// What the entries held so far take.
#[derive(Default)]
struct Held(usize);

impl Held {
    fn add(&mut self, entry: &Entry) -> Read1<()> {
        self.0 += entry.path.len() + HELD_EACH;
        if self.0 > MAX_HELD {
            return Err(format!("{TOO_MANY_NAMES} {} MB", MAX_HELD >> 20));
        }
        Ok(())
    }
}

/// The positions set in one of the split index's bitmaps.
#[derive(Debug, Default)]
struct Bits(Vec<u64>);

impl Bits {
    fn set_word(&mut self, at: u64, word: u64) -> Read1<()> {
        if word == 0 {
            return Ok(());
        }
        // `at` is a multiple of 64.
        if at.saturating_add(u64::from(63 - word.leading_zeros())) >= MAX_ENTRIES {
            return damaged();
        }
        let i = (at / 64) as usize;
        if self.0.len() <= i {
            self.0.resize(i + 1, 0);
        }
        self.0[i] |= word;
        Ok(())
    }

    fn has(&self, at: u64) -> bool {
        self.0.get((at / 64) as usize).is_some_and(|w| w >> (at % 64) & 1 == 1)
    }

    fn count(&self) -> usize {
        self.0.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// One past the highest position set.
    fn end(&self) -> u64 {
        match self.0.iter().rposition(|w| *w != 0) {
            Some(i) => i as u64 * 64 + u64::from(64 - self.0[i].leading_zeros()),
            None => 0,
        }
    }

    /// git's serialised EWAH bitmap: a bit count, a word count, the words and
    /// the place of the last run-length word, all big endian. A run-length
    /// word holds the run's bit, its length in words and how many literal
    /// words follow.
    fn ewah(data: &mut &[u8]) -> Read1<Bits> {
        take(data, 4)?;
        let words = u64::from(be32(take(data, 4)?));
        let mut words = take(data, usize::try_from(words * 8).or_else(|_| damaged())?)?.chunks_exact(8).map(|c| {
            c.iter().fold(0u64, |n, b| n << 8 | u64::from(*b))
        });
        take(data, 4)?;
        let (mut bits, mut at) = (Bits::default(), 0u64);
        while let Some(rlw) = words.next() {
            let run = (rlw >> 1) & 0xffff_ffff;
            if rlw & 1 == 1 {
                // `set_word` stops a run at the entry cap.
                for _ in 0..run {
                    bits.set_word(at, u64::MAX)?;
                    at += 64;
                }
            } else {
                at = at.saturating_add(run * 64);
            }
            for _ in 0..(rlw >> 33) {
                let Some(word) = words.next() else { return damaged() };
                bits.set_word(at, word)?;
                at = at.saturating_add(64);
            }
        }
        Ok(bits)
    }
}

struct Link {
    shared: Vec<u8>,
    delete: Bits,
    replace: Bits,
}

impl Link {
    fn parse(mut data: &[u8], hash: Hash) -> Read1<Link> {
        let shared = take(&mut data, hash.len())?.to_vec();
        let (delete, replace) = if data.is_empty() {
            Default::default()
        } else {
            (Bits::ewah(&mut data)?, Bits::ewah(&mut data)?)
        };
        if !data.is_empty() {
            return damaged();
        }
        Ok(Link { shared, delete, replace })
    }
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> Read1<&'a [u8]> {
    if n > data.len() {
        return damaged();
    }
    let (head, rest) = data.split_at(n);
    *data = rest;
    Ok(head)
}

fn be32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |n, b| n << 8 | u32::from(*b))
}

struct Parsed {
    link: Option<Link>,
    /// Whether an entry had no name.
    nameless: bool,
    checksum: Vec<u8>,
    /// Of the bytes as they were read, whether or not the file has one.
    computed: Vec<u8>,
}

/// The index file up to its checksum, hashed as it is read.
struct Input {
    file: BufReader<File>,
    /// Bytes before the checksum that are still unread.
    left: u64,
    /// The bytes before the checksum.
    total: u64,
    /// Where `EOIE` records say the entries end, read where git reads them.
    end_of_entries: Vec<u64>,
    sum: Sum,
    hash: Hash,
}

impl Input {
    /// `None`: there is no such file.
    fn open(path: &Path, hash: Hash) -> Read1<Option<Input>> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        // A pipe in the file's place would otherwise be waited for.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
        let mut file = match options.open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            // Windows does not open a folder this way.
            Err(_) if path.is_dir() => return Err("it is not a file".into()),
            Err(e) => return Err(e.to_string()),
        };
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("it is not a file".into());
        }
        let size = meta.len();
        if size > MAX_FILE {
            return Err(format!("it is larger than {} MB", MAX_FILE >> 20));
        }
        let Some(left) = size.checked_sub(hash.len() as u64) else { return damaged() };
        let sum = match hash {
            Hash::Sha1 => Sum::Sha1(Sha1::new()),
            Hash::Sha256 => Sum::Sha256(Sha256::new()),
        };
        let end_of_entries = end_of_entries(&mut file, left, hash).map_err(|e| e.to_string())?;
        let file = BufReader::with_capacity(64 << 10, file);
        Ok(Some(Input { file, left, total: left, end_of_entries, sum, hash }))
    }

    /// Where the next byte comes from.
    fn place(&self) -> u64 {
        self.total - self.left
    }

    fn fill(&mut self, buf: &mut [u8]) -> Read1<()> {
        let n = buf.len() as u64;
        if n > self.left {
            return damaged();
        }
        self.file.read_exact(buf).or_else(|_| damaged())?;
        self.left -= n;
        self.sum.update(buf);
        Ok(())
    }

    fn number(&mut self, bytes: usize) -> Read1<u32> {
        let mut buf = [0u8; 4];
        let buf = &mut buf[..bytes.min(4)];
        self.fill(buf)?;
        Ok(be32(buf))
    }

    fn skip(&mut self, mut n: u64) -> Read1<()> {
        let mut buf = [0u8; 4096];
        while n > 0 {
            let step = n.min(buf.len() as u64) as usize;
            self.fill(&mut buf[..step])?;
            n -= step as u64;
        }
        Ok(())
    }

    /// Appends the bytes up to the next NUL to `path`, and consumes the NUL.
    fn name(&mut self, path: &mut Vec<u8>) -> Read1<()> {
        let before = path.len();
        let room = ((MAX_PATH + 1).saturating_sub(before) as u64).min(self.left);
        (&mut self.file).take(room).read_until(0, path).or_else(|_| damaged())?;
        let read = &path[before..];
        if read.last() != Some(&0) {
            return damaged();
        }
        self.left -= read.len() as u64;
        self.sum.update(read);
        path.pop();
        Ok(())
    }

    /// git's variable-length number, used by version 4.
    fn varint(&mut self) -> Read1<usize> {
        let mut byte = self.number(1)?;
        let mut value = (byte & 127) as usize;
        while byte & 128 != 0 {
            byte = self.number(1)?;
            if value >= MAX_PATH {
                return damaged();
            }
            value = ((value + 1) << 7) + (byte & 127) as usize;
        }
        Ok(value)
    }

    /// Hands every entry to `each`, which says whether to remember that it
    /// had no name, then reads the extensions and checks the checksum.
    fn parse(&mut self, each: &mut dyn FnMut(Entry) -> Read1<bool>) -> Read1<Parsed> {
        let mut magic = [0u8; 4];
        self.fill(&mut magic)?;
        if &magic != b"DIRC" {
            return Err("it is not a git index".into());
        }
        let version = self.number(4)?;
        if !(2..=4).contains(&version) {
            return Err(format!("index version {version} is not known to TOOL"));
        }
        let count = u64::from(self.number(4)?);
        if count > MAX_ENTRIES {
            return Err(format!("it has more than {MAX_ENTRIES} entries"));
        }

        let id_len = self.hash.len();
        let mut previous: Vec<u8> = Vec::new();
        let mut nameless = false;
        let mut starts: Vec<u32> = Vec::new();
        let mut folders = false;
        for _ in 0..count {
            let start = self.place() as u32;
            let mut whole_name = 0;
            let mut data = [0u8; 40];
            self.fill(&mut data)?;
            let mut id = vec![0u8; id_len];
            self.fill(&mut id)?;
            let flags = self.number(2)?;
            let extended = flags & 0x4000 != 0;
            if extended && version < 3 {
                return damaged();
            }
            let more = if extended { self.number(2)? } else { 0 };

            if version == 4 {
                let strip = self.varint()?;
                if strip == previous.len() {
                    whole_name = WHOLE_NAME;
                }
                let Some(keep) = previous.len().checked_sub(strip) else { return damaged() };
                previous.truncate(keep);
                self.name(&mut previous)?;
            } else {
                previous.clear();
                self.name(&mut previous)?;
                // NULs up to a multiple of eight; one is already read.
                let used = 40 + id_len + 2 + if extended { 2 } else { 0 } + previous.len() + 1;
                let mut padding = [0u8; 8];
                let padding = &mut padding[..(8 - used % 8) % 8];
                self.fill(padding)?;
                if padding.iter().any(|b| *b != 0) {
                    return damaged();
                }
            }
            let said = (flags & 0x0fff) as usize;
            if (said < 0x0fff && previous.len() != said) || (said == 0x0fff && previous.len() < said) {
                return damaged();
            }
            starts.push(start | whole_name);
            let mode = be32(&data[24..28]);
            let skip_worktree = more & 0x4000 != 0;
            // A folder entry is taken only in the form git writes it.
            if is_folder(mode) {
                if mode != 0o040000 || !skip_worktree || !previous.ends_with(b"/") {
                    return damaged();
                }
                folders = true;
            }
            nameless |= each(Entry { mode, id, stage: ((flags >> 12) & 3) as u8, skip_worktree, path: previous.clone() })?;
        }
        if self.end_of_entries.iter().any(|said| *said != self.place()) {
            return damaged();
        }

        let mut link = None;
        let mut offset_table = false;
        let mut sparse = false;
        while self.left > 0 {
            let mut name = [0u8; 4];
            self.fill(&mut name)?;
            let size = u64::from(self.number(4)?);
            if size > self.left {
                return damaged();
            }
            if &name == b"link" {
                if link.is_some() || size > MAX_LINK {
                    return damaged();
                }
                let mut data = vec![0u8; size as usize];
                self.fill(&mut data)?;
                link = Some(Link::parse(&data, self.hash)?);
            } else if &name == b"IEOT" {
                // A version, then a block's place and length, at most one
                // block for each entry.
                if offset_table || size < 4 || size > 4 + 8 * count {
                    return damaged();
                }
                offset_table = true;
                let mut data = vec![0u8; size as usize];
                self.fill(&mut data)?;
                check_offset_table(&data, &starts, version)?;
            } else if &name == b"sdir" {
                sparse = true;
                self.skip(size)?;
            } else if name[0].is_ascii_uppercase() {
                // git's optional extensions start with a capital.
                self.skip(size)?;
            } else {
                return Err("it needs a git feature TOOL does not know".into());
            }
        }

        // `sdir` says that folders have entries.
        if folders && !sparse {
            return damaged();
        }

        let mut checksum = vec![0u8; id_len];
        self.file.read_exact(&mut checksum).or_else(|_| damaged())?;
        let computed = self.sum.finish();
        // All zeros: git was told not to write one (`index.skipHash`).
        if checksum.iter().any(|b| *b != 0) && checksum != computed {
            return damaged();
        }
        Ok(Parsed { link, nameless, checksum, computed })
    }
}

/// The offsets in `EOIE` records where git may look for one: the last thing
/// before the checksum. The record is the name, its size, the offset and a
/// hash. git writes a hash of the repository's length, but takes the size
/// with a SHA-1 hash as the one to look for, so both places are read.
/// `file` is left at its start.
fn end_of_entries(file: &mut File, before_checksum: u64, hash: Hash) -> std::io::Result<Vec<u64>> {
    let mut said = Vec::new();
    for hash_len in [20, 32].into_iter().filter(|len| *len <= hash.len()) {
        let data = 4 + hash_len;
        let Some(at) = before_checksum.checked_sub(8 + data as u64) else { continue };
        let mut record = [0u8; 12];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut record)?;
        if &record[..4] == b"EOIE" && be32(&record[4..8]) as usize == data {
            said.push(u64::from(be32(&record[8..])));
        }
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(said)
}

/// git reads each block of the `IEOT` table on its own: every block has to
/// start where an entry starts, follow on from the one before, and in version
/// 4 begin with a name that keeps nothing. Another version of the table is
/// one git does not use.
fn check_offset_table(data: &[u8], starts: &[u32], version: u32) -> Read1<()> {
    let (number, blocks) = data.split_at(4);
    if be32(number) != 1 {
        return Ok(());
    }
    if blocks.is_empty() || blocks.len() % 8 != 0 {
        return damaged();
    }
    let mut at = 0usize;
    for block in blocks.chunks_exact(8) {
        let (place, entries) = (be32(&block[..4]), be32(&block[4..]) as usize);
        let Some(&start) = starts.get(at) else { return damaged() };
        if entries == 0 || start & !WHOLE_NAME != place || (version == 4 && start & WHOLE_NAME == 0) {
            return damaged();
        }
        at = at.saturating_add(entries);
    }
    if at != starts.len() {
        return damaged();
    }
    Ok(())
}

enum Sum {
    Sha1(Sha1),
    Sha256(Sha256),
}

impl Sum {
    fn update(&mut self, bytes: &[u8]) {
        match self {
            Sum::Sha1(s) => s.update(bytes),
            Sum::Sha256(s) => s.update(bytes),
        }
    }

    fn finish(&mut self) -> Vec<u8> {
        match self {
            Sum::Sha1(s) => s.clone().finalize().to_vec(),
            Sum::Sha256(s) => s.clone().finalize().to_vec(),
        }
    }
}

#[cfg(test)]
mod tests;
