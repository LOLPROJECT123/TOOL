//! Where a workspace's git settings are.
//!
//! Sandboxed commands work on a repository's files and history; its settings
//! are changed from a normal terminal. This module lists what stays
//! read-only while a command runs. `git_hooks_hold` (Windows) and
//! `git_rules` (Linux, macOS) apply the list.
//!
//! When the list can't be made with certainty, the answer is an error and the
//! command is not run. Scanning changes nothing; `create_missing_folders` is
//! a separate step.

use super::git_index;
use super::git_look::named_in;
use super::git_trees;
use super::project_files::{open_folder, walk_tree, Child, Held, Level, Listed as Entry, Not, NotOpened, Visit, MAX_DEPTH};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::FileType;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};

/// Directory entries one scan may look at. Counted, not timed. The whole
/// workspace is listed (names and types only, links never entered).
const MAX_ENTRIES: usize = 1_000_000;
/// Largest settings or pointer file that is read.
const MAX_SETTINGS_BYTES: u64 = 1 << 20;
/// How deep settings files may include each other.
const MAX_INCLUDE_LEVELS: usize = 10;
/// Links followed from one entry of a hooks folder.
const MAX_LINKS_FOLLOWED: usize = 40;
/// Places looked at for Git for Windows' own settings, and folders listed in
/// one folder to find them.
#[cfg(windows)]
const MAX_PLACES: usize = 256;
pub(crate) const LINK_FIX: &str = "is a link: replace it with a real copy (folder or file) from a normal terminal";
pub(crate) const SECOND_NAME_FIX: &str =
    "has another name outside the hooks folders: replace it with a real copy from a normal terminal";
#[cfg(windows)]
pub(crate) const MORE: &str = "docs/windows-sandbox.md, \"If TOOL says the hooks folder is a link\"";
#[cfg(not(windows))]
pub(crate) const MORE: &str = "docs/linux-macos-sandbox.md, \"If TOOL says the hooks folder is a link\"";

/// Files of a git folder that stay as they are, where present.
const FROZEN_FILES: [&str; 7] =
    ["config", "config.worktree", "commondir", "gitdir", "info/exclude", "info/attributes", "objects/info/alternates"];

/// Added to the output of a command whose change to them was turned down.
/// How every line that says to run git begins and ends: git runs what a
/// repository's settings and hooks say.
const THEIRS: &str = "If this repository is yours, run";

pub(super) fn if_yours(command: &str) -> String {
    if_yours_in(command, "")
}

/// `for_what` follows the command.
pub(super) fn if_yours_in(command: &str, for_what: &str) -> String {
    format!("{THEIRS} `{command}`{for_what} in a normal terminal. If a command made it, look at its settings and hooks first, or remove it.")
}

pub(crate) const NOT_SAVED_NOTE: &str = "Sandboxed commands cannot change a repository's git folder or settings. If this repository is yours, commit from a normal terminal. If a command made it, look at its settings and hooks first, or remove it.";

/// Set for every sandboxed command: hook installers that honor these do
/// nothing.
pub(crate) const HOOK_INSTALLER_ENV: [(&str, &str); 4] = [
    ("HUSKY", "0"),
    ("HUSKY_SKIP_INSTALL", "1"),
    ("SKIP_INSTALL_SIMPLE_GIT_HOOKS", "1"),
    ("CARGO_HUSKY_DONT_INSTALL_HOOKS", "true"),
];

/// The message for a command that is not started.
pub(crate) fn refused(reason: &str) -> String {
    // Some refusals are a whole line already.
    if reason.starts_with("Not run: ") {
        return reason.to_string();
    }
    // A sentence brings its own full stop.
    let reason = reason.strip_suffix('.').unwrap_or(reason);
    format!("Not run: TOOL could not keep this repository's git settings read-only for this command ({}).", reason)
}

/// What stays read-only in one workspace. All paths are canonical.
#[derive(Debug, Clone, Default)]
pub(crate) struct GitMap {
    pub workspace: PathBuf,
    /// Git folders inside the workspace.
    #[cfg_attr(windows, allow(dead_code))]
    pub git_dirs: Vec<PathBuf>,
    /// Existing files whose content and name stay as they are.
    pub files: Vec<PathBuf>,
    /// Hooks folders whose whole content stays as it is. Some may not exist
    /// until `create_missing_folders` has run.
    pub hooks_dirs: Vec<PathBuf>,
    /// Submodule folders (or files in their place) without a `.git`. Each
    /// is kept as a whole. All of them exist.
    pub submodule_dirs: Vec<PathBuf>,
    /// Links in those folders and where they point.
    #[allow(dead_code)]
    pub link_targets: Vec<(PathBuf, PathBuf)>,
    /// Folders that keep their name (their content may change), parents
    /// first. The workspace itself is not listed.
    #[cfg_attr(windows, allow(dead_code))]
    pub names: Vec<PathBuf>,
}

impl GitMap {
    /// Make the hooks folders that are missing, so there is something to keep
    /// read-only.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn create_missing_folders(&self) -> Result<(), String> {
        for d in &self.hooks_dirs {
            std::fs::create_dir_all(d).map_err(|e| format!("could not create {}: {}", d.display(), e))?;
        }
        Ok(())
    }

    /// `NOT_SAVED_NOTE` when the output shows that a change to a listed item
    /// was turned down.
    pub fn note_for_output(&self, stdout: &[u8], stderr: &[u8]) -> Option<&'static str> {
        const DENIED: [&str; 7] = [
            "access is denied",
            "being used by another process",
            "permission denied",
            "read-only file system",
            "operation not permitted",
            "device or resource busy",
            "insufficient permission",
        ];
        const GIT: [&str; 2] = ["could not write config file", "could not lock config file"];
        if self.files.is_empty() && self.hooks_dirs.is_empty() && self.git_dirs.is_empty() {
            return None;
        }
        let text = format!("{}\n{}", String::from_utf8_lossy(stdout), String::from_utf8_lossy(stderr))
            .to_lowercase()
            .replace('\\', "/");
        if GIT.iter().any(|g| text.contains(g)) {
            return Some(NOT_SAVED_NOTE);
        }
        let listed: Vec<String> = self
            .git_dirs
            .iter()
            .chain(self.files.iter())
            .chain(self.hooks_dirs.iter())
            .map(|p| p.strip_prefix(&self.workspace).unwrap_or(p).to_string_lossy().to_lowercase().replace('\\', "/"))
            .filter(|rel| !rel.is_empty())
            .collect();
        // Anything in a git folder, or a listed item by its name (not as the
        // start of a longer one).
        let named = |line: &str| {
            line.contains(".git/")
                || listed.iter().any(|rel| {
                    line.match_indices(rel.as_str())
                        .any(|(at, _)| !line[at + rel.len()..].starts_with(|c: char| c.is_alphanumeric()))
                })
        };
        // Some programs print the path on the line before the error.
        let lines: Vec<&str> = text.lines().collect();
        lines
            .iter()
            .enumerate()
            .any(|(i, l)| DENIED.iter().any(|d| l.contains(d)) && (named(l) || (i > 0 && named(lines[i - 1]))))
            .then_some(NOT_SAVED_NOTE)
    }
}

/// List what stays read-only in `workspace`.
pub(crate) fn scan(workspace: &Path) -> Result<GitMap, String> {
    let template = std::env::var_os("GIT_TEMPLATE_DIR");
    let outer = outer_settings_files(workspace)?;
    scan_full(workspace, MAX_ENTRIES, &outer, home_folders(), template, git_reads_optional(workspace))
}

/// Whether every git that could read these settings reads `:(optional)`. Asked
/// once per start; without such an answer from each one the letters are part of
/// a name.
fn git_reads_optional(workspace: &Path) -> bool {
    static ANSWER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANSWER.get_or_init(|| {
        let ask = |git: &Path| {
            let out = super::scrubbed_host_command(git).arg("--version").output().ok()?;
            out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        };
        gits_asked(workspace).is_ok_and(|gits| all_read_optional(&gits, &ask))
    })
}

fn all_read_optional(gits: &[PathBuf], ask: &dyn Fn(&Path) -> Option<String>) -> bool {
    !gits.is_empty() && gits.iter().all(|git| ask(git).is_some_and(|text| version_reads_optional(&text)))
}

/// Linux and macOS: the git on `PATH`.
#[cfg(not(windows))]
fn gits_asked(_workspace: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(vec![PathBuf::from("git")])
}

/// `text` is what `git --version` prints.
fn version_reads_optional(text: &str) -> bool {
    let Some(version) = text.trim().strip_prefix("git version ") else { return false };
    let mut numbers = version.split('.').map(|n| n.parse::<u32>().ok());
    let (Some(Some(major)), Some(Some(minor))) = (numbers.next(), numbers.next()) else { return false };
    (major, minor) >= (2, 52)
}

#[cfg(test)]
fn scan_capped(workspace: &Path, max_entries: usize) -> Result<GitMap, String> {
    scan_with(workspace, max_entries, &[])
}

/// `outer` are the settings files that apply to every repository (the
/// owner's and the system's). They are only read.
#[cfg(test)]
fn scan_with(workspace: &Path, max_entries: usize, outer: &[PathBuf]) -> Result<GitMap, String> {
    scan_in(workspace, max_entries, outer, home_folders())
}

/// `homes` are the folders a leading `~` in a setting can stand for.
#[cfg(test)]
fn scan_in(workspace: &Path, max_entries: usize, outer: &[PathBuf], homes: Vec<PathBuf>) -> Result<GitMap, String> {
    scan_full(workspace, max_entries, outer, homes, None, true)
}

/// `template` is the gateway's `GIT_TEMPLATE_DIR`.
fn scan_full(
    workspace: &Path,
    max_entries: usize,
    outer: &[PathBuf],
    homes: Vec<PathBuf>,
    template: Option<std::ffi::OsString>,
    reads_optional: bool,
) -> Result<GitMap, String> {
    let ws = canonical(workspace).map_err(|e| format!("the workspace could not be read: {}", e))?;
    // The rules of macOS match letters, and it takes other letter case for a
    // name: paths are named as the disk spells them.
    let mut listed = Listed::default();
    let mut spelled = |paths: Vec<PathBuf>| -> Vec<PathBuf> {
        match cfg!(target_os = "macos") {
            true => paths.iter().map(|p| spelled_in(&ws, p, &mut listed)).collect(),
            false => paths,
        }
    };
    let (homes, outer) = (spelled(homes), spelled(outer.to_vec()));
    let mut s = Scan { ws: ws.clone(), left: max_entries, max: max_entries, homes, reads_optional, ..Default::default() };
    if root_is_a_git_folder(&ws) {
        s.add_git_dir(ws.clone());
    }
    s.walk()?;
    while let Some(g) = s.queue.pop() {
        s.visit_git_dir(&g)?;
    }
    s.hooks_from_settings()?;
    s.hooks_from_outside(&outer)?;
    if let Some(value) = template {
        let value = value.to_str().ok_or(
            "GIT_TEMPLATE_DIR is not valid text, so the folder it names cannot be told: set it again or unset it, then restart TOOL.",
        )?;
        s.template_value("GIT_TEMPLATE_DIR", "unset it, then restart TOOL", value, false)?;
    }
    s.submodule_folders()?;
    s.check_second_names()?;
    s.finish()
}

/// The owner's and the system's git settings files, where git looks for them.
#[cfg(not(windows))]
fn outer_settings_files(workspace: &Path) -> Result<Vec<PathBuf>, String> {
    let system = ["/etc/gitconfig", "/usr/local/etc/gitconfig", "/opt/homebrew/etc/gitconfig"].map(PathBuf::from);
    let ws = canonical(workspace).map_err(|e| format!("the workspace could not be read: {}", e))?;
    unix_settings_files(&|k| std::env::var_os(k), &system, &ws)
}

/// The settings files of Linux and macOS. A variable adds a file and takes
/// none away: the owner's terminal may not have the variables TOOL was
/// started with, so every file git could read counts.
#[cfg_attr(windows, allow(dead_code))]
fn unix_settings_files(
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    system: &[PathBuf],
    ws: &Path,
) -> Result<Vec<PathBuf>, String> {
    let named = whole_settings_variables(env)?;
    let var = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let homes = match var("HOME").or_else(|| var("USERPROFILE")) {
        Some(home) => vec![home],
        None => home_folders(),
    };
    let mut files = Vec::new();
    files.extend(var("GIT_CONFIG_GLOBAL"));
    files.extend(var("GIT_CONFIG_SYSTEM"));
    files.extend(var("XDG_CONFIG_HOME").map(|x| x.join("git").join("config")));
    for home in homes {
        files.push(home.join(".gitconfig"));
        files.push(home.join(".config").join("git").join("config"));
    }
    files.extend_from_slice(system);
    none_could_be_made(&files, &named, ws)?;
    let mut seen = BTreeSet::new();
    files.retain(|f| f.is_absolute() && f.is_file() && seen.insert(f.clone()));
    Ok(files)
}

