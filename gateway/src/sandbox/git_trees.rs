//! The submodules below a folder that a sparse index folds into one entry.
//! The entry holds the id of a tree; the trees are read from git, all of them
//! through one `cat-file --batch`, and only the submodule entries are kept.
//!
//! git leaves a folder folded when a commit that adds a submodule below it is
//! checked out, so what is below has to be known.
//!
//! The owner's git shows a tree the way `git replace` says. Where a repository
//! has replaced objects, the trees are read both ways and both answers count.
//!
//! git does not check, when it hands out an object, that the content fits the
//! id. So every tree read without replaced objects is hashed here, and only
//! answers made from such trees are kept in memory.
//!
//! Anything that cannot be read with certainty, or takes too much, is an
//! error: the command is then not started.

use super::git_index::{is_folder, is_gitlink, Hash};
use super::git_map::is_dot_git;
use crate::worktrees::{hardened_git, GitAt};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const TIME_LIMIT: Duration = Duration::from_secs(10);
/// Folders whose answer is kept in memory, and the memory they may take.
const CACHED: usize = 100_000;
const CACHED_BYTES: usize = 64 << 20;

/// What one read of trees may take.
#[derive(Clone, Copy)]
struct Limits {
    bytes: u64,
    trees: usize,
    depth: usize,
    /// Submodules below one tree.
    found: usize,
    /// Bytes of the paths held, for all trees together.
    paths: usize,
}

const LIMITS: Limits = Limits { bytes: 64 << 20, trees: 100_000, depth: 128, found: 10_000, paths: 16 << 20 };

const TOO_LARGE: &str = "the folder trees are too large to list";
const TOO_MANY_TREES: &str = "there are too many folder trees to list";
const TOO_DEEP: &str = "the folder trees are nested too deeply";
const TOO_MANY_FOUND: &str = "there are too many submodules below a folder";
const TOO_SLOW: &str = "git took too long to list the folder trees";
const NOT_THERE: &str = "a folder tree is not in the repository";

/// Whether the listing stopped because there is too much of it, so that a
/// smaller one would get through.
pub(super) fn is_too_much(why: &str) -> bool {
    [TOO_LARGE, TOO_MANY_TREES, TOO_DEEP, TOO_MANY_FOUND, TOO_SLOW].iter().any(|s| why.starts_with(s))
}

/// Whether git ran out of the time it has for this.
pub(super) fn is_too_slow(why: &str) -> bool {
    why.starts_with(TOO_SLOW)
}

/// Whether a tree is not there, as in a clone made without them.
pub(super) fn is_missing(why: &str) -> bool {
    why == NOT_THERE
}

/// Submodule paths below one tree, relative to it.
type Below = Arc<Vec<Vec<u8>>>;

/// Answers by tree id, for all repositories. When it is full, the oldest go.
struct Cache {
    answers: HashMap<Vec<u8>, Below>,
    oldest: VecDeque<Vec<u8>>,
    bytes: usize,
    max_bytes: usize,
    max_entries: usize,
}

impl Cache {
    fn new(max_bytes: usize, max_entries: usize) -> Self {
        Cache { answers: HashMap::new(), oldest: VecDeque::new(), bytes: 0, max_bytes, max_entries }
    }

    /// About what an entry takes in memory: the id twice, and each path.
    fn cost(id: &[u8], below: &[Vec<u8>]) -> usize {
        96 + 2 * id.len() + below.iter().map(|p| p.len() + 24).sum::<usize>()
    }

    fn get(&self, id: &[u8]) -> Option<Below> {
        self.answers.get(id).cloned()
    }

    fn insert(&mut self, id: &[u8], below: &Below) {
        let cost = Self::cost(id, below);
        if cost > self.max_bytes || self.answers.contains_key(id) {
            return;
        }
        while self.answers.len() >= self.max_entries || self.bytes + cost > self.max_bytes {
            let Some(old) = self.oldest.pop_front() else { return };
            if let Some(gone) = self.answers.remove(&old) {
                self.bytes -= Self::cost(&old, &gone);
            }
        }
        self.bytes += cost;
        self.oldest.push_back(id.to_vec());
        self.answers.insert(id.to_vec(), below.clone());
    }
}

