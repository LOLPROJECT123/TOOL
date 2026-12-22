//! Reading a skill folder out of a local git repository at an exact commit.
//!
//! Only git objects are read (`ls-tree`, `cat-file`), never the working
//! tree, so uncommitted edits cannot change what is imported. Replace refs
//! are ignored (`GIT_NO_REPLACE_OBJECTS`), so the bytes are the ones the
//! commit id names.

use super::scan::is_hidden_char;
use super::Refusal;
use crate::worktrees::{hardened_git, GitAt};
use std::collections::HashMap;
use std::path::Path;

pub const MAX_FILES: usize = 64;
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 1024 * 1024;
pub const MAX_SKILL_MD_BYTES: u64 = 32 * 1024;
pub const MAX_DESCRIPTION_CHARS: usize = 1024;
/// Prefix of the stored path of a license file taken from the repository
/// root. A colon is refused in skill paths, so it cannot collide.
pub const REPO_PREFIX: &str = "repo:";
pub const LICENSE_NAMES: [&str; 4] = ["license", "license.txt", "license.md", "copying"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFile {
    /// Relative to the skill folder, or `repo:<name>` for a root license.
    pub path: String,
    pub body: String,
    pub executable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrontMatter {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    /// Keys that are not used.
    pub ignored: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The repository folder relative to the workspace ("." for itself).
    pub source_repo: String,
    pub source_path: String,
    pub commit: String,
    /// Sorted by path.
    pub files: Vec<SkillFile>,
    pub front: FrontMatter,
}

fn bad(msg: impl Into<String>) -> Refusal {
    Refusal::Bad(msg.into())
}

pub fn is_commit_id(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_reserved_windows_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
    if matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$" | "clock$") {
        return true;
    }
    ["com", "lpt"].iter().any(|p| {
        stem.strip_prefix(p).is_some_and(|rest| {
            let mut c = rest.chars();
            matches!((c.next(), c.next()), (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None))
        })
    })
}

/// Why a path inside a skill is refused, or `None`.
pub fn path_problem(path: &str) -> Option<&'static str> {
    if path.starts_with('/') {
        return Some("is an absolute path");
    }
    if path.contains("..") {
        return Some("contains \"..\"");
    }
    if path.contains('\\') {
        return Some("contains a backslash");
    }
    if path.contains(':') {
        return Some("contains a colon");
    }
    if path.chars().any(|c| c.is_control() || is_hidden_char(c)) {
        return Some("contains a control or hidden character");
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." {
            return Some("has an empty part");
        }
        if seg.ends_with('.') || seg.ends_with(' ') {
            return Some("has a part ending in a dot or space");
        }
        if is_reserved_windows_name(seg) {
            return Some("uses a name Windows reserves");
        }
    }
    None
}

/// Two names that differ only in letter case would be one file on Windows
/// or macOS. Folders count too.
fn check_case_collisions<'a>(paths: impl Iterator<Item = &'a str>) -> Result<(), Refusal> {
    let mut seen: HashMap<String, (String, bool)> = HashMap::new();
    for path in paths {
        let parts: Vec<&str> = path.split('/').collect();
        for i in 1..=parts.len() {
            let exact = parts[..i].join("/");
            let is_dir = i < parts.len();
            if let Some((other, other_dir)) = seen.insert(exact.to_lowercase(), (exact.clone(), is_dir)) {
                if other != exact || !(is_dir && other_dir) {
                    return Err(bad(format!("Two names differ only in letter case or clash: {:?}.", exact)));
                }
            }
        }
    }
    Ok(())
}

fn git(repo: &Path, args: &[&str]) -> Result<std::process::Output, Refusal> {
    let at = GitAt::repo(repo);
    hardened_git(&at)
        .map_err(|e| bad(e.to_string()))?
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .args(args)
        .output()
        .map_err(|e| Refusal::Internal(format!("git could not be started: {}", e)))
}