/// git reads a relative settings file named by a variable from the top folder
/// of each repository, so no one file can be kept. Gives back the files the
/// variables name.
fn whole_settings_variables(env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Result<Vec<(&'static str, PathBuf)>, String> {
    let mut named = Vec::new();
    const VARIABLES: [(&str, &[&str]); 3] =
        [("GIT_CONFIG_GLOBAL", &[]), ("GIT_CONFIG_SYSTEM", &[]), ("XDG_CONFIG_HOME", &["git", "config"])];
    for (name, below) in VARIABLES {
        let Some(value) = env(name).filter(|v| !v.is_empty()) else { continue };
        // git's ways to say "no file".
        if below.is_empty() && (value.to_str() == Some("/dev/null") || (cfg!(windows) && value.eq_ignore_ascii_case("nul"))) {
            continue;
        }
        let mut file = PathBuf::from(value);
        // On Windows a path without a drive is not a full one.
        if !file.is_absolute() {
            return Err(format!(
                "{name} is a relative path, which git reads from each repository's top folder: unset it or write it in full, then restart TOOL."
            ));
        }
        file.extend(below);
        named.push((name, file));
    }
    Ok(named)
}

/// A settings file that is not there is left out, unless a command could make
/// it: git would then read it. `named` are the files that variables name.
fn none_could_be_made(files: &[PathBuf], named: &[(&str, PathBuf)], ws: &Path) -> Result<(), String> {
    // On Windows a settings file in the project is turned down, so making it
    // there would not help.
    let create = if cfg!(windows) { "" } else { "create it (empty), or " };
    let here = top_key(ws).map_err(|u| u.say())?;
    for file in files.iter().filter(|f| f.is_absolute()) {
        if !could_be_made_in(file, here)? {
            continue;
        }
        let shown = plain(file);
        return Err(match named.iter().find(|(_, f)| f == file) {
            Some((name, _)) => format!(
                "{name} names a git settings file, {shown}, that is not there and would be made in this project, so a command could make it and git would read it: {create}name a file outside the project or unset the variable, then restart TOOL."
            ),
            None => format!(
                "git looks for your settings in {shown}. That file is not there and would be made in this project, so a command could make it and git would read it: {create}open a project folder that does not hold that place."
            ),
        });
    }
    Ok(())
}

/// Why it cannot be told whether something lies in a folder.
#[derive(Debug)]
enum Untold {
    Unreadable(PathBuf),
    NoNumbers(PathBuf),
    NoDrive(PathBuf),
}

impl Untold {
    /// The reason and what to do, for the owner.
    fn say(&self) -> String {
        match self {
            Untold::Unreadable(at) => format!(
                "{} could not be read, so whether a command could make a git settings file or hooks folder cannot be told: give your account read access to that folder, or change the variable that names it, then restart TOOL.",
                plain(at)
            ),
            Untold::NoNumbers(at) => format!(
                "{}: this disk gives folders no numbers that TOOL can use: open the project on another disk.",
                plain(at)
            ),
            Untold::NoDrive(root) => format!(
                "the drive {} is not there: connect it, or change the variable or setting that names it (HOME, or HOMEDRIVE and HOMEPATH), then restart TOOL.",
                plain(root)
            ),
        }
    }
}

/// The drive of `path`, when nothing on the way up to it is there.
fn missing_drive(path: &Path) -> Untold {
    Untold::NoDrive(path.ancestors().last().unwrap_or(path).to_path_buf())
}

/// Where `path` would be made. Links are followed by hand where the system
/// cannot name a path, so that one which leads nowhere counts too.
fn place_of(path: &Path) -> Result<PathBuf, Untold> {
    let mut path = path.to_path_buf();
    for _ in 0..=MAX_LINKS_FOLLOWED {
        let nearest = path.ancestors().find_map(|a| canonical(a).ok().map(|c| (a, c)));
        let Some((above, real)) = nearest else { return Err(missing_drive(&path)) };
        let Ok(rest) = path.strip_prefix(above) else { return Err(Untold::Unreadable(path)) };
        let mut parts = rest.components();
        let Some(first) = parts.next() else { return Ok(real) };
        let next = real.join(first);
        match std::fs::symlink_metadata(&next) {
            Ok(m) if m.file_type().is_symlink() => {
                let Ok(target) = std::fs::read_link(&next) else { return Err(Untold::Unreadable(next)) };
                let target = super::strip_verbatim_prefix(&target);
                let mut to = real.clone();
                for part in target.components() {
                    match part {
                        Component::ParentDir => {
                            to.pop();
                        }
                        Component::CurDir => {}
                        other => to.push(other),
                    }
                }
                to.extend(parts);
                path = to;
            }
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(real.join(rest)),
            _ => return Err(Untold::Unreadable(next)),
        }
    }
    Err(Untold::Unreadable(path))
}

/// Which folder or file a name is: volume and number.
type Key = (u64, u64);

fn folder_key(path: &Path) -> std::io::Result<Key> {
    #[cfg(test)]
    held_back(path)?;
    #[cfg(test)]
    if let Some(answer) = TOLD.with(|t| t.borrow().as_ref().filter(|(at, _)| at == path).map(|(_, key)| *key)) {
        return answer.ok_or_else(|| ErrorKind::PermissionDenied.into());
    }
    Ok(identity(path)?.key)
}

/// A disk that keeps no numbers answers with none or with all ones.
fn no_number(key: Key) -> bool {
    key.1 == 0 || key.1 == u64::MAX
}

/// The key of a folder that others are compared with.
fn top_key(folder: &Path) -> Result<Key, Untold> {
    match folder_key(folder) {
        Ok(key) if no_number(key) => Err(Untold::NoNumbers(folder.to_path_buf())),
        Ok(key) => Ok(key),
        Err(_) => Err(Untold::Unreadable(folder.to_path_buf())),
    }
}

/// Whether `path` is the folder `top` or lies below it, by which folder each
/// name above it is and not by how it is spelled. Only the names on the way up
/// are asked for.
fn lies_in(path: &Path, top: Key) -> Result<bool, Untold> {
    // Windows: the workspace is on this computer's own disks, so a place on a
    // share is outside it. Its server is not asked.
    if cfg!(windows) && super::names_a_share(path) {
        return Ok(false);
    }
    let mut untold = None;
    for above in path.ancestors() {
        match folder_key(above) {
            // On another volume than `top` it is another folder all the same.
            Ok(key) if no_number(key) => {
                if key.0 == top.0 {
                    untold.get_or_insert_with(|| Untold::NoNumbers(above.to_path_buf()));
                }
            }
            Ok(key) if key == top => return Ok(true),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(_) => {
                untold.get_or_insert_with(|| Untold::Unreadable(above.to_path_buf()));
            }
        }
    }
    untold.map_or(Ok(false), Err)
}

/// Whether `folder` is not there and a command could make it: the nearest folder
/// above it that is there lies in the workspace and in none of its git folders.
fn could_be_made(folder: &Path, ws: &Path, git_dirs: &BTreeSet<PathBuf>) -> Result<bool, Untold> {
    if std::fs::symlink_metadata(folder).is_ok() {
        return Ok(false);
    }
    let nearest = folder.ancestors().skip(1).find_map(|a| canonical(a).ok());
    let Some(nearest) = nearest else { return Err(missing_drive(folder)) };
    if !lies_in(&nearest, top_key(ws)?)? {
        return Ok(false);
    }
    for git_dir in git_dirs {
        if lies_in(&nearest, top_key(git_dir)?)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `file` is not there, and the place where it would be made is in the
/// workspace.
fn could_be_made_in(file: &Path, ws: Key) -> Result<bool, String> {
    if std::fs::metadata(file).is_ok_and(|m| m.is_file()) {
        return Ok(false);
    }
    place_of(file)
        .and_then(|place| lies_in(&place, ws))
        .map_err(|u| format!("where the settings file {} leads could not be told: {}", plain(file), u.say()))
}

#[cfg(not(windows))]
fn home_folders() -> Vec<PathBuf> {
    dirs::home_dir().into_iter().collect()
}

/// What this computer says about where git may be.
#[cfg(windows)]
struct Computer<'a> {
    var: &'a dyn Fn(&str) -> Option<std::ffi::OsString>,
    /// The entries of `PATH`.
    path: Vec<PathBuf>,
    /// The folders Git for Windows' installer recorded in the registry.
    installed: Vec<PathBuf>,
    /// The home folders: the same ones `~` stands for in a setting.
    homes: Vec<PathBuf>,
}

/// The settings files of the owner and of every git found in a usual place.
/// Which of those gits the owner uses is not guessed: every file is read.
#[cfg(windows)]
fn outer_settings_files(workspace: &Path) -> Result<Vec<PathBuf>, String> {
    this_computer(workspace, windows_settings_files)
}

/// Windows: every git whose settings are read.
#[cfg(windows)]
fn gits_asked(workspace: &Path) -> Result<Vec<PathBuf>, String> {
    this_computer(workspace, windows_gits)
}

#[cfg(windows)]
fn this_computer<T>(workspace: &Path, ask: fn(&Computer, &Path) -> Result<T, String>) -> Result<T, String> {
    let var = |k: &str| std::env::var_os(k);
    let computer = Computer {
        var: &var,
        path: var("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default(),
        installed: installed_git(),
        homes: home_folders(),
    };
    let ws = canonical(workspace).map_err(|e| format!("the workspace could not be read: {}", e))?;
    ask(&computer, &ws)
}

/// The `git.exe` of every installation found, and each one on `PATH`. None
/// that lies in the workspace is listed, so none of those is started.
#[cfg(windows)]
fn windows_gits(computer: &Computer, ws: &Path) -> Result<Vec<PathBuf>, String> {
    let here = top_key(ws).map_err(|u| u.say())?;
    // Where it cannot be told, it counts as inside: not started.
    let inside = |p: &Path| canonical(p).ok().and_then(|real| lies_in(&real, here).ok()).unwrap_or(true);
    let mut roots = install_roots(computer, &computer.homes)?;
    roots.extend(path_roots(&computer.path, &inside)?);
    let folders = ["cmd", "bin"].into_iter().map(PathBuf::from).chain(PLATFORMS.iter().map(|p| Path::new(p).join("bin")));
    let folders: Vec<PathBuf> = folders.collect();
    let mut found: BTreeSet<PathBuf> = roots.iter().flat_map(|r| folders.iter().map(|f| r.join(f).join("git.exe"))).collect();
    // As for the roots, nothing on a network is contacted.
    for entry in computer.path.iter().filter(|e| e.is_absolute()) {
        let Ok(folder) = follow(Path::new(""), entry, 0) else { continue };
        found.extend(follow(Path::new(""), &folder.join("git.exe"), 0).ok());
    }
    Ok(found.into_iter().filter(|git| git.is_file() && !inside(git)).collect())
}

#[cfg(windows)]
fn home_folders() -> Vec<PathBuf> {
    let mut homes = windows_homes(&|k| std::env::var_os(k));
    homes.extend(dirs::home_dir().filter(|h| !homes.contains(h)));
    homes
}

/// Git for Windows takes `HOME`; without it, `HOMEDRIVE` and `HOMEPATH` if
/// that folder is there, else `USERPROFILE`. All of them count here.
#[cfg(windows)]
fn windows_homes(var: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let set = |k: &str| var(k).filter(|v| !v.is_empty());
    let joined = set("HOMEDRIVE").zip(set("HOMEPATH")).map(|(mut drive, path)| {
        drive.push(path);
        drive
    });
    let mut homes = Vec::new();
    for home in [set("HOME"), joined, set("USERPROFILE")].into_iter().flatten().map(PathBuf::from) {
        if home.is_absolute() && !homes.contains(&home) {
            homes.push(home);
        }
    }
    homes
}

#[cfg(windows)]
fn windows_settings_files(computer: &Computer, ws: &Path) -> Result<Vec<PathBuf>, String> {
    let var = |k: &str| (computer.var)(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let named = whole_settings_variables(computer.var)?;
    let homes = &computer.homes;
    let mut files = Vec::new();
    files.extend(var("GIT_CONFIG_GLOBAL"));
    files.extend(var("GIT_CONFIG_SYSTEM"));
    files.extend(var("XDG_CONFIG_HOME").map(|x| x.join("git").join("config")));
    for home in homes {
        files.push(home.join(".gitconfig"));
        files.push(home.join(".config").join("git").join("config"));
    }
    files.extend(var("ProgramData").map(|p| p.join("Git").join("config")));
    for root in install_roots(computer, homes)? {
        files.extend(system_files(&root));
    }
    // A project must not be able to steer commands through `PATH`.
    let inside = |p: &Path| canonical(p).unwrap_or_else(|_| p.to_path_buf()).starts_with(ws);
    for root in path_roots(&computer.path, &inside)? {
        files.extend(system_files(&root).into_iter().filter(|f| !inside(f)));
    }
    none_could_be_made(&files, &named, ws)?;
    let mut seen = BTreeSet::new();
    // A file that is there but cannot be looked at stays, so that reading it
    // stops the command.
    files.retain(|f| {
        f.is_absolute()
            && seen.insert(f.clone())
            && !matches!(std::fs::metadata(f), Err(e) if e.kind() == ErrorKind::NotFound)
    });
    Ok(files)
}

/// The folders of an installation that hold the programs of one platform.
#[cfg(windows)]
const PLATFORMS: [&str; 5] = ["mingw64", "mingw32", "clangarm64", "ucrt64", "clang64"];

#[cfg(windows)]
fn system_files(root: &Path) -> Vec<PathBuf> {
    let prefixes = std::iter::once(root.to_path_buf()).chain(PLATFORMS.iter().map(|p| root.join(p)));
    prefixes.map(|p| p.join("etc").join("gitconfig")).collect()
}

/// The usual places of an installation. Only named folders are listed.
#[cfg(windows)]
fn install_roots(computer: &Computer, homes: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let var = |k: &str| (computer.var)(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut roots = computer.installed.clone();
    for programs in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"].into_iter().filter_map(var) {
        roots.push(programs.join("Git"));
        for year in folders(&programs.join("Microsoft Visual Studio"))? {
            for edition in folders(&year)? {
                roots.push(edition.join(r"Common7\IDE\CommonExtensions\Microsoft\TeamFoundation\Team Explorer\Git"));
            }
        }
    }
    if let Some(local) = var("LOCALAPPDATA") {
        roots.push(local.join("Programs").join("Git"));
        for app in folders(&local.join("GitHubDesktop"))? {
            if app.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().starts_with("app-")) {
                roots.push(app.join(r"resources\app\git"));
            }
        }
    }
    let scoop = [var("SCOOP"), var("SCOOP_GLOBAL"), var("ProgramData").map(|p| p.join("scoop"))];
    for scoop in scoop.into_iter().flatten().chain(homes.iter().map(|h| h.join("scoop"))) {
        roots.push(scoop.join(r"apps\git\current"));
    }
    roots.sort();
    roots.dedup();
    if roots.len() > MAX_PLACES {
        return Err(format!("there are more than {MAX_PLACES} places that could hold git settings"));
    }
    Ok(roots)
}

/// The folders in `dir`; none when `dir` is not there.
#[cfg(windows)]
fn folders(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let unreadable = |e: std::io::Error| format!("{} could not be read: {}", dir.display(), e);
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unreadable(e)),
    };
    let mut out = Vec::new();
    for (count, entry) in entries.enumerate() {
        if count == MAX_PLACES {
            return Err(format!("{} holds too many entries to look for git in", dir.display()));
        }
        let path = entry.map_err(unreadable)?.path();
        if path.is_dir() {
            out.push(path);
        }
    }
    Ok(out)
}

/// The installation above each `git.exe` on `PATH`. Nothing is started.
/// Entries that are not absolute, lie on a network or in the workspace are
/// left out, without being contacted if they are on a network.
#[cfg(windows)]
fn path_roots(path: &[PathBuf], inside: &dyn Fn(&Path) -> bool) -> Result<Vec<PathBuf>, String> {
    let mut roots = BTreeSet::new();
    for entry in path {
        if !entry.is_absolute() {
            continue;
        }
        let Ok(folder) = follow(Path::new(""), entry, 0) else { continue };
        if !follow(Path::new(""), &folder.join("git.exe"), 0).is_ok_and(|exe| exe.is_file()) {
            continue;
        }
        let Some(mut root) = folder.parent() else { continue };
        let platform = |p: &Path| {
            p.file_name().is_some_and(|n| PLATFORMS.iter().chain(&["usr"]).any(|k| n.eq_ignore_ascii_case(k)))
        };
        if platform(root) {
            root = root.parent().unwrap_or(root);
        }
        if inside(&folder) || inside(root) {
            continue;
        }
        roots.insert(root.to_path_buf());
        if roots.len() > MAX_PLACES {
            return Err(format!("there are more than {MAX_PLACES} places on PATH that hold git"));
        }
    }
    Ok(roots.into_iter().collect())
}

/// Where Git for Windows' installer says it put git.
#[cfg(windows)]
fn installed_git() -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            key: isize,
            sub_key: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut std::ffi::c_void,
            size: *mut u32,
        ) -> i32;
    }
    const RRF_RT_REG_SZ: u32 = 2;
    // HKEY_LOCAL_MACHINE and HKEY_CURRENT_USER.
    let hives = [0x8000_0002u32 as i32 as isize, 0x8000_0001u32 as i32 as isize];
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let value = wide("InstallPath");
    let mut out = Vec::new();
    for hive in hives {
        for key in [r"SOFTWARE\GitForWindows", r"SOFTWARE\WOW6432Node\GitForWindows"] {
            let mut data = [0u16; 2048];
            let mut size = std::mem::size_of_val(&data) as u32;
            // SAFETY: the strings end in zero and `size` is the size of `data`.
            let status = unsafe {
                RegGetValueW(hive, wide(key).as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), data.as_mut_ptr().cast(), &mut size)
            };
            if status == 0 {
                let length = data.iter().position(|&c| c == 0).unwrap_or(data.len());
                out.push(PathBuf::from(std::ffi::OsString::from_wide(&data[..length])));
            }
        }
    }
    out
}

#[derive(Default)]
struct Scan {
    /// The git in use reads `:(optional)`.
    reads_optional: bool,
    /// The settings being read are reached through the project's `.git`.
    in_git_chain: bool,
    ws: PathBuf,
    homes: Vec<PathBuf>,
    left: usize,
    max: usize,
    git_dirs: BTreeSet<PathBuf>,
    queue: Vec<PathBuf>,
    /// Git folder (inside or outside the workspace) -> its working folders.
    trees: BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    files: BTreeSet<PathBuf>,
    hooks: BTreeSet<PathBuf>,
    /// Repositories that hold the workspace: git folder and working folder.
    above: Vec<(PathBuf, PathBuf)>,
    submodules: BTreeSet<PathBuf>,
    /// Settings files outside the workspace that have more names than one.
    watched: BTreeMap<(u64, u64), PathBuf>,
}

impl Scan {
    fn list(&mut self, dir: &Path) -> Result<Vec<(std::ffi::OsString, FileType)>, String> {
        let unreadable = |e: std::io::Error| format!("a folder could not be read: {}: {}", dir.display(), e);
        let entries = match std::fs::read_dir(dir) {
            Ok(r) => r,
            // Removed while we looked (another command's temporary folder).
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(unreadable(e)),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(unreadable)?;
            self.left = self.left.checked_sub(1).ok_or_else(|| self.too_many())?;
            match entry.file_type() {
                Ok(t) => out.push((entry.file_name(), t)),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(unreadable(e)),
            }
        }
        Ok(out)
    }

    fn too_many(&self) -> String {
        format!(
            "the workspace has more than {} files and folders to check for repositories: open a smaller folder, or move generated files out of it",
            self.max
        )
    }

    /// List the whole workspace for repositories: `.git` entries, and folders
    /// laid out like a git folder. Links are not folders: never entered.
    fn walk(&mut self) -> Result<(), String> {
        let top = open_folder(&self.ws, ".").map_err(|e| match e {
            NotOpened::Refused(why) => why,
            NotOpened::Failed(e) => format!("the workspace could not be read: {}", e),
        })?;
        let ws = self.ws.clone();
        let mut walked = Walked { scan: self, refused: None };
        walk_tree(top, &ws, &mut walked);
        walked.refused.map_or(Ok(()), Err)
    }