/// Answers made from trees that were hashed and fit their ids: an id then
/// names one content. Nothing else is kept, so what failed or was read with
/// replaced objects is asked again.
fn cache() -> std::sync::MutexGuard<'static, Cache> {
    static CACHE: std::sync::OnceLock<Mutex<Cache>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Cache::new(CACHED_BYTES, CACHED)));
    cache.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
thread_local! {
    /// How often this thread has started `cat-file`.
    pub(super) static STARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// For each of `trees`, the submodules below it. `tree` is the working folder
/// of the repository and `common` its git folder that holds the refs.
pub(super) fn submodules_below(tree: &Path, common: &Path, hash: Hash, trees: &[Vec<u8>]) -> Result<Vec<Below>, String> {
    let mut answers = as_stored(tree, hash, trees)?;
    if has_replaced_objects(common)? {
        let replaced = from_git(tree, hash, trees.to_vec(), true, TIME_LIMIT)?;
        for (answer, more) in answers.iter_mut().zip(replaced) {
            let mut both = answer.to_vec();
            both.extend(more.iter().filter(|p| !answer.contains(p)).cloned());
            *answer = Arc::new(both);
        }
    }
    Ok(answers)
}

/// Whether anything is under `refs/replace`. Where the refs cannot be seen as
/// files, the answer is yes.
fn has_replaced_objects(common: &Path) -> Result<bool, String> {
    let unreadable = |p: &Path, e: std::io::Error| format!("{} could not be read: {e}", p.display());
    let loose = common.join("refs").join("replace");
    match std::fs::read_dir(&loose) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Ok(true);
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(unreadable(&loose, e)),
    }
    if common.join("reftable").exists() {
        return Ok(true);
    }
    let packed = common.join("packed-refs");
    match std::fs::File::open(&packed) {
        Ok(file) => {
            // More than is read here: the answer is yes.
            if file.metadata().map_err(|e| unreadable(&packed, e))?.len() > LIMITS.bytes {
                return Ok(true);
            }
            for line in BufReader::new(file.take(LIMITS.bytes)).split(b'\n') {
                let line = line.map_err(|e| unreadable(&packed, e))?;
                if line.windows(14).any(|w| w == b" refs/replace/") {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(unreadable(&packed, e)),
    }
}

/// The answers without replaced objects, from memory where known.
fn as_stored(tree: &Path, hash: Hash, trees: &[Vec<u8>]) -> Result<Vec<Below>, String> {
    let mut answers: Vec<Option<Below>> = {
        let cache = cache();
        trees.iter().map(|id| cache.get(id)).collect()
    };
    let unknown: Vec<Vec<u8>> = trees.iter().zip(&answers).filter(|(_, a)| a.is_none()).map(|(id, _)| id.clone()).collect();
    if !unknown.is_empty() {
        let found = from_git(tree, hash, unknown.clone(), false, TIME_LIMIT)?;
        let mut cache = cache();
        for (id, below) in unknown.iter().zip(&found) {
            cache.insert(id, below);
        }
        drop(cache);
        let mut found = found.into_iter();
        for answer in answers.iter_mut().filter(|a| a.is_none()) {
            *answer = found.next();
        }
    }
    answers.into_iter().map(|a| a.ok_or_else(|| "a folder tree was not answered".to_string())).collect()
}

/// The process, ended and waited for on every way out.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn cat_file(tree: &Path, replaced: bool) -> Result<Command, String> {
    let mut command = hardened_git(&GitAt::repo(tree)).map_err(|e| e.to_string())?;
    if !replaced {
        command.arg("--no-replace-objects");
    }
    command.args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    Ok(command)
}

fn from_git(tree: &Path, hash: Hash, trees: Vec<Vec<u8>>, replaced: bool, time: Duration) -> Result<Vec<Below>, String> {
    let mut command = cat_file(tree, replaced)?;
    #[cfg(test)]
    STARTS.with(|s| s.set(s.get() + 1));
    let mut child = Running(command.spawn().map_err(|e| format!("git could not be started: {e}"))?);
    let (Some(input), Some(output)) = (child.0.stdin.take(), child.0.stdout.take()) else {
        return Err("git could not be started".into());
    };
    let (done, answer) = mpsc::channel();
    // Reads in a thread of its own, so that the time limit holds while git
    // says nothing.
    std::thread::spawn(move || {
        let mut git = Batch { input, output: BufReader::new(output), left: LIMITS.bytes };
        // With replaced objects git answers for an id with another object's
        // content, so only the answer's id, type and size are checked. Those
        // answers are not kept, and only add to the checked ones.
        let (found, known) = walk_keeping(&trees, hash, LIMITS, !replaced, &mut |id| {
            let bytes = git.tree(id)?;
            if !replaced {
                check_id(hash, id, &bytes)?;
            }
            Ok(bytes)
        });
        // What was listed before a walk failed or was given up is not asked
        // again, so that the next one gets further.
        if !replaced && found.is_err() {
            let mut cache = cache();
            for (id, below) in &known {
                cache.insert(id, below);
            }
        }
        // Closes git's input, which ends it.
        drop(git);
        let _ = done.send(found);
    });
    answer.recv_timeout(time).map_err(|_| format!("{TOO_SLOW} (more than {} seconds)", time.as_secs()))?
}

/// A tree's id is the hash of `tree <size>\0` and its content.
fn check_id(hash: Hash, id: &[u8], bytes: &[u8]) -> Result<(), String> {
    fn of<D: Digest>(bytes: &[u8]) -> Vec<u8> {
        let mut sum = D::new();
        sum.update(format!("tree {}\0", bytes.len()).as_bytes());
        sum.update(bytes);
        sum.finalize().to_vec()
    }
    let sum = match hash {
        Hash::Sha1 => of::<Sha1>(bytes),
        Hash::Sha256 => of::<Sha256>(bytes),
    };
    match sum == id {
        true => Ok(()),
        false => Err("the content of a folder tree does not fit its id".into()),
    }
}

struct Batch {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    /// Bytes of trees that may still be read.
    left: u64,
}

impl Batch {
    /// One object is asked for and its answer read before the next, so
    /// neither side ever waits to write while the other does.
    fn tree(&mut self, id: &[u8]) -> Result<Vec<u8>, String> {
        let stopped = |_| "git stopped while listing the folder trees".to_string();
        let asked = hex(id);
        writeln!(self.input, "{asked}").and_then(|_| self.input.flush()).map_err(stopped)?;
        read_answer(&mut self.output, &asked, &mut self.left)
    }
}

fn hex(id: &[u8]) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

/// `<id> tree <size>`, the tree's bytes and a newline.
fn read_answer(output: &mut impl BufRead, asked: &str, left: &mut u64) -> Result<Vec<u8>, String> {
    let wrong = || "git's answer about a folder tree is not understood".to_string();
    let mut head = String::new();
    output.by_ref().take(256).read_line(&mut head).map_err(|_| wrong())?;
    let mut parts = head.strip_suffix('\n').ok_or_else(wrong)?.split(' ');
    if parts.next() != Some(asked) {
        return Err(wrong());
    }
    match (parts.next(), parts.next(), parts.next()) {
        (Some("tree"), Some(size), None) => {
            let size: u64 = size.parse().map_err(|_| wrong())?;
            *left = left.checked_sub(size).ok_or(TOO_LARGE)?;
            let mut bytes = vec![0u8; usize::try_from(size + 1).map_err(|_| wrong())?];
            output.read_exact(&mut bytes).map_err(|_| wrong())?;
            match bytes.pop() {
                Some(b'\n') => Ok(bytes),
                _ => Err(wrong()),
            }
        }
        (Some("missing"), None, None) => Err(NOT_THERE.into()),
        _ => Err(wrong()),
    }
}

enum Item<'a> {
    Submodule(&'a [u8]),
    Folder(&'a [u8], &'a [u8]),
}

/// The submodules and folders of one tree object, read strictly: entries are
/// `<mode> <name>\0<id>`. The type bits of the mode say what an entry is, as
/// in the index; old trees have modes such as `100664` or `040000`.
fn parse(mut bytes: &[u8], id_len: usize) -> Result<Vec<Item<'_>>, String> {
    let damaged = || "a folder tree is damaged".to_string();
    let mut items = Vec::new();
    while !bytes.is_empty() {
        let space = bytes.iter().position(|b| *b == b' ').ok_or_else(damaged)?;
        let (mode, rest) = (&bytes[..space], &bytes[space + 1..]);
        let end = rest.iter().position(|b| *b == 0).ok_or_else(damaged)?;
        let (name, rest) = (&rest[..end], &rest[end + 1..]);
        if rest.len() < id_len || !plain_name(name) {
            return Err(damaged());
        }
        let (id, rest) = rest.split_at(id_len);
        if mode.is_empty() || mode.len() > 7 || !mode.iter().all(|b| (b'0'..=b'7').contains(b)) {
            return Err(damaged());
        }
        let mode = mode.iter().fold(0u32, |m, b| m * 8 + u32::from(b - b'0'));
        if is_gitlink(mode) {
            items.push(Item::Submodule(name));
        } else if is_folder(mode) {
            items.push(Item::Folder(name, id));
        } else if !matches!(mode & 0o170000, 0o100000 | 0o120000) {
            return Err(damaged());
        }
        bytes = rest;
    }
    Ok(items)
}

fn plain_name(name: &[u8]) -> bool {
    let text = String::from_utf8_lossy(name);
    !name.is_empty() && !name.contains(&b'/') && text != "." && text != ".." && !is_dot_git(OsStr::new(text.as_ref()))
}

/// Each tree is read once, however often it appears. With `cached`, one
/// whose answer is kept in memory is not read. The second value is what was
/// listed completely, also when the walk failed.
fn walk_keeping(
    trees: &[Vec<u8>],
    hash: Hash,
    limits: Limits,
    cached: bool,
    fetch: &mut dyn FnMut(&[u8]) -> Result<Vec<u8>, String>,
) -> (Result<Vec<Below>, String>, HashMap<Vec<u8>, Below>) {
    let mut walk = Walk { id_len: hash.len(), limits, cached, known: HashMap::new(), held: 0, fetch };
    let found = trees.iter().map(|id| walk.below(id, 0)).collect();
    (found, walk.known)
}

#[cfg(test)]
fn walk(
    trees: &[Vec<u8>],
    hash: Hash,
    limits: Limits,
    fetch: &mut dyn FnMut(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<Vec<Below>, String> {
    walk_keeping(trees, hash, limits, false, fetch).0
}

struct Walk<'a> {
    id_len: usize,
    limits: Limits,
    cached: bool,
    known: HashMap<Vec<u8>, Below>,
    /// Bytes of the paths in `known`.
    held: usize,
    fetch: &'a mut dyn FnMut(&[u8]) -> Result<Vec<u8>, String>,
}

impl Walk<'_> {
    fn below(&mut self, id: &[u8], depth: usize) -> Result<Below, String> {
        if let Some(known) = self.known.get(id) {
            return Ok(known.clone());
        }
        let kept = if self.cached { cache().get(id) } else { None };
        if let Some(kept) = kept {
            self.hold(id, &kept)?;
            return Ok(kept);
        }
        if depth >= self.limits.depth {
            return Err(TOO_DEEP.into());
        }
        if self.known.len() >= self.limits.trees {
            return Err(TOO_MANY_TREES.into());
        }
        let bytes = (self.fetch)(id)?;
        let mut found = Vec::new();
        for item in parse(&bytes, self.id_len)? {
            match item {
                Item::Submodule(name) => found.push(name.to_vec()),
                Item::Folder(name, id) => {
                    for path in self.below(id, depth + 1)?.iter() {
                        found.push([name, b"/", path].concat());
                        self.check_found(&found)?;
                    }
                }
            }
            self.check_found(&found)?;
        }
        let found = Arc::new(found);
        self.hold(id, &found)?;
        Ok(found)
    }

    fn hold(&mut self, id: &[u8], found: &Below) -> Result<(), String> {
        self.held += found.iter().map(Vec::len).sum::<usize>();
        if self.held > self.limits.paths {
            return Err(TOO_MANY_FOUND.into());
        }
        self.known.insert(id.to_vec(), found.clone());
        Ok(())
    }

    fn check_found(&self, found: &[Vec<u8>]) -> Result<(), String> {
        if found.len() > self.limits.found || found.last().is_some_and(|p| p.len() > 64 << 10) {
            return Err(TOO_MANY_FOUND.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