fn git_stdout(repo: &Path, args: &[&str]) -> Result<Vec<u8>, Refusal> {
    let out = git(repo, args)?;
    if !out.status.success() {
        return Err(bad(format!("git {} failed: {}", args[0], String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(out.stdout)
}

struct TreeEntry {
    mode: String,
    oid: String,
    size: u64,
    /// Full path from the repository root.
    path: Vec<u8>,
}

fn parse_tree(raw: &[u8]) -> Result<Vec<TreeEntry>, Refusal> {
    let mut out = Vec::new();
    for rec in raw.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let tab = rec.iter().position(|b| *b == b'\t').ok_or_else(|| bad("git ls-tree output was not understood."))?;
        let meta = String::from_utf8_lossy(&rec[..tab]);
        let mut it = meta.split_whitespace();
        let (Some(mode), Some(_type), Some(oid), Some(size)) = (it.next(), it.next(), it.next(), it.next()) else {
            return Err(bad("git ls-tree output was not understood."));
        };
        out.push(TreeEntry {
            mode: mode.into(),
            oid: oid.into(),
            size: size.parse().unwrap_or(0),
            path: rec[tab + 1..].to_vec(),
        });
    }
    Ok(out)
}

fn check_kind(e: &TreeEntry, shown: &str) -> Result<(), Refusal> {
    match e.mode.as_str() {
        "120000" => Err(bad(format!("{:?} is a symlink. Skills with symlinks are not imported.", shown))),
        "160000" => Err(bad(format!("{:?} is a submodule. Skills with submodules are not imported.", shown))),
        _ => Ok(()),
    }
}

fn check_size(e: &TreeEntry, shown: &str) -> Result<(), Refusal> {
    if e.size > MAX_FILE_BYTES {
        return Err(bad(format!("{:?} is larger than 256 KiB.", shown)));
    }
    Ok(())
}

fn read_text(repo: &Path, e: &TreeEntry, shown: &str) -> Result<String, Refusal> {
    let bytes = git_stdout(repo, &["cat-file", "blob", &e.oid])?;
    if bytes.len() as u64 != e.size {
        return Err(bad(format!("{:?} could not be read completely.", shown)));
    }
    if bytes.contains(&0) {
        return Err(bad(format!("{:?} is not a text file (it contains a NUL byte).", shown)));
    }
    String::from_utf8(bytes).map_err(|_| bad(format!("{:?} is not UTF-8 text.", shown)))
}

/// Read the skill folder `path` of `repo_path` at `commit`. Nothing is
/// stored; any problem refuses the whole import.
pub fn read(workspace: &Path, repo_path: &str, commit: &str, path: &str) -> Result<Snapshot, Refusal> {
    if !is_commit_id(commit) {
        return Err(bad("Pin an exact commit: give its full id (40 or 64 lowercase hex characters), not a branch, tag, short id or HEAD."));
    }
    if !path.is_empty() {
        if let Some(why) = path_problem(path) {
            return Err(bad(format!("The skill folder {}.", why)));
        }
    }
    let repo = crate::egress::cred_proxy::handoff::confine_repo(workspace, repo_path).map_err(|e| bad(e.to_string()))?;
    let ws = workspace.canonicalize().map_err(|_| bad("The gateway workspace folder does not exist."))?;
    let rel = repo
        .strip_prefix(&ws)
        .map_err(|_| bad("repo_path must be inside the gateway workspace."))?
        .to_string_lossy()
        .replace('\\', "/");
    let source_repo = if rel.is_empty() { ".".to_string() } else { rel };

    let spec = format!("{}^{{commit}}", commit);
    let out = git(&repo, &["rev-parse", "--verify", "--quiet", &spec])?;
    if !out.status.success() || String::from_utf8_lossy(&out.stdout).trim() != commit {
        return Err(bad("Pin an exact commit: that id is not a commit in this repository."));
    }

    let mut args = vec!["ls-tree", "-r", "-z", "-l", "--full-tree", commit];
    if !path.is_empty() {
        args.extend(["--", path]);
    }
    let prefix = if path.is_empty() { String::new() } else { format!("{}/", path) };
    let mut picked: Vec<(String, TreeEntry)> = Vec::new();
    for e in parse_tree(&git_stdout(&repo, &args)?)? {
        let Some(tail) = e.path.strip_prefix(prefix.as_bytes()) else { continue };
        if picked.len() == MAX_FILES {
            return Err(bad(format!("The skill has more than {} files.", MAX_FILES)));
        }
        let name = std::str::from_utf8(tail)
            .map_err(|_| bad("A file name in the skill is not valid UTF-8."))?
            .to_string();
        check_kind(&e, &name)?;
        if let Some(why) = path_problem(&name) {
            return Err(bad(format!("The file name {:?} {}.", name, why)));
        }
        check_size(&e, &name)?;
        picked.push((name, e));
    }
    check_case_collisions(picked.iter().map(|(n, _)| n.as_str()))?;
    match picked.iter().find(|(n, _)| n == "SKILL.md") {
        None => return Err(bad("There is no SKILL.md in this folder at this commit.")),
        Some((_, e)) if e.size > MAX_SKILL_MD_BYTES => return Err(bad("SKILL.md is larger than 32 KiB.")),
        Some(_) => {}
    }

    // No license in the skill folder: take the repository root's, from the
    // same commit.
    if !picked.iter().any(|(n, _)| LICENSE_NAMES.contains(&n.to_ascii_lowercase().as_str())) {
        for e in parse_tree(&git_stdout(&repo, &["ls-tree", "-z", "-l", "--full-tree", commit])?)? {
            let Ok(name) = std::str::from_utf8(&e.path).map(str::to_string) else { continue };
            if !LICENSE_NAMES.contains(&name.to_ascii_lowercase().as_str()) || e.mode == "040000" {
                continue;
            }
            check_kind(&e, &name)?;
            check_size(&e, &name)?;
            picked.push((format!("{}{}", REPO_PREFIX, name), e));
        }
    }
    let total: u64 = picked.iter().map(|(_, e)| e.size).sum();
    if total > MAX_TOTAL_BYTES {
        return Err(bad("The skill is larger than 1 MiB in total."));
    }

    let mut files = Vec::with_capacity(picked.len());
    for (name, e) in &picked {
        files.push(SkillFile { path: name.clone(), body: read_text(&repo, e, name)?, executable: e.mode == "100755" });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let skill_md = files.iter().find(|f| f.path == "SKILL.md").ok_or_else(|| bad("There is no SKILL.md."))?;
    let (front, _) = front_matter(&skill_md.body).map_err(bad)?;
    Ok(Snapshot { source_repo, source_path: path.to_string(), commit: commit.to_string(), files, front })
}

fn unquote(value: &str) -> Result<&str, ()> {
    match value.chars().next() {
        Some(q @ ('"' | '\'')) => {
            if value.len() >= 2 && value.ends_with(q) {
                Ok(&value[1..value.len() - 1])
            } else {
                Err(())
            }
        }
        _ => Ok(value),
    }
}

fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=64).contains(&b.len())
        && b[0] != b'-'
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Minimal front-matter reader: `---`, single-line `key: value` pairs,
/// `---`. Returns the fields and the Markdown body after it. Other keys may
/// have block or list values; `name`, `description` and `license` may not.
pub fn front_matter(text: &str) -> Result<(FrontMatter, &str), String> {
    const USED: [&str; 3] = ["name", "description", "license"];
    // A byte-order mark is left for the scan to report.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().unwrap_or("");
    if first.trim_end() != "---" {
        return Err("SKILL.md must start with a --- front matter block.".into());
    }
    let mut offset = first.len();
    let mut values: Vec<(String, String)> = Vec::new();
    for line in lines {
        offset += line.len();
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim_end() == "---" {
            return finish_front_matter(values).map(|f| (f, &text[offset..]));
        }
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) || line == "-" || line.starts_with("- ") {
            match values.last() {
                Some((k, _)) if !USED.contains(&k.as_str()) => continue,
                _ => return Err("name, description and license must each be on a single line.".into()),
            }
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err("The front matter has a line that is not \"key: value\".".into());
        };
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
            return Err("The front matter has a key that is not a simple word.".into());
        }
        if values.iter().any(|(k, _)| k == key) {
            return Err("The front matter repeats a key.".into());
        }
        values.push((key.to_string(), value.trim().to_string()));
    }
    Err("The front matter has no closing ---.".into())
}

fn finish_front_matter(values: Vec<(String, String)>) -> Result<FrontMatter, String> {
    let mut out = FrontMatter::default();
    for (key, raw) in values {
        if !matches!(key.as_str(), "name" | "description" | "license") {
            out.ignored.push(key);
            continue;
        }
        if raw.starts_with(['|', '>', '&', '*', '[', '{', '!']) {
            return Err(format!("{} must be plain text on one line.", key));
        }
        let value = unquote(&raw).map_err(|_| format!("{} has a quote that is not closed.", key))?;
        match key.as_str() {
            "name" => out.name = value.to_string(),
            "description" => out.description = value.to_string(),
            _ => out.license = Some(value.to_string()),
        }
    }
    if !valid_name(&out.name) {
        return Err("name is required: 1 to 64 lowercase letters, digits or hyphens, not starting with a hyphen.".into());
    }
    let chars = out.description.chars().count();
    if !(1..=MAX_DESCRIPTION_CHARS).contains(&chars) {
        return Err("description is required: 1 to 1024 characters on one line.".into());
    }
    if out.license.as_deref().is_some_and(str::is_empty) {
        return Err("license is empty.".into());
    }
    Ok(out)
}