    /// One listed folder of the workspace: the folders to go into.
    fn in_folder(&mut self, level: &Level) -> Result<Vec<std::ffi::OsString>, String> {
        self.left = self.left.checked_sub(level.entries.len()).ok_or_else(|| self.too_many())?;
        let dir = level.path;
        if dir != self.ws && holds_a_git_folder(level.entries) {
            self.add_git_dir(dir.to_path_buf());
            return Ok(Vec::new());
        }
        let mut into = Vec::new();
        for (name, kind) in level.entries {
            if is_dot_git(name) {
                self.dot_git(level.held, dir, name, *kind)?;
            } else if kind.is_dir() {
                into.push(name.clone());
            }
        }
        Ok(into)
    }

    /// The `.git` entry `name` of the folder `tree`, held as `held`: the git
    /// folder itself, or a file naming it.
    fn dot_git(&mut self, held: &Held, tree: &Path, name: &OsStr, kind: Entry) -> Result<(), String> {
        let path = &tree.join(name);
        if kind.is_symlink() {
            return Err(format!("{} is a link", path.display()));
        }
        if kind.is_dir() {
            self.add_git_dir(path.to_path_buf());
            self.add_tree(path.to_path_buf(), tree.to_path_buf());
            return Ok(());
        }
        self.freeze_file(path)?;
        let text = read_held(held, name, path)?.unwrap_or_default();
        let target = text
            .strip_prefix(b"gitdir: ")
            .and_then(path_text)
            .ok_or_else(|| format!("{} does not name a git folder", path.display()))?;
        written_local(&target, "`gitdir`", path)?;
        match self.locate(tree, &target)? {
            Located::Inside(g) => {
                self.add_git_dir(g.clone());
                self.add_tree(g, tree.to_path_buf());
            }
            Located::Outside(g) => self.add_tree(g, tree.to_path_buf()),
        }
        Ok(())
    }

    fn add_git_dir(&mut self, g: PathBuf) {
        if self.git_dirs.insert(g.clone()) {
            self.queue.push(g);
        }
    }

    fn add_tree(&mut self, git_dir: PathBuf, tree: PathBuf) {
        self.trees.entry(git_dir).or_default().insert(tree);
    }

    /// Where `raw` (absolute, or relative to `base`) leads. A path that leads
    /// into the workspace must exist there and pass through no link.
    fn locate(&self, base: &Path, raw: &str) -> Result<Located, String> {
        let p = normalize(base, raw)?;
        // Paths into the workspace pass through no link.
        self.no_links(&p).map_err(|a| format!("{} is a link", a.display()))?;
        match canonical(&p) {
            Ok(c) if c.starts_with(&self.ws) => Ok(Located::Inside(c)),
            Ok(c) => Ok(Located::Outside(c)),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if self.would_be_inside(&p) {
                    Err(format!("{} is named by a git folder but is not there", p.display()))
                } else {
                    Ok(Located::Outside(p))
                }
            }
            Err(e) => Err(format!("{} could not be read: {}", p.display(), e)),
        }
    }

    /// Whether the settings file `file` counts as the project's: one that its
    /// `.git` leads to, wherever it lies, or one inside it.
    fn in_project(&self, file: &Path) -> bool {
        self.in_git_chain || file.starts_with(&self.ws) || self.would_be_inside(file)
    }

    /// Whether the nearest existing folder of `p` is in the workspace.
    fn would_be_inside(&self, p: &Path) -> bool {
        p.ancestors().find_map(|a| canonical(a).ok()).is_some_and(|c| c.starts_with(&self.ws))
    }

    /// No part of `p` below the workspace is a link or junction.
    fn no_links(&self, p: &Path) -> Result<(), PathBuf> {
        for a in p.ancestors() {
            let below = canonical(a.parent().unwrap_or(a)).is_ok_and(|c| c.starts_with(&self.ws));
            if below && std::fs::symlink_metadata(a).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(a.to_path_buf());
            }
        }
        Ok(())
    }

    /// Keep an existing file: a plain file with one name, or an error.
    fn freeze_file(&mut self, path: &Path) -> Result<(), String> {
        if self.files.contains(path) {
            return Ok(());
        }
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("{} could not be read: {}", path.display(), e)),
        };
        check_plain_file(path, meta.file_type())?;
        self.files.insert(path.to_path_buf());
        Ok(())
    }

    fn visit_git_dir(&mut self, g: &Path) -> Result<(), String> {
        for between in ["info", "objects", "objects/info", "modules", "worktrees", "hooks"] {
            let p = join(g, between);
            match std::fs::symlink_metadata(&p) {
                Ok(m) if m.file_type().is_symlink() && between == "hooks" => return Err(self.linked_hook(&p, LINK_FIX)),
                Ok(m) if !m.is_dir() => return Err(format!("{} is a link or not a folder", p.display())),
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    return Err(format!("{} could not be read: {}", p.display(), e))
                }
                _ => {}
            }
        }
        for (name, kind) in self.list_if_present(g)? {
            if kind.is_symlink() {
                return Err(format!("{} is a link", g.join(name).display()));
            }
        }
        for rel in FROZEN_FILES {
            self.freeze_file(&join(g, rel))?;
        }
        // git replaces the index, so its other name would not follow; it is
        // checked, not kept.
        let index = g.join("index");
        match std::fs::symlink_metadata(&index) {
            Ok(m) => check_plain_file(&index, m.file_type())?,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{} could not be read: {}", index.display(), e)),
        }
        self.hooks.insert(g.join("hooks"));
        self.modules(&g.join("modules"))?;
        let worktrees = g.join("worktrees");
        for (name, kind) in self.list_if_present(&worktrees)? {
            if kind.is_symlink() {
                return Err(format!("{} is a link", worktrees.join(&name).display()));
            }
            if kind.is_dir() {
                self.add_git_dir(worktrees.join(&name));
            }
        }
        if let Some(text) = read_small(&g.join("commondir"))? {
            let raw = path_text(&text).ok_or_else(|| format!("{} is not readable", g.join("commondir").display()))?;
            written_local(&raw, "`commondir`", &g.join("commondir"))?;
            if let Located::Inside(common) = self.locate(g, &raw)? {
                self.add_git_dir(common);
            }
        }
        // The working folder of a linked worktree. It may be gone.
        if let Some(text) = read_small(&g.join("gitdir"))? {
            let raw = path_text(&text).ok_or_else(|| format!("{} is not readable", g.join("gitdir").display()))?;
            written_local(&raw, "`gitdir`", &g.join("gitdir"))?;
            let pointer = normalize(g, &raw)?;
            if let (Some(tree), true) = (pointer.parent(), pointer.is_file()) {
                if let Located::Inside(tree) = self.locate(g, &tree.to_string_lossy())? {
                    self.freeze_file(&tree.join(".git"))?;
                    self.add_tree(g.to_path_buf(), tree);
                }
            }
        }
        Ok(())
    }

    fn list_if_present(&mut self, dir: &Path) -> Result<Vec<(std::ffi::OsString, FileType)>, String> {
        if dir.is_dir() {
            self.list(dir)
        } else {
            Ok(Vec::new())
        }
    }

    /// Git folders of submodules. Their names may contain folders.
    fn modules(&mut self, dir: &Path) -> Result<(), String> {
        for (name, kind) in self.list_if_present(dir)? {
            let p = dir.join(&name);
            if kind.is_symlink() {
                return Err(format!("{} is a link", p.display()));
            }
            if !kind.is_dir() {
                continue;
            }
            if looks_like_git_dir(&p) {
                self.add_git_dir(p);
            } else {
                self.modules(&p)?;
            }
        }
        Ok(())
    }

    /// The folders `core.hooksPath` and `init.templateDir` name, when they are
    /// in the workspace.
    fn hooks_from_settings(&mut self) -> Result<(), String> {
        let folders: BTreeSet<PathBuf> = self.git_dirs.iter().chain(self.trees.keys()).cloned().collect();
        // What is read from here on is reached through the project's `.git`.
        self.in_git_chain = true;
        for g in folders {
            repository_here(&g)?;
            let common = match read_small(&g.join("commondir"))? {
                Some(t) => {
                    let raw = path_text(&t).ok_or_else(|| format!("{} is not readable", g.join("commondir").display()))?;
                    normalize(&g, &raw)?
                }
                None => g.clone(),
            };
            repository_here(&common)?;
            let mut found = Found::default();
            for file in [common.join("config"), g.join("config.worktree")] {
                self.read_settings(&file, 0, &mut found)?;
            }
            let Found { hooks_paths, template_dirs, worktrees, .. } = found;
            if hooks_paths.is_empty() && template_dirs.is_empty() {
                continue;
            }
            for named in &template_dirs {
                self.template_dir(named)?;
            }
            let mut trees = self.trees.get(&g).cloned().unwrap_or_default();
            for (w, file) in worktrees {
                whole_drive_path(&w).map_err(|e| in_file(e, &file))?;
                if self.in_project(&file) {
                    written_local(&w, "`core.worktree`", &file)?;
                }
                trees.insert(normalize(&g, &w)?);
            }
            if trees.is_empty() && common == g {
                // A repository without a working folder runs hooks in itself.
                trees.insert(g.clone());
            }
            for named in &hooks_paths {
                for tree in &trees {
                    self.hooks_path(tree, named)?;
                }
            }
        }
        self.in_git_chain = false;
        Ok(())
    }

    /// `core.hooksPath` from settings that are not in the workspace: the
    /// owner's and the system's, and those of a repository that holds the
    /// workspace. A relative value counts from each working folder.
    fn hooks_from_outside(&mut self, outer: &[PathBuf]) -> Result<(), String> {
        let mut shared = Found::default();
        for file in outer {
            self.no_links(file).map_err(|a| format!("{} is a link", a.display()))?;
            if self.would_be_inside(file) {
                let real = canonical(file).map_err(|e| format!("the settings file {} could not be read: {}", file.display(), e))?;
                self.freeze_file(&real)?;
            }
            // Read by the name given: git counts a relative include from it.
            self.read_settings(file, 0, &mut shared)?;
        }
        let mut trees: BTreeSet<PathBuf> = self.trees.values().flatten().cloned().collect();
        let above: Vec<PathBuf> = self.ws.ancestors().skip(1).map(Path::to_path_buf).collect();
        for tree in above {
            let dot_git = tree.join(".git");
            let git_dir = match std::fs::metadata(&dot_git) {
                Ok(m) if m.is_dir() => dot_git,
                Ok(_) => {
                    let text = read_small(&dot_git)?.unwrap_or_default();
                    match text.strip_prefix(b"gitdir: ").and_then(path_text) {
                        Some(target) => normalize(&tree, &target)?,
                        None => continue,
                    }
                }
                Err(_) => continue,
            };
            repository_here(&git_dir)?;
            let common = match read_small(&git_dir.join("commondir"))?.as_deref().and_then(path_text) {
                Some(raw) => normalize(&git_dir, &raw)?,
                None => git_dir.clone(),
            };
            repository_here(&common)?;
            let mut found = Found::default();
            for file in [common.join("config"), git_dir.join("config.worktree")] {
                self.read_settings(&file, 0, &mut found)?;
            }
            for named in &found.hooks_paths {
                self.hooks_path(&tree, named)?;
            }
            for named in &found.template_dirs {
                self.template_dir(named)?;
            }
            self.above.push((git_dir, tree.clone()));
            trees.insert(tree);
        }
        for named in &shared.hooks_paths {
            // With `~` in front it is absolute, whichever home it stands for.
            let expanded = expand_home(&named.value, &self.homes).map_err(|e| in_file(e, &named.file))?;
            if expanded.iter().all(|p| Path::new(p).is_absolute()) {
                self.hooks_path(&self.ws.clone(), named)?;
            } else {
                for tree in &trees {
                    self.hooks_path(tree, named)?;
                }
            }
        }
        for named in &shared.template_dirs {
            self.template_dir(named)?;
        }
        Ok(())
    }

    /// Read one settings file and the files it includes, whatever the
    /// include's condition says. An included file in the workspace is kept
    /// like the settings themselves; one elsewhere is the owner's.
    fn read_settings(&mut self, file: &Path, level: usize, found: &mut Found) -> Result<(), String> {
        if !found.seen.insert(file.to_path_buf()) {
            return Ok(());
        }
        let Some(text) = read_small(file)? else { return Ok(()) };
        self.watch_names(file)?;
        // Some editors start a file with a byte order mark; git accepts it.
        let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
        let s = parse_settings(text).ok_or_else(|| format!("{} could not be understood", file.display()))?;
        let reads_optional = self.reads_optional;
        found.hooks_paths.extend(s.hooks_path.map(|value| Named::new(value, file, reads_optional)));
        found.template_dirs.extend(s.template_dir.map(|value| Named::new(value, file, reads_optional)));
        // git takes a file's last `core.worktree`, and none from an included
        // file.
        if level == 0 {
            found.worktrees.extend(s.worktree.map(|value| (value, file.to_path_buf())));
        }
        let folder = file.parent().unwrap_or(file);
        for include in &s.includes {
            if level == MAX_INCLUDE_LEVELS {
                return Err(format!("{} includes too many levels of settings files", file.display()));
            }
            if self.in_project(file) {
                written_local(include, "`include.path`", file)?;
            }
            for expanded in expand_home(include, &self.homes).map_err(|e| in_file(e, file))? {
                let target = normalize(folder, &expanded)?;
                self.no_links(&target).map_err(|a| format!("{} is a link", a.display()))?;
                if self.would_be_inside(&target) {
                    let real = canonical(&target)
                        .map_err(|e| format!("the included file {} could not be read: {}", target.display(), e))?;
                    self.freeze_file(&real)?;
                }
                self.read_settings(&target, level + 1, found)?;
            }
        }
        Ok(())
    }

    fn hooks_path(&mut self, tree: &Path, named: &Named) -> Result<(), String> {
        let (value, file) = (named.value.as_str(), named.file.as_path());
        // The usual ways to say "no hooks".
        if value == "/dev/null" || (cfg!(windows) && value.eq_ignore_ascii_case("nul")) {
            return Ok(());
        }
        // As written: a `~` stands for the owner's own home folder.
        if self.in_project(file) {
            written_local(value, "`core.hooksPath`", file)?;
        }
        for expanded in expand_home(value, &self.homes).map_err(|e| in_file(e, file))? {
            let folder = normalize(tree, &expanded)?;
            if named.optional {
                self.optional_is_there("core.hooksPath", &folder, "take the hooks from it", "; git then uses it instead of the repository's own hooks")
                    .map_err(|e| in_file(e, file))?;
            }
            self.named_folder("core.hooksPath", folder)?;
        }
        Ok(())
    }

    /// git copies the hooks in this folder into each repository it makes, so
    /// it is kept like a hooks folder.
    fn template_dir(&mut self, named: &Named) -> Result<(), String> {
        let (value, file) = (named.value.as_str(), named.file.as_path());
        // Empty means no template, and has no `~` to expand.
        if value.is_empty() {
            return Ok(());
        }
        let no_template = cfg!(windows) && value.eq_ignore_ascii_case("nul");
        if !no_template && self.in_project(file) {
            written_local(value, "`init.templateDir`", file)?;
        }
        for expanded in expand_home(value, &self.homes).map_err(|e| in_file(e, file))? {
            self.template_value("init.templateDir", "remove the line", &expanded, named.optional)
                .map_err(|e| in_file(e, file))?;
        }
        Ok(())
    }

    /// `value` is a template folder as git gets it; `otherwise` is what to do
    /// besides writing it in full.
    fn template_value(&mut self, setting: &str, otherwise: &str, value: &str, optional: bool) -> Result<(), String> {
        // Each of these means no template.
        if value.is_empty() || value == "/dev/null" || (cfg!(windows) && value.eq_ignore_ascii_case("nul")) {
            return Ok(());
        }
        if !Path::new(value).has_root() {
            return Err(format!(
                "{setting} is a relative path, which git takes from whichever folder a new repository is made in: write it in full, or {otherwise}"
            ));
        }
        let folder = normalize(&self.ws, value)?;
        if optional {
            self.optional_is_there(setting, &folder, "copy its hooks into each repository it makes", "")?;
        }
        self.named_folder(setting, folder)
    }

    /// git leaves out an optional folder that is not there, and takes it as
    /// soon as it is. One that a command could make stops the run, and nothing
    /// is made here.
    fn optional_is_there(&self, setting: &str, folder: &Path, git_would: &str, then: &str) -> Result<(), String> {
        match could_be_made(folder, &self.ws, &self.git_dirs) {
            Ok(false) => return Ok(()),
            Ok(true) => {}
            Err(u) => return Err(format!("{setting}: {}", u.say())),
        }
        Err(format!(
            "{setting} names an optional folder that is not there, {}: a command could make the folder, and git would then {git_would}. Take `:(optional)` out of the line, or make the folder yourself{then}.",
            shown_name(folder.strip_prefix(&self.ws).unwrap_or(folder))
        ))
    }

    /// A folder that `setting` names: kept when it is in the workspace.
    fn named_folder(&mut self, setting: &str, p: PathBuf) -> Result<(), String> {
        if self.ws.starts_with(&p) {
            return Err(format!("{setting} names a folder that holds the whole workspace"));
        }
        self.no_links(&p).map_err(|link| self.linked_hook(&link, LINK_FIX))?;
        if !self.would_be_inside(&p) {
            return Ok(());
        }
        let p = match canonical(&p) {
            Ok(c) if c.is_dir() => c,
            Ok(_) => return Err(format!("{setting} names {}, which is not a folder", p.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // Canonical for the part that exists.
                let (mut base, mut rest) = (p.as_path(), Vec::new());
                while canonical(base).is_err() {
                    let (Some(parent), Some(name)) = (base.parent(), base.file_name()) else {
                        return Err(format!("{} could not be read", p.display()));
                    };
                    rest.push(name.to_os_string());
                    base = parent;
                }
                let mut c = canonical(base).map_err(|e| format!("{} could not be read: {}", base.display(), e))?;
                c.extend(rest.iter().rev());
                c
            }
            Err(e) => return Err(format!("{} could not be read: {}", p.display(), e)),
        };
        if !p.starts_with(&self.ws) {
            return Ok(());
        }
        if p == self.ws || self.git_dirs.iter().any(|g| g.starts_with(&p)) {
            return Err(format!("{setting} names a folder that holds the repository"));
        }
        self.hooks.insert(p);
        Ok(())
    }

    /// A settings file outside the workspace that has a second name may have
    /// it inside, where a command could write to the file through it.
    fn watch_names(&mut self, file: &Path) -> Result<(), String> {
        if self.would_be_inside(file) {
            return Ok(());
        }
        let id = canonical(file)
            .and_then(|real| identity(&real))
            .map_err(|e| format!("{} could not be read: {}", file.display(), e))?;
        if id.names > 1 {
            self.watched.insert(id.key, file.to_path_buf());
        }
        Ok(())
    }

    /// Look for the other names of those files in the workspace. Git folders
    /// are left out: a command cannot write in them.
    fn check_second_names(&mut self) -> Result<(), String> {
        if self.watched.is_empty() {
            return Ok(());
        }
        self.left = self.max;
        let started = std::time::Instant::now();
        // The files with a second name, for a message.
        let watched = self.watched.values().map(|f| shown_name(f)).collect::<Vec<_>>().join(", ");
        let mut todo = vec![self.ws.clone()];
        while let Some(dir) = todo.pop() {
            let entries = match self.list(&dir) {
                Err(_) if self.left == 0 => {
                    return Err(format!(
                        "Not run: your git settings file {watched} has a second name (hard link), and telling whether that name is in this project means looking at more than {} files and folders. Make the file a plain copy, from a normal terminal.",
                        self.max
                    ))
                }
                listed => listed?,
            };
            for (name, kind) in entries {
                let p = dir.join(&name);
                if kind.is_dir() {
                    if !is_dot_git(&name) && !self.git_dirs.contains(&p) {
                        todo.push(p);
                    }
                } else if kind.is_file() {
                    let id = match identity(&p) {
                        Ok(id) => id,
                        Err(e) if e.kind() == ErrorKind::NotFound => continue,
                        Err(e) => return Err(format!("{} could not be read: {}", p.display(), e)),
                    };
                    if let Some(file) = self.watched.get(&id.key) {
                        return Err(format!(
                            "Not run: {} is a second name (hard link) of your git settings file {}, so a command could change that file. Remove this name, or make it a copy, from a normal terminal.",
                            shown_name(p.strip_prefix(&self.ws).unwrap_or(&p)),
                            shown_name(file)
                        ));
                    }
                }
            }
        }
        if let Some(line) = long_look_line(&watched, started.elapsed()) {
            tracing::warn!("{line}");
        }
        Ok(())
    }

    /// What is kept in a hooks folder: which hooks there are and where each
    /// entry points. What a link leads to in the work tree is project content.
    /// Links are read, never entered.
    fn check_hooks_content(&mut self, dir: &Path, held: &[PathBuf], found: &mut HooksContent) -> Result<(), String> {
        for (name, kind) in self.list_if_present(dir)? {
            let p = dir.join(&name);
            if kind.is_symlink() {
                let target = self.link_target(&p, held)?;
                found.links.insert(p, target);
            } else if kind.is_dir() {
                self.check_hooks_content(&p, held, found)?;
            } else if !kind.is_file() {
                return Err(format!("{} is not a plain file", p.display()));
            } else {
                match identity(&p) {
                    Ok(id) if id.names > 1 => {
                        let entry = found.several_names.entry(id.key).or_default();
                        entry.0 = id.names;
                        entry.1.insert(p);
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("{} could not be read: {}", p.display(), e)),
                }
            }
        }
        Ok(())
    }

    /// Where a link in a hooks folder points, when that is a place it may.
    fn link_target(&self, link: &Path, held: &[PathBuf]) -> Result<PathBuf, String> {
        let refused = || self.linked_hook(link, LINK_FIX);
        let text = std::fs::read_link(link).map_err(|_| refused())?;
        let folder = link.parent().unwrap_or(link);
        let end = follow(folder, &text, 0).map_err(|_| refused())?;
        let end = canonical(&end).map_err(|_| refused())?;
        let in_git_folder = end.components().any(|c| is_dot_git(c.as_os_str()))
            || self.git_dirs.iter().any(|g| end.starts_with(g));
        if in_git_folder && !held.iter().any(|h| end.starts_with(h)) {
            return Err(refused());
        }
        Ok(end)
    }

    /// The refusal for a hook: the file as named in the repository, what to do
    /// about it, and where to read more.
    fn linked_hook(&self, path: &Path, what_to_do: &str) -> String {
        let shown = path.strip_prefix(&self.ws).unwrap_or(path).display();
        format!("{} {}; see {}", shown, what_to_do, MORE)
    }

    /// The owner's git goes by itself into a folder that the index lists as
    /// a submodule. While such a folder has no `.git`, nothing may be made
    /// in it. The indexes are read without starting git.
    fn submodule_folders(&mut self) -> Result<(), String> {
        let mut pairs: Vec<(PathBuf, PathBuf)> =
            self.trees.iter().flat_map(|(g, trees)| trees.iter().map(|w| (g.clone(), w.clone()))).collect();
        pairs.append(&mut self.above);
        for (git_dir, tree) in pairs {
            let format = object_format(&git_dir)?;
            let found = git_index::submodules(&git_dir, format)
                .map_err(|u| {
                    // Some reasons say themselves what helps.
                    let advice = match u.why.contains(THEIRS) {
                        true => String::new(),
                        false => format!(". {}", if_yours(&self.git_in(&tree, "status"))),
                    };
                    format!("Not run: {} could not be read: {}{advice}", u.file.display(), u.why)
                })?;
            let advice = if_yours(&self.git_in(&tree, "status"));
            let unusable = || format!("Not run: {} lists a path that is not usable. {advice}", git_dir.join("index").display());
            // Folders folded into one entry, that lead into the workspace or
            // lie in it: their trees say what is below.
            let mut folded = Vec::new();
            for entry in found {
                match entry {
                    git_index::Found::Submodule { path, skipped } => {
                        let path = entry_path(&path).ok_or_else(unusable)?;
                        self.submodule_folder(&tree, &path, skipped)?;
                    }
                    git_index::Found::SparseFolder { path, id } => {
                        let path = entry_path(&path).ok_or_else(unusable)?;
                        let full = tree.join(&path);
                        if self.would_be_inside(&full) || self.ws.starts_with(&full) {
                            folded.push((path, id));
                        }
                    }
                }
            }
            if folded.is_empty() {
                continue;
            }
            let ids: Vec<Vec<u8>> = folded.iter().map(|(_, id)| id.clone()).collect();
            let below = git_trees::submodules_below(&tree, &common_dir(&git_dir)?, format, &ids).map_err(|why| {
                not_listed(&git_dir.join("index"), &why, &self.git_in(&tree, "sparse-checkout reapply --no-sparse-index"))
            })?;
            for ((folder, _), paths) in folded.iter().zip(below) {
                for path in paths.iter() {
                    let path = entry_path(path).ok_or_else(unusable)?;
                    self.submodule_folder(&tree, &folder.join(path), true)?;
                }
            }
        }
        Ok(())
    }

    /// `left_out`: the entry is marked skip-worktree. git still goes into its
    /// folder when that is there.
    fn submodule_folder(&mut self, tree: &Path, path: &Path, left_out: bool) -> Result<(), String> {
        // A link on the way that lies in the workspace could be replaced by a
        // folder, wherever it leads now. git does not go through it.
        let mut at = tree.to_path_buf();
        for part in path.components() {
            let above = at.clone();
            at.push(part);
            if std::fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink()) {
                return match self.would_be_inside(&above) {
                    true => Err(self.submodule_missing(tree, path)),
                    false => Ok(()),
                };
            }
        }
        let full = at;
        if !self.would_be_inside(&full) {
            return Ok(());
        }
        let meta = match std::fs::symlink_metadata(&full) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound && left_out => return self.left_out_and_missing(tree, path),
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(self.submodule_missing(tree, path)),
            Err(e) => return Err(format!("{} could not be read: {}", full.display(), e)),
        };
        if meta.is_dir() {
            // With a `.git` it is a repository, and kept as one.
            match std::fs::symlink_metadata(full.join(".git")) {
                Ok(_) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{} could not be read: {}", full.display(), e)),
            }
        }
        let full = canonical(&full).map_err(|e| format!("{} could not be read: {}", full.display(), e))?;
        if full == self.ws {
            return Err(format!(
                "Not run: this folder is a submodule that is not set up. {}",
                if_yours_in("git submodule update --init", &format!(" for it, in {},", plain(tree)))
            ));
        }
        self.submodules.insert(full);
        Ok(())
    }

    /// A submodule folder that a sparse checkout leaves out, with nothing
    /// there. macOS lets no `.git` be made in the project. Elsewhere the place
    /// cannot be kept, and it is not made: git would then stop leaving it out.
    fn left_out_and_missing(&self, tree: &Path, path: &Path) -> Result<(), String> {
        if cfg!(target_os = "macos") {
            return Ok(());
        }
        let command = match path.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(folder) => format!("sparse-checkout add {}", plain(folder)),
            None => format!("update-index --no-skip-worktree {}", plain(path)),
        };
        Err(format!(
            "Not run: the submodule folder {} is left out of this checkout, so TOOL cannot keep it read-only. {}",
            self.shown_place(tree, path),
            if_yours(&self.git_in(tree, &command))
        ))
    }

    fn shown_place(&self, tree: &Path, path: &Path) -> String {
        let full = tree.join(path);
        plain(full.strip_prefix(&self.ws).unwrap_or(&full))
    }

    /// A git command for the repository at `tree`, run from the workspace.
    fn git_in(&self, tree: &Path, command: &str) -> String {
        if tree == self.ws {
            format!("git {command}")
        } else {
            format!("git -C {} {command}", plain(tree.strip_prefix(&self.ws).unwrap_or(tree)))
        }
    }

    fn submodule_missing(&self, tree: &Path, path: &Path) -> String {
        let shown = self.shown_place(tree, path);
        let command = self.git_in(tree, &format!("submodule update --init {}", plain(path)));
        format!("Not run: the submodule folder {shown} is missing. Make it again as an empty folder. {}", if_yours(&command))
    }

    fn finish(mut self) -> Result<GitMap, String> {
        let hooks: Vec<PathBuf> = self.hooks.iter().filter(|h| h.starts_with(&self.ws)).cloned().collect();
        let mut content = HooksContent::default();
        for h in &hooks {
            match std::fs::symlink_metadata(h) {
                Ok(m) if m.is_dir() => self.check_hooks_content(h, &hooks, &mut content)?,
                Ok(m) if m.file_type().is_symlink() => return Err(self.linked_hook(h, LINK_FIX)),
                Ok(_) => return Err(format!("{} is not a folder", h.display())),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{} could not be read: {}", h.display(), e)),
            }
        }
        // Every name of a hook file is one of the entries seen.
        for (names, seen) in content.several_names.values() {
            if (seen.len() as u64) < *names {
                let first = seen.iter().next().map(PathBuf::as_path).unwrap_or(&self.ws);
                return Err(self.linked_hook(first, SECOND_NAME_FIX));
            }
        }
        let mut names = BTreeSet::new();
        let kept = self.files.iter().chain(&hooks).chain(&self.submodules).cloned();
        for item in self.git_dirs.iter().cloned().map(|g| g.join("_")).chain(kept) {
            for a in item.ancestors().skip(1) {
                if a == self.ws || !a.starts_with(&self.ws) {
                    break;
                }
                names.insert(a.to_path_buf());
            }
        }
        let mut names: Vec<PathBuf> = names.into_iter().collect();
        names.sort_by_key(|p| p.components().count());
        Ok(GitMap {
            git_dirs: self.git_dirs.into_iter().collect(),
            files: self.files.into_iter().collect(),
            hooks_dirs: hooks,
            submodule_dirs: self.submodules.into_iter().collect(),
            link_targets: content.links.into_iter().collect(),
            names,
            workspace: self.ws,
        })
    }
}

#[derive(Default)]
struct HooksContent {
    /// Link -> where it points.
    links: BTreeMap<PathBuf, PathBuf>,
    /// File identity -> (how many names it has, the entries seen with it).
    several_names: BTreeMap<(u64, u64), (u64, BTreeSet<PathBuf>)>,
}

/// Where a link's text leads from `folder`, one link at a time: each link's
/// own text is read and checked before anything behind it is looked at.
fn follow(folder: &Path, text: &Path, links_followed: usize) -> Result<PathBuf, &'static str> {
    const NOWHERE: &str = "is a link that leads nowhere";
    if links_followed == MAX_LINKS_FOLLOWED {
        return Err(ENDLESS);
    }
    let mut at = folder.to_path_buf();
    for c in local_form(text)?.components() {
        match c {
            Component::Prefix(p) => at = PathBuf::from(p.as_os_str()),
            Component::RootDir => at.push(std::path::MAIN_SEPARATOR_STR),
            Component::CurDir => {}
            Component::ParentDir => {
                at.pop();
            }
            Component::Normal(name) => {
                at.push(name);
                let meta = std::fs::symlink_metadata(&at).map_err(|_| NOWHERE)?;
                if meta.file_type().is_symlink() {
                    let next = link_text(&at).map_err(|_| NOWHERE)?;
                    // A mounted volume is gone through as a folder is.
                    if !is_volume_root(&next) {
                        let from = at.parent().ok_or(NOWHERE)?.to_path_buf();
                        at = follow(&from, &next, links_followed + 1)?;
                    }
                }
            }
        }
    }
    Ok(at)
}

/// A path as `file`, one of the project's, writes it for `what`. A network or
/// device place is turned down by its text: nothing is looked at.
fn written_local(value: &str, what: &str, file: &Path) -> Result<(), String> {
    whole_drive_path(value).map_err(|e| in_file(e, file))?;
    local_form(Path::new(value)).map(drop).map_err(|_| {
        in_file(
            format!("Not run: {what} names a network or device place. Sandboxed commands work only with places on this computer's own disks: change it from a normal terminal, or clone the repository to a local disk and open that."),
            file,
        )
    })
}

/// Windows: the git folders of the project are on this computer's own disks.
/// The settings of one on a share are not left unread: the command is not run.
fn repository_here(folder: &Path) -> Result<(), String> {
    // Linux and macOS have no such text, and nothing is looked at.
    if !cfg!(windows) {
        return Ok(());
    }
    // By the text and the drive letter first; then where a junction leads.
    let away = on_the_network(folder) || canonical(folder).is_ok_and(|real| names_a_network_share(&real));
    if !away {
        return Ok(());
    }
    let shown = PathBuf::from(folder.to_string_lossy().replace('/', r"\"));
    Err(format!(
        "Not run: the repository of this project is in a network share or WSL folder ({}). Sandboxed commands work only with a repository on this computer's own disks: clone the repository to a local disk and open that.",
        shown_name(&shown)
    ))
}

/// Windows: whether the text of `path` names a place on a network share.
fn names_a_network_share(path: &Path) -> bool {
    cfg!(windows) && super::names_a_share(path)
}

/// Windows: whether `path` names a share, or a drive that is one. Looks at the
/// text and the drive letter only: nothing is contacted.
pub(super) fn on_the_network(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('/', r"\");
    let plain = text.strip_prefix(r"\\?\").unwrap_or(&text);
    names_a_network_share(path) || matches!(plain.as_bytes(), [letter, b':', ..] if on_a_remote_drive(*letter))
}

#[cfg(windows)]
fn on_a_remote_drive(letter: u8) -> bool {
    const DRIVE_REMOTE: u32 = 4;
    extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    #[cfg(test)]
    if REMOTE_DRIVE.get() == Some(letter) {
        return true;
    }
    let root: Vec<u16> = format!("{}:\\", letter as char).encode_utf16().chain(Some(0)).collect();
    // SAFETY: `root` ends in zero.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

#[cfg(not(windows))]
fn on_a_remote_drive(_letter: u8) -> bool {
    false
}

/// What `local_form` says of a link's text that names another place.
const ELSEWHERE: &str = "is a link to a network or device place";
/// And of a chain of links longer than it follows.
const ENDLESS: &str = "is a link that does not end";

/// What a link's own text says about going on through it.
#[derive(Debug, PartialEq)]
pub(super) enum LinkText {
    /// The root of a volume and nothing more: a disk of this computer that is
    /// mounted at that folder.
    MountedVolume,
    Here,
    Elsewhere,
}

/// Looks at the text and the drive letter only.
pub(super) fn link_says(text: &Path) -> LinkText {
    if is_volume_root(text) {
        LinkText::MountedVolume
    } else if local_form(text).is_err() {
        LinkText::Elsewhere
    } else {
        LinkText::Here
    }
}

/// Whether `text` is `\\?\Volume{number}\`, also with the `\??\` prefix.
fn is_volume_root(text: &Path) -> bool {
    let text = text.to_string_lossy();
    let Some(volume) = text.strip_prefix(r"\\?\").or_else(|| text.strip_prefix(r"\??\")) else { return false };
    let number = volume.strip_prefix("Volume{").and_then(|rest| rest.strip_suffix(r"}\"));
    cfg!(windows) && number.is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
}

/// The text of the link at `link`.
fn link_text(link: &Path) -> std::io::Result<PathBuf> {
    #[cfg(all(test, windows))]
    if let Some(text) = TEXT_TOLD.with(|t| t.borrow().as_ref().filter(|(at, _)| *at == super::strip_verbatim_prefix(link)).map(|(_, text)| text.clone())) {
        return Ok(text);
    }
    std::fs::read_link(link)
}

/// Windows: the text of the link that is open as `link` (opened as itself, not
/// followed). Nothing the text names is looked at.
#[cfg(windows)]
pub(super) fn link_text_of(link: &std::fs::File) -> std::io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    extern "system" {
        fn DeviceIoControl(
            handle: *mut std::ffi::c_void,
            code: u32,
            input: *const std::ffi::c_void,
            input_length: u32,
            output: *mut std::ffi::c_void,
            output_length: u32,
            returned: *mut u32,
            overlapped: *mut std::ffi::c_void,
        ) -> i32;
    }
    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
    const MOUNT_POINT: u32 = 0xA000_0003;
    const SYMLINK: u32 = 0xA000_000C;
    #[cfg(test)]
    if TEXT_TOLD.with(|t| t.borrow().is_some()) {
        let at = super::strip_verbatim_prefix(&super::project_files::final_path(link)?);
        if let Some(text) = TEXT_TOLD.with(|t| t.borrow().as_ref().filter(|(told, _)| *told == at).map(|(_, text)| text.clone())) {
            return Ok(text);
        }
    }
    // The largest the system hands out.
    let mut data = vec![0u8; 16 * 1024];
    let mut returned = 0u32;
    // SAFETY: the handle is open and `data` is writable for the length given.
    let ok = unsafe {
        DeviceIoControl(
            link.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            data.as_mut_ptr().cast(),
            data.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    data.truncate(returned as usize);
    let unsupported = || std::io::Error::new(std::io::ErrorKind::Unsupported, "Unsupported reparse point type");
    let half = |at: usize| data.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let tag = data.get(..4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    // The names start after the header and the four lengths; a symbolic link
    // has its flags between them.
    let (names, symlink) = match tag {
        Some(MOUNT_POINT) => (16, false),
        Some(SYMLINK) => (20, true),
        _ => return Err(unsupported()),
    };
    let (Some(start), Some(length)) = (half(8), half(10)) else { return Err(unsupported()) };
    let start = names + usize::from(start);
    let text = data.get(start..start + usize::from(length)).ok_or_else(unsupported)?;
    let mut text: Vec<u16> = text.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    // An absolute text begins with `\??\`, written here as `\\?\`.
    let relative = symlink && data.get(16).is_some_and(|flags| flags & 1 != 0);
    if !relative && text.starts_with(&[0x5c, 0x3f, 0x3f, 0x5c]) {
        text[1] = 0x5c;
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&text)))
}

/// Windows: whether a link on the way to `path` names a network or device
/// place, or starts more links than are followed. Each link's own text is read
/// and judged before anything behind it is looked at.
pub(super) fn link_leads_away(path: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    // As Windows does before it opens a path: `.` and `..` are taken out of the
    // text, so `link\..` is the folder that holds the link.
    let mut plain = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            other => plain.push(other.as_os_str()),
        }
    }
    let mut at = PathBuf::new();
    for c in plain.components() {
        at.push(c.as_os_str());
        if !matches!(c, Component::Normal(_)) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&at) else { return false };
        if !meta.file_type().is_symlink() {
            continue;
        }
        let (Ok(text), Some(folder)) = (link_text(&at), at.parent()) else { return false };
        match link_says(&text) {
            LinkText::MountedVolume => continue,
            LinkText::Elsewhere => return true,
            LinkText::Here => {}
        }
        match follow(folder, &text, 0) {
            Ok(end) => at = end,
            // A chain too long to follow is not looked through either; any
            // other reason is left to the look that follows.
            Err(why) => return why == ELSEWHERE || why == ENDLESS,
        }
    }
    false
}

/// A link's text, when it names a place on this computer's own drives. Looks
/// at the text and the drive letter only: nothing is contacted.
#[cfg(windows)]
fn local_form(text: &Path) -> Result<PathBuf, &'static str> {
    let text = text.to_str().ok_or(ELSEWHERE)?.replace('/', "\\");
    let text = match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => &text,
    };
    if text.starts_with(r"\\") || text.starts_with(r"\??\") {
        return Err(ELSEWHERE);
    }
    if let [letter, b':', rest @ ..] = text.as_bytes() {
        if rest.first() != Some(&b'\\') || on_a_remote_drive(*letter) {
            return Err(ELSEWHERE);
        }
    }
    let device = |part: &str| {
        let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
        matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
            || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && stem.as_bytes()[3].is_ascii_digit())
    };
    if text.split('\\').any(device) {
        return Err(ELSEWHERE);
    }
    Ok(PathBuf::from(text))
}

#[cfg(unix)]
fn local_form(text: &Path) -> Result<PathBuf, &'static str> {
    Ok(text.to_path_buf())
}

/// What the settings files of one repository say.
#[derive(Default)]
struct Found {
    seen: BTreeSet<PathBuf>,
    hooks_paths: Vec<Named>,
    template_dirs: Vec<Named>,
    /// The `core.worktree` of each of the repository's own settings files.
    worktrees: Vec<(String, PathBuf)>,
}

/// A folder as a settings file names it.
struct Named {
    value: String,
    /// The file that has it.
    file: PathBuf,
    /// Written with `:(optional)`.
    optional: bool,
}

impl Named {
    /// git 2.52 and later take `:(optional)` before a path: "unset when it is
    /// not there". The folder counts all the same, as it can be made. An older
    /// git takes those letters as part of the name. git does not apply the
    /// prefix to `include.path` (measured with 2.56.1).
    fn new(value: String, file: &Path, reads_optional: bool) -> Named {
        let (value, optional) = match value.strip_prefix(":(optional)") {
            Some(path) if reads_optional => (path.to_string(), true),
            _ => (value, false),
        };
        Named { value, file: file.to_path_buf(), optional }
    }
}

enum Located {
    Inside(PathBuf),
    Outside(PathBuf),
}

pub(super) fn canonical(p: &Path) -> std::io::Result<PathBuf> {
    #[cfg(test)]
    held_back(p)?;
    std::fs::canonicalize(p).map(|c| super::strip_verbatim_prefix(&c))
}

fn join(base: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(base.to_path_buf(), |p, part| p.join(part))
}

/// Whether a folder below the workspace with these entries is kept as a git
/// folder: `HEAD` a file, `objects` and `refs` folders. The look after a run
/// asks the same.
pub(super) fn holds_a_git_folder<K: EntryKind>(entries: &[(std::ffi::OsString, K)]) -> bool {
    let has = |name: &str, folder: bool| {
        entries.iter().any(|(n, k)| n.eq_ignore_ascii_case(name) && if folder { k.is_dir() } else { k.is_file() })
    };
    has("HEAD", false) && has("objects", true) && has("refs", true)
}

/// What a name in a list is, as far as the layout of a git folder asks.
pub(super) trait EntryKind {
    fn is_dir(&self) -> bool;
    fn is_file(&self) -> bool;
}

impl EntryKind for FileType {
    fn is_dir(&self) -> bool {
        FileType::is_dir(self)
    }

    fn is_file(&self) -> bool {
        FileType::is_file(self)
    }
}

impl EntryKind for Entry {
    fn is_dir(&self) -> bool {
        Entry::is_dir(self)
    }

    fn is_file(&self) -> bool {
        Entry::is_file(self)
    }
}

/// The same for the workspace itself.
pub(super) fn root_is_a_git_folder(ws: &Path) -> bool {
    looks_like_git_dir(ws) && ws.join("objects").is_dir()
}

pub(super) fn is_dot_git(name: &OsStr) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        name.eq_ignore_ascii_case(".git")
    } else {
        name == ".git"
    }
}

fn looks_like_git_dir(p: &Path) -> bool {
    p.join("HEAD").is_file() || p.join("config").is_file()
}

/// `raw` against `base`, with `.` and `..` taken out. A `..` that steps back
/// over a link would lead somewhere else than it reads: refused.
fn normalize(base: &Path, raw: &str) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for c in base.join(raw).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if std::fs::symlink_metadata(&out).is_ok_and(|m| m.file_type().is_symlink()) {
                    return Err(format!("{} is a link", out.display()));
                }
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    Ok(super::strip_verbatim_prefix(&out))
}

/// The longest file name a message about a setting shows.
const SHOWN_NAME: usize = 120;

/// A file's name for a message: no control characters, and only its end when
/// it is long.
fn shown_name(file: &Path) -> String {
    let name: Vec<char> = file.display().to_string().chars().filter(|c| !c.is_control()).collect();
    match name.len().checked_sub(SHOWN_NAME) {
        Some(cut) if cut > 0 => format!("...{}", name[cut..].iter().collect::<String>()),
        _ => name.into_iter().collect(),
    }
}

/// Says which settings file a message is about.
fn in_file(message: String, file: &Path) -> String {
    format!("{message} (in {})", shown_name(file))
}

/// What is said when the folded folders of `index` cannot be listed. `smaller`
/// is the git command that unfolds them.
fn not_listed(index: &Path, why: &str, smaller: &str) -> String {
    let said = format!("what is below the folded folders of {} could not be listed: {why}", index.display());
    if !git_trees::is_too_much(why) && !git_trees::is_missing(why) {
        return said;
    }
    // What was listed is kept, so a slow one gets further each time.
    let again = match git_trees::is_too_slow(why) {
        true => "Run the command again; TOOL goes on where it stopped. ",
        false => "",
    };
    format!("Not run: {said}. {again}{}", if_yours(smaller))
}

/// What the log says after a long look for second names.
fn long_look_line(watched: &str, took: std::time::Duration) -> Option<String> {
    (took.as_secs() >= 5).then(|| {
        format!(
            "Your git settings file {watched} has a second name (hard link): looking for it in the project took {} s. Make the file a plain copy.",
            took.as_secs()
        )
    })
}

/// On Windows `C:hooks` means a folder below wherever drive C: happens to be,
/// which cannot be known here.
fn whole_drive_path(value: &str) -> Result<(), String> {
    let b = value.as_bytes();
    let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    if cfg!(windows) && drive && !matches!(b.get(2), Some(b'/' | b'\\')) {
        return Err("a path in the git settings names a drive without a folder separator, such as C:hooks: write it in full, such as C:/hooks".into());
    }
    Ok(())
}

/// The names of each folder listed so far in one scan.
type Listed = BTreeMap<PathBuf, Vec<std::ffi::OsString>>;

#[cfg(test)]
thread_local! {
    /// The folders listed for their spelling.
    static LISTINGS: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    /// What a test says the disk answers for one folder; no key: unreadable.
    static TOLD: std::cell::RefCell<Option<(PathBuf, Option<Key>)>> = const { std::cell::RefCell::new(None) };
    /// The network places that were about to be looked at.
    static ASKED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    /// A drive letter that a test says is a network drive.
    #[cfg(windows)]
    static REMOTE_DRIVE: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
    /// A link and what a test says its text is.
    #[cfg(windows)]
    static TEXT_TOLD: std::cell::RefCell<Option<(PathBuf, PathBuf)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, windows))]
pub(super) fn asked_of_the_network() -> Vec<PathBuf> {
    ASKED.take()
}

/// Tests: the link has this text until this is dropped.
#[cfg(all(test, windows))]
pub(super) struct ToldText;

#[cfg(all(test, windows))]
impl ToldText {
    pub(super) fn new(link: PathBuf, text: &str) -> ToldText {
        TEXT_TOLD.set(Some((link, PathBuf::from(text))));
        ToldText
    }
}

#[cfg(all(test, windows))]
impl Drop for ToldText {
    fn drop(&mut self) {
        TEXT_TOLD.set(None);
    }
}

/// Tests: the letter is a network drive until this is dropped.
#[cfg(all(test, windows))]
pub(super) struct RemoteDrive;

#[cfg(all(test, windows))]
impl RemoteDrive {
    pub(super) fn new(letter: u8) -> RemoteDrive {
        REMOTE_DRIVE.set(Some(letter));
        RemoteDrive
    }
}

#[cfg(all(test, windows))]
impl Drop for RemoteDrive {
    fn drop(&mut self) {
        REMOTE_DRIVE.set(None);
    }
}

/// In tests, a network place that is about to be looked at is written down and
/// not looked at, so that no test contacts another computer.
#[cfg(test)]
fn held_back(path: &Path) -> std::io::Result<()> {
    if on_the_network(path) {
        ASKED.with(|a| a.borrow_mut().push(path.to_path_buf()));
        return Err(ErrorKind::NotFound.into());
    }
    Ok(())
}

/// Every name in `folder`; none when it cannot be listed.
fn names_in(folder: &Path) -> Vec<std::ffi::OsString> {
    #[cfg(test)]
    LISTINGS.with(|l| l.borrow_mut().push(folder.to_path_buf()));
    std::fs::read_dir(folder).map(|all| all.flatten().map(|e| e.file_name()).collect()).unwrap_or_default()
}

/// The name of the last part of `path`, which is there, as the disk has it,
/// when only the letter case differs. A folder is listed once in a scan.
fn other_case(path: &Path, name: &OsStr, listed: &mut Listed) -> Option<std::ffi::OsString> {
    let folder = path.parent()?;
    let names = listed.entry(folder.to_path_buf()).or_insert_with(|| names_in(folder));
    // Listed under this name: it is spelled right.
    if names.iter().any(|n| n == name) {
        return None;
    }
    names.iter().find(|n| n.to_string_lossy().to_lowercase() == name.to_string_lossy().to_lowercase()).cloned()
}

/// `path` with each name as the disk has it, where only the letter case
/// differs. A name that is not there stays as written.
fn as_disk_spells_in(path: &Path, listed: &mut Listed) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        let Component::Normal(name) = c else {
            out.push(c.as_os_str());
            continue;
        };
        let at = out.join(name);
        let there = std::fs::symlink_metadata(&at).is_ok();
        let other = if there { other_case(&at, name, listed) } else { None };
        out.push(other.as_deref().unwrap_or(name));
    }
    out
}

#[cfg(test)]
fn as_disk_spells(path: &Path) -> PathBuf {
    as_disk_spells_in(path, &mut Listed::default())
}

/// `path` as the disk spells it; when that leads into `ws`, with `ws` in
/// front, spelled like the rest of the list.
fn spelled_in(ws: &Path, path: &Path, listed: &mut Listed) -> PathBuf {
    let disk = as_disk_spells_in(path, listed);
    match disk.strip_prefix(as_disk_spells_in(ws, listed)) {
        Ok(rest) if rest.as_os_str().is_empty() => ws.to_path_buf(),
        Ok(rest) => ws.join(rest),
        Err(_) => disk,
    }
}

#[cfg(test)]
fn spelled_for(ws: &Path, path: &Path) -> PathBuf {
    spelled_in(ws, path, &mut Listed::default())
}

/// The paths a setting can stand for: one, or one for each home folder.
fn expand_home(value: &str, homes: &[PathBuf]) -> Result<Vec<String>, String> {
    if value.is_empty() || value.starts_with("%(") {
        return Err("a path in the git settings could not be understood".into());
    }
    let Some(rest) = value.strip_prefix('~') else {
        whole_drive_path(value)?;
        return Ok(vec![value.to_string()]);
    };
    let rest = match rest.strip_prefix('/') {
        Some(r) => r,
        None if rest.is_empty() => "",
        None => return Err("a path in the git settings names another user's folder".into()),
    };
    if homes.is_empty() {
        return Err("the home folder is unknown".into());
    }
    let in_home = |home: &PathBuf| home.join(rest).into_os_string().into_string();
    homes.iter().map(in_home).collect::<Result<_, _>>().map_err(|_| "the home folder's name is not valid text".into())
}

fn check_plain_file(path: &Path, kind: FileType) -> Result<(), String> {
    if !kind.is_file() {
        return Err(format!("{} is a link or not a plain file", path.display()));
    }
    match identity(path).map(|id| id.names) {
        Ok(1) => Ok(()),
        Ok(_) => Err(format!("{} has more than one name (hard link)", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{} could not be read: {}", path.display(), e)),
    }
}

/// Which file a name leads to (volume and number), and how many names it has.
struct Identity {
    key: (u64, u64),
    names: u64,
}

#[cfg(unix)]
fn identity(path: &Path) -> std::io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path)?;
    Ok(Identity { key: (m.dev(), m.ino()), names: m.nlink() })
}

#[cfg(windows)]
fn identity(path: &Path) -> std::io::Result<Identity> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    // Without it a folder cannot be opened.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let f = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let id = file_id(&f)?;
    Ok(Identity { key: (id.volume.into(), id.index), names: id.names })
}

/// Which file a handle is open on, and how many names (hard links) it has.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileId {
    pub volume: u32,
    pub index: u64,
    pub names: u64,
}

#[cfg(windows)]
pub(super) fn file_id(f: &std::fs::File) -> std::io::Result<FileId> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct ByHandleFileInformation {
        attributes: u32,
        creation: [u32; 2],
        last_access: [u32; 2],
        last_write: [u32; 2],
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    extern "system" {
        fn GetFileInformationByHandle(h: *mut std::ffi::c_void, info: *mut ByHandleFileInformation) -> i32;
    }
    let mut info = ByHandleFileInformation::default();
    // SAFETY: the handle is open for the call and `info` has the documented
    // layout of BY_HANDLE_FILE_INFORMATION.
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(FileId {
        volume: info.volume_serial,
        index: (u64::from(info.index_high) << 32) | u64::from(info.index_low),
        names: u64::from(info.links),
    })
}

/// What the walk of a scan does with each folder.
struct Walked<'a> {
    scan: &'a mut Scan,
    refused: Option<String>,
}

impl Walked<'_> {
    fn refuse<T>(&mut self, why: String) -> ControlFlow<(), T> {
        self.refused = Some(why);
        ControlFlow::Break(())
    }
}

impl Visit for Walked<'_> {
    fn room(&self) -> usize {
        self.scan.left.saturating_add(1)
    }

    fn folder(&mut self, level: &Level) -> ControlFlow<(), Vec<std::ffi::OsString>> {
        match self.scan.in_folder(level) {
            Ok(into) => ControlFlow::Continue(into),
            Err(why) => self.refuse(why),
        }
    }

    fn not_listed(&mut self, path: &Path, why: Not) -> ControlFlow<()> {
        let why = match why {
            // Removed while we looked (another command's temporary folder).
            Not::Gone => return ControlFlow::Continue(()),
            Not::Failed(e) => format!("a folder could not be read: {}: {e}", path.display()),
            Not::More => self.scan.too_many(),
            Not::TooDeep => format!(
                "{} is nested more than {MAX_DEPTH} folders below the project, deeper than TOOL looks: move or delete it, or open a folder nearer to it as the project",
                named_in(&self.scan.ws, path)
            ),
            Not::Changed => format!("{} changed while TOOL was listing the project: run this again", path.display()),
        };
        self.refuse(why)
    }
}

/// `read_small` of the file `name` in a held folder, at `path`.
fn read_held(folder: &Held, name: &OsStr, path: &Path) -> Result<Option<Vec<u8>>, String> {
    match folder.child(name) {
        Ok(Child::File(file)) => read_opened(file, path).map(Some),
        Ok(Child::Link) => Err(format!("{} is a link", path.display())),
        Ok(Child::Folder(_) | Child::Other) => Err(format!("{} is not a plain file", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} could not be read: {}", path.display(), e)),
    }
}

/// A small file's bytes; `None` when there is no such file. Only a regular
/// file is read, and opening never waits.
fn read_small(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let unreadable = |e: std::io::Error| format!("{} could not be read: {}", path.display(), e);
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let f = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unreadable(e)),
    };
    read_opened(f, path).map(Some)
}

/// The bytes of the small file opened as `f`, at `path`.
fn read_opened(f: std::fs::File, path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let unreadable = |e: std::io::Error| format!("{} could not be read: {}", path.display(), e);
    if !f.metadata().map_err(unreadable)?.is_file() {
        return Err(format!("{} is not a plain file", path.display()));
    }
    let mut out = Vec::new();
    f.take(MAX_SETTINGS_BYTES + 1).read_to_end(&mut out).map_err(unreadable)?;
    if out.len() as u64 > MAX_SETTINGS_BYTES {
        return Err(format!("{} is too large", path.display()));
    }
    Ok(out)
}

/// The git folder that holds the settings and refs of `git_dir`.
fn common_dir(git_dir: &Path) -> Result<PathBuf, String> {
    Ok(match read_small(&git_dir.join("commondir"))?.as_deref().and_then(path_text) {
        Some(raw) => normalize(git_dir, &raw)?,
        None => git_dir.to_path_buf(),
    })
}

/// The object format of the repository whose git folder is `git_dir`.
fn object_format(git_dir: &Path) -> Result<git_index::Hash, String> {
    let file = common_dir(git_dir)?.join("config");
    let mut format = Some(git_index::Hash::Sha1);
    if let Some(text) = read_small(&file)? {
        each_setting(&text, &mut |section, subsection, name, value| {
            if (section, subsection, name) == ("extensions", false, "objectformat") {
                format = match value {
                    Some(b"sha1") => Some(git_index::Hash::Sha1),
                    Some(b"sha256") => Some(git_index::Hash::Sha256),
                    _ => None,
                };
            }
        })
        .ok_or_else(|| format!("{} could not be understood", file.display()))?;
    }
    format.ok_or_else(|| format!("{} names an object format TOOL does not know", file.display()))
}

/// An index entry's path, when every part of it is a plain name.
fn entry_path(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    let path = PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes));
    #[cfg(not(unix))]
    let path = PathBuf::from(std::str::from_utf8(bytes).ok()?);
    let plain = path.components().all(|c| matches!(c, Component::Normal(n) if !is_dot_git(n)));
    (plain && !bytes.is_empty()).then_some(path)
}

/// A path for a message: `/` between names and no control characters.
fn plain(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/").chars().filter(|c| !c.is_control()).collect()
}

/// The path in a one-line pointer file.
fn path_text(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?.trim_end_matches(['\r', '\n']);
    (!text.is_empty() && !text.contains(['\n', '\0'])).then(|| text.to_string())
}

/// The few settings that name other places.
#[derive(Debug, Default, PartialEq)]
struct Settings {
    hooks_path: Option<String>,
    template_dir: Option<String>,
    worktree: Option<String>,
    includes: Vec<String>,
}

fn parse_settings(bytes: &[u8]) -> Option<Settings> {
    let mut out = Settings::default();
    let mut unusable = false;
    each_setting(bytes, &mut |section, subsection, name, value| {
        let text = || value.and_then(|v| String::from_utf8(v.to_vec()).ok());
        let slot = match (section, subsection, name) {
            ("core", false, "hookspath") => &mut out.hooks_path,
            ("init", false, "templatedir") => &mut out.template_dir,
            ("core", false, "worktree") => &mut out.worktree,
            // `include.path` and `includeIf.<condition>.path`.
            ("include" | "includeif", _, "path") => {
                match text() {
                    Some(path) => out.includes.push(path),
                    None => unusable = true,
                }
                return;
            }
            _ => return,
        };
        match text() {
            Some(t) => *slot = Some(t),
            None => unusable = true,
        }
    })?;
    (!unusable).then_some(out)
}

/// A strict reader of git's settings file format. Calls `f` for each setting
/// with its section and name in lower case, whether the section has a
/// subsection, and the value if it has one. `None` for anything it is not sure
/// about.
pub(crate) fn each_setting(bytes: &[u8], f: &mut dyn FnMut(&str, bool, &str, Option<&[u8]>)) -> Option<()> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut section = String::new();
    let mut subsection = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'#' | b';' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'[' => {
                i += 1;
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || b".-".contains(&bytes[i])) {
                    i += 1;
                }
                section = String::from_utf8_lossy(&bytes[start..i]).to_ascii_lowercase();
                // The old `[section.subsection]` form.
                subsection = false;
                if let Some((first, _)) = section.split_once('.') {
                    section = first.to_string();
                    subsection = true;
                }
                if section.is_empty() {
                    return None;
                }
                if bytes.get(i) == Some(&b' ') || bytes.get(i) == Some(&b'\t') {
                    while matches!(bytes.get(i), Some(b' ' | b'\t')) {
                        i += 1;
                    }
                    if bytes.get(i) != Some(&b'"') {
                        return None;
                    }
                    i += 1;
                    subsection = true;
                    loop {
                        match bytes.get(i)? {
                            b'"' => break,
                            b'\n' => return None,
                            b'\\' => i += 2,
                            _ => i += 1,
                        }
                    }
                    i += 1;
                }
                if bytes.get(i) != Some(&b']') {
                    return None;
                }
                i += 1;
            }
            c if c.is_ascii_alphabetic() && !section.is_empty() => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                    i += 1;
                }
                let name = String::from_utf8_lossy(&bytes[start..i]).to_ascii_lowercase();
                while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\r')) {
                    i += 1;
                }
                let value = match bytes.get(i) {
                    Some(b'=') => {
                        let (v, next) = parse_value(bytes, i + 1)?;
                        i = next;
                        Some(v)
                    }
                    None | Some(b'\n' | b'#' | b';') => None,
                    Some(_) => return None,
                };
                f(&section, subsection, &name, value.as_deref());
            }
            _ => return None,
        }
    }
    Some(())
}

/// A value from `i` to the end of its line(s): the bytes and where it ends.
fn parse_value(bytes: &[u8], mut i: usize) -> Option<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut spaces = Vec::new();
    let mut quoted = false;
    loop {
        let c = match bytes.get(i) {
            None | Some(b'\n') => break,
            Some(&c) => c,
        };
        i += 1;
        match c {
            b'\r' if bytes.get(i) == Some(&b'\n') => continue,
            b' ' | b'\t' if !quoted => {
                if !out.is_empty() {
                    spaces.push(c);
                }
                continue;
            }
            b'#' | b';' if !quoted => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                break;
            }
            _ => {}
        }
        out.append(&mut spaces);
        match c {
            b'"' => quoted = !quoted,
            b'\\' => {
                let mut e = *bytes.get(i)?;
                i += 1;
                if e == b'\r' {
                    e = *bytes.get(i)?;
                    i += 1;
                    if e != b'\n' {
                        return None;
                    }
                }
                match e {
                    b'\n' => {}
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(8),
                    b'"' | b'\\' => out.push(e),
                    _ => return None,
                }
            }
            _ => out.push(c),
        }
    }
    (!quoted).then_some((out, i))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in super::super) fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// The smallest layout that counts as a git folder.
    pub(in super::super) fn git_dir(g: &Path, config: &str) {
        write(&g.join("HEAD"), "ref: refs/heads/main\n");
        write(&g.join("config"), config);
        std::fs::create_dir_all(g.join("objects/info")).unwrap();
        std::fs::create_dir_all(g.join("refs")).unwrap();
    }

    fn workspace() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws = canonical(&ws).unwrap();
        (t, ws)
    }

    /// Version 2 with no entries, and zeros in place of a checksum.
    const EMPTY_INDEX: &str = "DIRC\0\0\0\u{2}\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";

    fn rel(map: &GitMap, list: &[PathBuf]) -> Vec<String> {
        list.iter().map(|p| p.strip_prefix(&map.workspace).unwrap().to_string_lossy().replace('\\', "/")).collect()
    }

    #[test]
    fn lists_settings_files_hooks_and_names() {
        let (_t, ws) = workspace();
        git_dir(&ws.join(".git"), "[core]\n\tbare = false\n");
        write(&ws.join(".git/info/attributes"), "");
        write(&ws.join(".git/index"), EMPTY_INDEX);
        let map = scan(&ws).unwrap();
        assert_eq!(rel(&map, &map.files), [".git/config", ".git/info/attributes"]);
        assert_eq!(rel(&map, &map.hooks_dirs), [".git/hooks"]);
        assert_eq!(rel(&map, &map.names), [".git", ".git/info"]);
        assert!(!ws.join(".git/hooks").exists(), "scanning changes nothing");
        map.create_missing_folders().unwrap();
        assert!(ws.join(".git/hooks").is_dir());
    }

    #[test]
    fn finds_nested_submodule_and_linked_git_folders() {
        let (_t, ws) = workspace();
        git_dir(&ws.join(".git"), "");
        git_dir(&ws.join("a/b/c/.git"), "");
        git_dir(&ws.join("a/b/c/d/.git"), "");
        git_dir(&ws.join(".git/modules/vendor/lib"), "[core]\n\tworktree = ../../../../vendor/lib\n");
        write(&ws.join("vendor/lib/.git"), "gitdir: ../../.git/modules/vendor/lib\n");
        write(&ws.join(".git/worktrees/w/commondir"), "../..\n");
        write(&ws.join(".git/worktrees/w/HEAD"), "ref: refs/heads/w\n");
        write(&ws.join(".harness-worktrees/w/.git"), &format!("gitdir: {}\n", ws.join(".git/worktrees/w").display()));
        write(&ws.join(".git/worktrees/w/gitdir"), &format!("{}\n", ws.join(".harness-worktrees/w/.git").display()));
        let map = scan(&ws).unwrap();
        assert_eq!(rel(&map, &map.git_dirs), [".git", ".git/modules/vendor/lib", ".git/worktrees/w", "a/b/c/.git", "a/b/c/d/.git"]);
        let files = rel(&map, &map.files);
        for f in [
            "a/b/c/.git/config",
            ".git/modules/vendor/lib/config",
            "vendor/lib/.git",
            ".git/worktrees/w/commondir",
            ".git/worktrees/w/gitdir",
            ".harness-worktrees/w/.git",
        ] {
            assert!(files.contains(&f.to_string()), "{f} missing from {files:?}");
        }
        for n in ["a", "a/b", "a/b/c", ".git/modules", ".git/modules/vendor", ".harness-worktrees"] {
            assert!(rel(&map, &map.names).contains(&n.to_string()), "{n} missing");
        }
    }

    #[test]
    fn hooks_path_folder_in_the_workspace_is_listed() {
        let (_t, ws) = workspace();
        git_dir(&ws.join(".git"), "[core]\n\thooksPath = .husky/_ # tool\n");
        let map = scan(&ws).unwrap();
        assert_eq!(rel(&map, &map.hooks_dirs), [".git/hooks", ".husky/_"]);
        assert!(rel(&map, &map.names).contains(&".husky".to_string()));
        map.create_missing_folders().unwrap();
        assert!(ws.join(".husky/_").is_dir());
    }

    #[test]
    fn hooks_path_outside_the_workspace_is_left_alone() {
        let (_t, ws) = workspace();
        for value in ["../elsewhere", "/dev/null"] {
            git_dir(&ws.join(".git"), &format!("[core]\n\thooksPath = {value}\n"));
            assert_eq!(rel(&scan(&ws).unwrap(), &scan(&ws).unwrap().hooks_dirs), [".git/hooks"], "{value}");
        }
    }

    #[test]
    fn a_workspace_that_is_a_linked_worktree_keeps_its_pointer_and_hooks_path() {
        let (t, ws) = workspace();
        let main = t.path().join("main");
        git_dir(&main.join(".git"), "[core]\n\thooksPath = hooks-here\n");
        write(&main.join(".git/worktrees/ws/commondir"), "../..\n");
        write(&ws.join(".git"), &format!("gitdir: {}\n", main.join(".git/worktrees/ws").display()));
        let map = scan(&ws).unwrap();
        assert_eq!(rel(&map, &map.files), [".git"]);
        assert_eq!(rel(&map, &map.hooks_dirs), ["hooks-here"]);
        assert!(map.git_dirs.is_empty());
    }

    #[test]
    fn cases_that_cannot_be_told_are_errors_and_change_nothing() {
        let cases: [(&str, fn(&Path)); 9] = [
            ("broken settings", |ws| git_dir(&ws.join(".git"), "[core\n")),
            ("missing included file", |ws| git_dir(&ws.join(".git"), "[include]\n\tpath = ../shared\n")),
            ("broken included file", |ws| {
                git_dir(&ws.join(".git"), "[include]\n\tpath = ../shared\n");
                write(&ws.join("shared"), "[core\n");
            }),
            ("too many include levels", |ws| {
                git_dir(&ws.join(".git"), "[include]\n\tpath = ../i1\n");
                for i in 1..=10 {
                    write(&ws.join(format!("i{i}")), &format!("[include]\n\tpath = i{}\n", i + 1));
                }
                write(&ws.join("i11"), "");
            }),
            ("hooks path holds the workspace", |ws| git_dir(&ws.join(".git"), "[core]\n\thooksPath = .\n")),
            ("hooks path holds the repository", |ws| git_dir(&ws.join(".git"), "[core]\n\thooksPath = .git\n")),
            ("pointer to a missing folder", |ws| write(&ws.join("x/.git"), "gitdir: ../gone\n")),
            ("pointer file without a folder", |ws| write(&ws.join(".git"), "something else\n")),
            ("hard linked settings", |ws| {
                git_dir(&ws.join(".git"), "");
                std::fs::hard_link(ws.join(".git/config"), ws.join("second-name")).unwrap();
            }),
        ];
        for (label, make) in cases {
            let (_t, ws) = workspace();
            make(&ws);
            assert!(scan(&ws).is_err(), "{label}: {:?}", scan(&ws));
            assert!(!ws.join(".git/hooks").exists(), "{label}");
        }
    }

    #[test]
    fn included_files_in_the_workspace_are_kept() {
        let (t, ws) = workspace();
        std::fs::write(t.path().join("owners"), "[user]\n\tname = x\n").unwrap();
        git_dir(&ws.join(".git"), "[include]\n\tpath = ../shared/a\n\tpath = ../../owners\n\tpath = ../../gone\n");
        // A condition does not matter, and a circle is read once.
        write(&ws.join("shared/a"), "[includeIf \"onbranch:none\"]\n\tpath = b\n");
        write(&ws.join("shared/b"), "[core]\n\thooksPath = tools/hooks\n[include]\n\tpath = a\n");
        let map = scan(&ws).unwrap();
        assert_eq!(rel(&map, &map.files), [".git/config", "shared/a", "shared/b"]);
        assert_eq!(rel(&map, &map.hooks_dirs), [".git/hooks", "tools/hooks"]);
        assert!(rel(&map, &map.names).contains(&"shared".to_string()));
    }

    #[test]
    fn a_settings_file_of_the_owner_in_the_workspace_is_kept() {
        let (t, ws) = workspace();
        git_dir(&ws.join(".git"), "");
        write(&ws.join("mine"), "[core]\n\thooksPath = h-direct\n");
        write(&ws.join("set/config"), "[core]\n\thooksPath = h-linked\n");
        let base = canonical(t.path()).unwrap();
        folder_link(&base.join("linked"), &ws.join("set"));
        let outside = base.join("outside");
        write(&outside, "[core]\n\thooksPath = h-outside\n");
        let outer = [ws.join("mine"), base.join("linked/config"), outside];
        let map = scan_with(&ws, 100, &outer).unwrap();
        assert_eq!(rel(&map, &map.files), [".git/config", "mine", "set/config"]);
        assert_eq!(rel(&map, &map.hooks_dirs), [".git/hooks", "h-direct", "h-linked", "h-outside"]);

        // A settings file that is itself a link into the workspace.
        let link = base.join("file-link");
        if file_link(&link, "ws/mine") {
            let map = scan_with(&ws, 100, &[link]).unwrap();
            assert_eq!(rel(&map, &map.files), [".git/config", "mine"]);
            println!("EVIDENCE file link to a settings file (of the owner): tested");
        } else {
            println!("EVIDENCE file link to a settings file (of the owner): NOT TESTED: this account may not make file links");
        }
    }

    #[test]
    fn a_relative_include_counts_from_the_name_a_settings_file_is_given_by() {
        let (t, ws) = workspace();
        git_dir(&ws.join(".git"), "");
        let base = canonical(t.path()).unwrap();

        // The file beside the link is read, not one beside what it leads to.
        write(&ws.join("dot/settings"), "[include]\n\tpath = beside\n");
        write(&base.join("dots/beside"), "[core]\n\thooksPath = h-beside\n");
        let link = base.join("dots/settings");
        if file_link(&link, "../ws/dot/settings") {
            let map = scan_with(&ws, 100, std::slice::from_ref(&link)).unwrap();
            assert_eq!(rel(&map, &map.files), [".git/config", "dot/settings"]);
            assert_eq!(rel(&map, &map.hooks_dirs), [".git/hooks", "h-beside"]);

            // The same for a file that is included.
            let owners = base.join("owners");
            write(&owners, "[include]\n\tpath = dots/settings\n");
            let map = scan_with(&ws, 100, &[owners]).unwrap();
            assert_eq!(rel(&map, &map.files), [".git/config", "dot/settings"]);
            assert_eq!(rel(&map, &map.hooks_dirs), [".git/hooks", "h-beside"]);
            println!("EVIDENCE file link to a settings file (with a relative include): tested");
        } else {
            println!("EVIDENCE file link to a settings file (with a relative include): NOT TESTED: this account may not make file links");
        }

        // Through a folder link, a step back over the link is turned down.
        write(&ws.join("set/config"), "[include]\n\tpath = ../up\n");
        write(&ws.join("up"), "");
        folder_link(&base.join("linked"), &ws.join("set"));
        let owners = base.join("includes-linked");
        write(&owners, "[include]\n\tpath = linked/config\n");
        for outer in [base.join("linked/config"), owners] {
            let message = scan_with(&ws, 100, &[outer]).unwrap_err();
            assert!(message.contains("is a link"), "{message}");
        }
    }

    #[test]
    fn a_message_about_a_setting_names_its_file_and_not_what_is_in_it() {
        let (t, ws) = workspace();
        git_dir(&ws.join(".git"), "");
        let file = canonical(t.path()).unwrap().join("owners");
        for (text, said) in [
            ("[core]\n\thooksPath = ~somebody/h\n", "names another user's folder"),
            ("[include]\n\tpath = ~somebody/h\n", "names another user's folder"),
            ("[include]\n\tpath = %(prefix)/h\n", "could not be understood"),
        ] {
            write(&file, text);
            let message = scan_with(&ws, 100, std::slice::from_ref(&file)).unwrap_err();
            assert!(message.contains(said) && message.contains("owners"), "{message}");
            assert!(!message.contains("somebody") && !message.contains("prefix"), "{message}");
        }
        git_dir(&ws.join(".git"), "[core]\n\thooksPath = ~somebody/h\n");
        let message = scan_with(&ws, 100, &[]).unwrap_err();
        assert!(message.contains("another user") && message.contains("config"), "{message}");

        let long = PathBuf::from(format!("{}\u{7}\n/end", "a".repeat(300)));
        let name = shown_name(&long);
        assert!(!name.chars().any(char::is_control), "{name:?}");
        assert!(name.starts_with("...") && name.ends_with("a/end") && name.len() == SHOWN_NAME + 3, "{name}");
    }

    #[test]
    fn a_link_named_git_is_an_error() {
        let (t, ws) = workspace();
        let other = t.path().join("other");
        git_dir(&other, "");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&other, ws.join(".git")).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(ws.join(".git"))
            .arg(&other)
            .output()
            .unwrap()
            .status
            .success());
        assert!(scan(&ws).is_err());
    }

    /// A junction on Windows (needs no extra right), a folder link elsewhere.
    pub(in super::super) fn folder_link(link: &Path, target: &Path) {
        let (link, target): (PathBuf, PathBuf) = (link.components().collect(), target.components().collect());
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success());
    }

    /// False only on Windows, when this account may not make file links.
    pub(in super::super) fn file_link(link: &Path, target: &str) -> bool {
        let link: PathBuf = link.components().collect();
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).unwrap();
            true
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target.replace('/', "\\"), link).is_ok()
        }
    }

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let (t, ws) = workspace();
        git_dir(&ws.join(".git"), "");
        (t, ws)
    }

    #[test]
    fn a_folder_link_in_hooks_is_recorded_and_not_entered() {
        let (_t, ws) = repo();
        // Entering this folder would meet a link that is turned down.
        folder_link(&ws.join("tools/inner"), &ws.join(".git/refs"));
        folder_link(&ws.join(".git/hooks/shared"), &ws.join("tools"));
        let map = scan(&ws).unwrap();
        assert_eq!(map.link_targets, [(ws.join(".git/hooks/shared"), ws.join("tools"))]);
    }

    #[test]
    fn a_link_in_hooks_to_outside_the_workspace_is_accepted() {
        let (t, ws) = repo();
        std::fs::create_dir_all(t.path().join("elsewhere")).unwrap();
        folder_link(&ws.join(".git/hooks/shared"), &t.path().join("elsewhere"));
        assert_eq!(scan(&ws).unwrap().link_targets.len(), 1);
    }

    #[test]
    fn a_link_in_hooks_into_a_held_hooks_folder_is_accepted() {
        let (_t, ws) = repo();
        std::fs::create_dir_all(ws.join(".git/hooks/real")).unwrap();
        folder_link(&ws.join(".git/hooks/shared"), &ws.join(".git/hooks/real"));
        assert_eq!(scan(&ws).unwrap().link_targets.len(), 1);
    }

    #[test]
    fn a_link_in_hooks_into_a_git_folder_or_to_nothing_is_refused() {
        let cases: [(&str, fn(&Path, &Path)); 4] = [
            ("this git folder", |ws, _| folder_link(&ws.join(".git/hooks/x"), &ws.join(".git/refs"))),
            ("another git folder", |ws, t| {
                git_dir(&t.join("other/.git"), "");
                folder_link(&ws.join(".git/hooks/x"), &t.join("other/.git/objects"));
            }),
            ("through a link into a git folder", |ws, _| {
                folder_link(&ws.join("plain"), &ws.join(".git/refs"));
                folder_link(&ws.join(".git/hooks/x"), &ws.join("plain"));
            }),
            ("to nothing", |ws, t| {
                std::fs::create_dir_all(t.join("gone")).unwrap();
                folder_link(&ws.join(".git/hooks/x"), &t.join("gone"));
                std::fs::remove_dir(t.join("gone")).unwrap();
            }),
        ];
        for (label, make) in cases {
            let (t, ws) = repo();
            make(&ws, t.path());
            let said = scan(&ws).expect_err(label);
            assert!(said.contains(LINK_FIX) && said.contains("hooks"), "{label}: {said}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn network_and_device_link_texts_are_turned_down_by_their_text() {
        for text in [r"\\server\share\x", r"\\?\UNC\server\share", r"\\.\pipe\x", r"\??\Volume{0}\x", "//server/x", r"C:relative", "nul", r"..\com1.sh"] {
            assert!(local_form(Path::new(text)).is_err(), "{text}");
        }
        for text in [r"..\..\tools\hook", r"C:\tools\hook", r"\\?\C:\tools\hook"] {
            assert!(local_form(Path::new(text)).is_ok(), "{text}");
        }
    }

    #[test]
    fn a_file_link_in_hooks_is_judged_by_where_it_points() {
        let (_t, ws) = repo();
        write(&ws.join("tools/pre-commit"), "");
        let hook = ws.join(".git/hooks/pre-commit");
        if !file_link(&hook, "../../tools/pre-commit") {
            println!("skipped: this account cannot make file links");
            return;
        }
        assert_eq!(scan(&ws).unwrap().link_targets, [(hook.clone(), ws.join("tools/pre-commit"))]);
        std::fs::remove_file(&hook).unwrap();
        assert!(file_link(&hook, "../../.git/config"));
        assert!(scan(&ws).unwrap_err().contains("pre-commit"));
    }

    #[test]
    fn a_hook_with_every_name_in_the_hooks_folders_is_accepted() {
        let (_t, ws) = repo();
        write(&ws.join(".git/hooks/pre-commit"), "");
        std::fs::hard_link(ws.join(".git/hooks/pre-commit"), ws.join(".git/hooks/pre-push")).unwrap();
        assert!(scan(&ws).is_ok(), "{:?}", scan(&ws));
        std::fs::hard_link(ws.join(".git/hooks/pre-commit"), ws.join("elsewhere")).unwrap();
        let said = scan(&ws).unwrap_err();
        assert!(said.contains("pre-") && said.contains(SECOND_NAME_FIX), "{said}");
    }

    #[test]
    fn a_hooks_folder_that_is_a_link_is_refused() {
        for (config, at) in [("", ".git/hooks"), ("[core]\n\thooksPath = tools/hooks\n", "tools/hooks")] {
            let (_t, ws) = workspace();
            git_dir(&ws.join(".git"), config);
            std::fs::create_dir_all(ws.join("real")).unwrap();
            folder_link(&ws.join(at), &ws.join("real"));
            let said = scan(&ws).unwrap_err();
            assert!(said.contains(LINK_FIX) && said.contains(MORE), "{at}: {said}");
        }
    }

    #[test]
    fn a_link_or_a_twice_named_index_in_a_git_folder_is_refused() {
        let (t, ws) = repo();
        write(&ws.join(".git/index"), EMPTY_INDEX);
        assert!(scan(&ws).is_ok(), "{:?}", scan(&ws));
        std::fs::hard_link(ws.join(".git/index"), ws.join("second")).unwrap();
        let said = scan(&ws).unwrap_err();
        assert!(said.contains("index") && said.contains("more than one name"), "{said}");
        std::fs::remove_file(ws.join("second")).unwrap();
        std::fs::create_dir_all(t.path().join("elsewhere")).unwrap();
        folder_link(&ws.join(".git/logs"), &t.path().join("elsewhere"));
        let said = scan(&ws).unwrap_err();
        assert!(said.contains("logs is a link"), "{said}");
    }

    #[test]
    fn only_a_small_regular_file_is_read() {
        let (t, ws) = repo();
        let big = t.path().join("big");
        std::fs::write(&big, vec![b'#'; MAX_SETTINGS_BYTES as usize + 1]).unwrap();
        assert!(read_small(&big).unwrap_err().contains("too large"));
        let said = read_small(t.path()).unwrap_err();
        assert!(said.contains(&t.path().display().to_string()), "{said}");
        std::fs::write(&big, "#\n").unwrap();
        assert_eq!(read_small(&big), Ok(Some(b"#\n".to_vec())));
        #[cfg(unix)]
        {
            let pipe = t.path().join("pipe");
            assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
            write(&ws.join(".git/config"), &format!("[include]\n\tpath = {}\n", pipe.display()));
            // On another thread: a read that waits for a writer fails the
            // test instead of hanging it.
            let (done, answer) = std::sync::mpsc::channel();
            let ws2 = ws.clone();
            std::thread::spawn(move || done.send(scan(&ws2).map(|_| ())));
            let said = answer.recv_timeout(std::time::Duration::from_secs(20)).expect("the scan waits").unwrap_err();
            assert!(said.contains("pipe is not a plain file"), "{said}");
        }
        #[cfg(windows)]
        let _ = ws;
    }

    #[test]
    fn too_many_entries_is_an_error() {
        let (_t, ws) = workspace();
        for i in 0..5 {
            write(&ws.join(format!("f{i}")), "");
        }
        assert!(scan_capped(&ws, 5).is_ok());
        assert!(scan_capped(&ws, 4).unwrap_err().contains("more than 4 files and folders"));
    }

    /// What a scan of `ws` says when `change` is made at the moment its walk is
    /// about to open `name`.
    fn scan_changed_before_opening(ws: &Path, name: &str, change: impl FnOnce() + 'static) -> Result<GitMap, String> {
        use crate::sandbox::project_files::{at_step, Step};
        let step = if cfg!(windows) { Step::Opening } else { Step::Looked };
        let (wanted, mut change) = (ws.join(name), Some(change));
        let _hook = at_step(move |at, path| {
            if at == step && path.file_name() == wanted.file_name() {
                if let Some(change) = change.take() {
                    change();
                }
            }
        });
        scan_capped(ws, 10_000)
    }

    #[test]
    fn a_folder_that_became_a_link_after_it_was_listed_is_not_entered() {
        let (t, ws) = workspace();
        let beside = t.path().join("beside");
        git_dir(&beside.join(".git"), "");
        write(&ws.join("sub/file"), "");
        let (sub, aside) = (ws.join("sub"), ws.join("aside"));
        let said = scan_changed_before_opening(&ws, "sub", move || {
            std::fs::rename(&sub, &aside).unwrap();
            folder_link(&sub, &beside);
        })
        .map(|_| ())
        .unwrap_err();
        assert!(said.ends_with("sub changed while TOOL was listing the project: run this again"), "{said}");
        assert!(!said.contains("beside"), "{said}");
    }

    #[test]
    fn a_folder_that_went_away_is_passed_over() {
        let (_t, ws) = workspace();
        write(&ws.join("sub/file"), "");
        let sub = ws.join("sub");
        let answer = scan_changed_before_opening(&ws, "sub", move || std::fs::remove_dir_all(&sub).unwrap());
        assert!(answer.is_ok(), "{:?}", answer.err());
    }

    #[test]
    fn a_folder_not_listed_to_its_end_stops_the_scan() {
        let (_t, ws) = workspace();
        write(&ws.join("sub/file"), "");
        write(&ws.join("sub/other"), "");
        let _fail = crate::sandbox::project_files::fail_listing("sub");
        let said = scan_capped(&ws, 100).map(|_| ()).unwrap_err();
        assert!(said.starts_with("a folder could not be read: ") && said.contains("sub: made to fail"), "{said}");
    }

    #[test]
    fn folders_nested_deeper_than_the_walk_holds_stop_the_scan() {
        let (_t, ws) = workspace();
        std::fs::create_dir_all(ws.join("d/".repeat(MAX_DEPTH))).unwrap();
        assert!(scan_capped(&ws, 1000).is_ok());
        std::fs::create_dir_all(ws.join("d/".repeat(MAX_DEPTH + 1))).unwrap();
        let said = scan_capped(&ws, 1000).map(|_| ()).unwrap_err();
        let folder = named_in(&ws, &ws.join("d/".repeat(MAX_DEPTH + 1)));
        assert!(said.starts_with(&format!("{folder} is nested more than 64 folders below the project")), "{said}");
    }

    #[test]
    fn a_git_file_that_became_a_link_is_named_and_not_read() {
        let (t, ws) = workspace();
        let beside = t.path().join("beside");
        write(&beside.join("pointer"), "gitdir: ../not-there\n");
        write(&ws.join("a/.git"), "gitdir: ../store\n");
        git_dir(&ws.join("store"), "");
        let pointer = ws.join("a/.git");
        let said = scan_changed_before_opening(&ws, "a/.git", move || {
            std::fs::remove_file(&pointer).unwrap();
            // Without the right to make file links, a junction to a folder.
            if !file_link(&pointer, &beside.join("pointer").to_string_lossy()) {
                folder_link(&pointer, &beside);
            }
        })
        .map(|_| ())
        .unwrap_err();
        assert!(said.ends_with(".git is a link"), "{said}");
    }

    #[test]
    fn a_folder_laid_out_like_a_git_folder_is_one() {
        let (_t, ws) = repo();
        git_dir(&ws.join("deep/er/than/three/mirror"), "");
        let map = scan_with(&ws, 100, &[]).unwrap();
        assert_eq!(rel(&map, &map.git_dirs), [".git", "deep/er/than/three/mirror"]);
        assert!(rel(&map, &map.files).contains(&"deep/er/than/three/mirror/config".to_string()));
    }

    #[test]
    fn hooks_folders_named_outside_the_workspace_are_listed() {
        let (t, ws) = repo();
        let owners = t.path().join("owners");
        std::fs::write(&owners, "\u{feff}[core]\n\thooksPath = shared/hooks\n").unwrap();
        let map = scan_with(&ws, 100, std::slice::from_ref(&owners)).unwrap();
        assert_eq!(rel(&map, &map.hooks_dirs), [".git/hooks", "shared/hooks"]);
        assert_eq!(std::fs::read_to_string(&owners).unwrap(), "\u{feff}[core]\n\thooksPath = shared/hooks\n");

        // A repository that holds the workspace.
        let (t, ws) = workspace();
        git_dir(&t.path().join(".git"), "[core]\n\thooksPath = ws/tools\n");
        let map = scan_with(&ws, 100, &[]).unwrap();
        assert_eq!(rel(&map, &map.hooks_dirs), ["tools"]);
    }

    #[cfg(windows)]
    fn computer_files(vars: &[(&str, &Path)], path: &[PathBuf], installed: &[PathBuf], ws: &Path) -> Result<Vec<PathBuf>, String> {
        let var = |k: &str| vars.iter().find(|(name, _)| *name == k).map(|(_, v)| v.as_os_str().to_os_string());
        let homes = windows_homes(&var);
        windows_settings_files(&Computer { var: &var, path: path.to_vec(), installed: installed.to_vec(), homes }, ws)
    }

    /// A settings file that names its own hooks folder.
    #[cfg(windows)]
    fn names_hooks(file: PathBuf, folder: &str) {
        write(&file, &format!("[core]\n\thooksPath = {folder}\n"));
    }

    #[cfg(windows)]
    #[test]
    fn settings_of_every_usual_place_are_read_and_all_their_values_kept() {
        let (t, ws) = repo();
        let base = canonical(t.path()).unwrap();
        let at = |p: &str| base.join(p);
        let [home, pf, pf86, pfw, data, local, scoop, shared_scoop, xdg, registry, on_path, on_path64] =
            ["home", "pf", "pf86", "pfw", "data", "local", "scoop", "shared-scoop", "xdg", "registry", "on-path", "on-path64"].map(at);
        let [on_ucrt, on_clang] = ["on-ucrt", "on-clang"].map(at);
        let studio = r"Microsoft Visual Studio\2022\Community\Common7\IDE\CommonExtensions\Microsoft\TeamFoundation\Team Explorer\Git";
        let system = r"etc\gitconfig";
        let files = [
            ("global-var", at("global-var")),
            ("system-var", at("system-var")),
            ("xdg", xdg.join(r"git\config")),
            ("home", home.join(".gitconfig")),
            ("home-config", home.join(r".config\git\config")),
            ("program-data", data.join(r"Git\config")),
            ("program-files", pf.join("Git").join(system)),
            ("program-files-x86", pf86.join(r"Git\mingw64").join(system)),
            ("program-files-w", pfw.join("Git").join(system)),
            ("visual-studio", pf.join(studio).join(system)),
            ("per-user", local.join(r"Programs\Git").join(system)),
            ("github-desktop", local.join(r"GitHubDesktop\app-3.4.1\resources\app\git\mingw64").join(system)),
            ("scoop", scoop.join(r"apps\git\current").join(system)),
            ("scoop-shared", shared_scoop.join(r"apps\git\current").join(system)),
            ("scoop-program-data", data.join(r"scoop\apps\git\current").join(system)),
            ("scoop-home", home.join(r"scoop\apps\git\current").join(system)),
            ("registry", registry.join(system)),
            ("path", on_path.join(system)),
            ("path-mingw", on_path64.join(system)),
            ("path-ucrt", on_ucrt.join(system)),
            ("path-ucrt-own", on_ucrt.join("ucrt64").join(system)),
            ("path-clang", on_clang.join(system)),
            ("mingw32", registry.join("mingw32").join(system)),
            ("clangarm64", registry.join("clangarm64").join(system)),
            ("clang64", registry.join("clang64").join(system)),
        ];
        for (name, file) in &files {
            names_hooks(file.clone(), &format!("h-{name}"));
        }
        write(&on_path.join(r"cmd\git.exe"), "");
        write(&on_path64.join(r"mingw64\bin\git.exe"), "");
        write(&on_ucrt.join(r"ucrt64\bin\git.exe"), "");
        write(&on_clang.join(r"clang64\bin\git.exe"), "");
        let [global, system_var] = [at("global-var"), at("system-var")];
        let vars: [(&str, &Path); 10] = [
            ("GIT_CONFIG_GLOBAL", &global),
            ("GIT_CONFIG_SYSTEM", &system_var),
            ("XDG_CONFIG_HOME", &xdg),
            ("USERPROFILE", &home),
            ("ProgramData", &data),
            ("ProgramFiles", &pf),
            ("ProgramFiles(x86)", &pf86),
            ("ProgramW6432", &pfw),
            ("LOCALAPPDATA", &local),
            ("SCOOP", &scoop),
        ];
        let vars: Vec<(&str, &Path)> = vars.into_iter().chain([("SCOOP_GLOBAL", shared_scoop.as_path())]).collect();
        let found = computer_files(
            &vars,
            &[on_path.join("cmd"), on_path64.join(r"mingw64\bin"), on_ucrt.join(r"ucrt64\bin"), on_clang.join(r"clang64\bin")],
            std::slice::from_ref(&registry),
            &ws,
        )
        .unwrap();
        let map = scan_in(&ws, 100, &found, vec![home.clone()]).unwrap();
        let mut want: Vec<String> = files.iter().map(|(name, _)| format!("h-{name}")).collect();
        want.push(".git/hooks".into());
        want.sort();
        let mut kept = rel(&map, &map.hooks_dirs);
        kept.sort();
        assert_eq!(kept, want);
    }

    #[cfg(windows)]
    #[test]
    fn a_settings_file_that_cannot_be_read_stops_the_command_and_is_named() {
        let (t, ws) = repo();
        let local = canonical(t.path()).unwrap().join("local");
        let file = local.join(r"Programs\Git\etc\gitconfig");
        let scan_it = || scan_in(&ws, 100, &computer_files(&[("LOCALAPPDATA", &local)], &[], &[], &ws).unwrap(), vec![]);
        // A folder where the file belongs.
        std::fs::create_dir_all(&file).unwrap();
        let said = scan_it().unwrap_err();
        assert!(said.contains(&file.display().to_string()), "{said}");
        std::fs::remove_dir(&file).unwrap();
        write(&file, "[core\n");
        let said = scan_it().unwrap_err();
        assert!(said.contains(&file.display().to_string()) && said.contains("could not be understood"), "{said}");
    }

    #[cfg(windows)]
    #[test]
    fn path_entries_in_the_workspace_relative_or_on_a_network_are_left_out() {
        let (t, ws) = repo();
        let base = canonical(t.path()).unwrap();
        let (good, inner, linked) = (base.join("good"), ws.join("tool"), base.join("linked"));
        for root in [&good, &inner, &linked] {
            write(&root.join(r"cmd\git.exe"), "");
        }
        names_hooks(good.join(r"etc\gitconfig"), "h-good");
        names_hooks(inner.join(r"etc\gitconfig"), "h-inner");
        // An installation outside whose settings folder leads into the workspace.
        names_hooks(ws.join(r"their-etc\gitconfig"), "h-linked-etc");
        folder_link(&linked.join("etc"), &ws.join("their-etc"));
        // An entry outside that leads into the workspace.
        folder_link(&base.join("alias"), &inner);
        // The workspace itself on `PATH`: the folder above it is not asked.
        write(&ws.join("git.exe"), "");
        names_hooks(base.join(r"etc\gitconfig"), "h-above");
        let path = [
            ws.clone(),
            good.join("cmd"),
            inner.join("cmd"),
            base.join(r"alias\cmd"),
            linked.join("cmd"),
            PathBuf::from(r"ws\tool\cmd"),
            PathBuf::from(r"\\192.0.2.1\share\cmd"),
        ];
        let found = computer_files(&[], &path, &[], &ws).unwrap();
        assert_eq!(found, [good.join(r"etc\gitconfig")]);
    }

    #[cfg(windows)]
    #[test]
    fn without_home_both_folders_git_could_take_count() {
        let (t, ws) = repo();
        let base = canonical(t.path()).unwrap();
        let (network, profile) = (base.join("drive-home"), base.join("profile"));
        let text = network.to_str().unwrap();
        let (drive, rest) = (PathBuf::from(&text[..2]), PathBuf::from(&text[2..]));
        for (home, name) in [(&network, "h-drive"), (&profile, "h-profile")] {
            write(&home.join(".gitconfig"), "[include]\n\tpath = ~/more\n");
            names_hooks(home.join("more"), name);
        }
        let vars: [(&str, &Path); 3] = [("HOMEDRIVE", &drive), ("HOMEPATH", &rest), ("USERPROFILE", &profile)];
        let var = |k: &str| vars.iter().find(|(name, _)| *name == k).map(|(_, v)| v.as_os_str().to_os_string());
        let homes = windows_homes(&var);
        assert_eq!(homes, [network.clone(), profile.clone()]);
        let found = computer_files(&vars, &[], &[], &ws).unwrap();
        let map = scan_in(&ws, 100, &found, homes).unwrap();
        let mut kept = rel(&map, &map.hooks_dirs);
        kept.sort();
        assert_eq!(kept, [".git/hooks", "h-drive", "h-profile"]);

        // The files are looked for in the same homes `~` stands for.
        let extra = base.join("extra");
        names_hooks(extra.join(".gitconfig"), "h-extra");
        let computer = Computer { var: &|_| None, path: vec![], installed: vec![], homes: vec![extra.clone()] };
        assert_eq!(windows_settings_files(&computer, &ws).unwrap(), [extra.join(".gitconfig")]);

        // `~` in a setting stands for each home.
        let outer = base.join("outer");
        names_hooks(outer.clone(), "~/mine");
        let map = scan_in(&ws, 100, &[outer], vec![ws.join("a"), ws.join("b")]).unwrap();
        assert_eq!(rel(&map, &map.hooks_dirs), [".git/hooks", "a/mine", "b/mine"]);
    }

    #[cfg(windows)]
    #[test]
    fn too_many_places_to_look_in_is_an_error() {
        let (t, ws) = repo();
        let local = canonical(t.path()).unwrap().join("local");
        for i in 0..=MAX_PLACES {
            std::fs::create_dir_all(local.join(format!(r"GitHubDesktop\app-{i}"))).unwrap();
        }
        let said = computer_files(&[("LOCALAPPDATA", &local)], &[], &[], &ws).unwrap_err();
        assert!(said.contains("too many"), "{said}");
    }

    #[test]
    fn every_setting_is_handed_on() {
        let mut seen = Vec::new();
        let text = b"\xef\xbb\xbf[Core]\n\tbare\n[submodule \"a\"]\n\tURL = x y ; c\n";
        each_setting(text, &mut |section, sub, name, value| {
            seen.push(format!("{section} {sub} {name} {:?}", value.map(String::from_utf8_lossy)));
        })
        .unwrap();
        assert_eq!(seen, ["core false bare None", "submodule true url Some(\"x y\")"]);
        assert_eq!(each_setting(b"[core\n", &mut |_, _, _, _| {}), None);
    }

    #[test]
    fn settings_reader_follows_the_format() {
        let s = |t: &str| parse_settings(t.as_bytes());
        assert_eq!(s("[core] hooksPath = a\n").unwrap().hooks_path.as_deref(), Some("a"));
        assert_eq!(s("[Core]\r\n  HOOKSPATH = \"a # b\" ; c\r\n").unwrap().hooks_path.as_deref(), Some("a # b"));
        assert_eq!(s("[core]\n\thooksPath = a\\\nb\n").unwrap().hooks_path.as_deref(), Some("ab"));
        assert_eq!(s("[core]\nhooksPath=x\nhooksPath=y\n").unwrap().hooks_path.as_deref(), Some("y"));
        assert_eq!(s("[core \"sub\"]\n\thooksPath = a\n").unwrap().hooks_path, None);
        assert_eq!(s("[url \"https://a]b\"]\n\tinsteadOf = c\n[core]\n\tbare\n").unwrap(), Settings::default());
        assert_eq!(s("[includeIf \"gitdir:~/x/\"]\n\tpath = y\n").unwrap().includes, ["y"]);
        for bad in ["[core]\n\thooksPath\n", "[core]\n\thooksPath = \"a\n", "hooksPath = a\n", "[core]\n\thooksPath = \\q\n"] {
            assert_eq!(s(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn output_of_a_turned_down_change_gets_the_note() {
        let (_t, ws) = workspace();
        git_dir(&ws.join(".git"), "");
        let map = scan(&ws).unwrap();
        for text in [
            "error: could not lock config file .git/config: File exists",
            "sh: .git\\config: Permission denied",
            "C:\\ws\\.git\\config\nAccess is denied.",
        ] {
            assert_eq!(map.note_for_output(b"", text.as_bytes()), Some(NOT_SAVED_NOTE), "{text}");
        }
        for text in ["Permission denied: notes.txt", "[core] in .git/config"] {
            assert_eq!(map.note_for_output(text.as_bytes(), b""), None, "{text}");
        }
    }
}

#[cfg(test)]
mod submodule_tests;
#[cfg(test)]
mod value_tests;
