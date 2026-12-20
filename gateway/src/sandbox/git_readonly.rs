//! Which `git` invocations run without an approval, and how they are run.
//!
//! An allowlist per subcommand of exact flags and `--flag=` prefixes with a
//! checked value shape. Git accepts any unambiguous abbreviation of a long
//! option (`--out=` means `--output=`), so a denylist cannot be complete;
//! anything not listed here needs an approval. Global options before the
//! subcommand (`-c`, `-C`, `--git-dir`, `--exec-path`, ...) are never
//! auto-approved.
//!
//! Allowlisted git (auto-approved, or approved as requested) runs with no
//! global/XDG/system config (`hardened_git_env`; the workspace is HOME in
//! the sandbox, so a tracked `.gitconfig` would otherwise be global config),
//! `--no-pager`, and `-c` overrides for core.fsmonitor, core.hooksPath,
//! log.showSignature, format.pretty and the gpg programs, plus
//! `--no-ext-diff --no-textconv` for `diff` and `log`.
//!
//! Residual: the repository's own `.git/config` (and files it includes) is
//! still read. It can still define clean/smudge/process filter drivers that
//! `.gitattributes` names, and those run during `status`/`diff`. Everything
//! else it could use to start a program in these commands is overridden
//! above. Such a filter runs inside the same OS sandbox, and writing
//! `.git/config` needs an approved write.

/// Value shapes for `--flag=value` prefixes and attached short values.
#[derive(Clone, Copy)]
enum Val {
    Digits,
    /// Letters, digits, `-`, `_`, `.`, `:` (dates, sort keys, modes).
    Word,
    /// A pretty-format string: printable ASCII without shell/quote
    /// characters and without `%G` (signature checks run gpg).
    Format,
    /// One of a fixed set.
    OneOf(&'static [&'static str]),
    /// `--format=` / `--pretty=` value.
    Pretty,
}

/// `%G`, `%-G`, `%+G`, `% G`: signature placeholders, which run gpg.
fn has_sig_placeholder(v: &str) -> bool {
    let b = v.as_bytes();
    (0..b.len()).any(|i| {
        b[i] == b'%' && (b.get(i + 1) == Some(&b'G') || (matches!(b.get(i + 1), Some(b'-' | b'+' | b' ')) && b.get(i + 2) == Some(&b'G')))
    })
}

/// The null device, as git on this platform accepts it.
pub const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// An absolute path that never exists and can never be inside a workspace:
/// HOME, XDG_CONFIG_HOME, core.hooksPath and the gpg programs point here.
/// Not the bare name `NUL`: as a directory component it is relative, and a
/// real `NUL\` directory in the workspace (creatable with a `\\?\` path)
/// would then be searched. On Windows, System32 is not writable by the
/// user or by any AppContainer. Elsewhere, `/dev/null/...` is never a
/// directory.
pub fn no_such_dir() -> String {
    if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        format!(r"{}\System32\harnessd-no-home", root)
    } else {
        "/dev/null".into()
    }
}

/// Environment for allowlisted git. GIT_CONFIG_GLOBAL and
/// GIT_CONFIG_NOSYSTEM drop global and system config. HOME (with
/// USERPROFILE/HOMEDRIVE/HOMEPATH on Windows) and XDG_CONFIG_HOME move off
/// the workspace too, because git older than 2.32 ignores
/// GIT_CONFIG_GLOBAL and would read a tracked `<workspace>/.gitconfig`.
/// These entries replace the launcher's own (see `launch_in_appcontainer_env`).
pub fn hardened_git_env() -> Vec<(String, String)> {
    let home = no_such_dir();
    let mut env: Vec<(String, String)> = vec![
        ("GIT_CONFIG_GLOBAL".into(), NULL_DEVICE.into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("XDG_CONFIG_HOME".into(), home.clone()),
        ("HOME".into(), home.clone()),
    ];
    if cfg!(windows) {
        env.push(("USERPROFILE".into(), home.clone()));
        if let Some((drive, path)) = home.split_once(':') {
            env.push(("HOMEDRIVE".into(), format!("{}:", drive)));
            env.push(("HOMEPATH".into(), path.to_string()));
        }
    }
    env
}

fn value_ok(v: &str, shape: Val) -> bool {
    match shape {
        Val::Digits => !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()),
        Val::Word => !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)),
        Val::Format => {
            !v.is_empty() && v.bytes().all(|b| b.is_ascii_graphic() && !b"\"'`\\$;|&<>".contains(&b)) && !has_sig_placeholder(v)
        }
        // Built-in names only (a configured `pretty.<name>` alias could
        // hide `%G`), or an explicit format:/tformat: string.
        Val::Pretty => {
            const BUILTIN: &[&str] = &["oneline", "short", "medium", "full", "fuller", "reference", "email", "raw", "mboxrd"];
            BUILTIN.contains(&v)
                || ["format:", "tformat:"]
                    .iter()
                    .any(|p| v.strip_prefix(p).map(|f| value_ok(f, Val::Format)).unwrap_or(false))
        }
        Val::OneOf(set) => set.contains(&v),
    }
}

struct Spec {
    exact: &'static [&'static str],
    /// `--flag=` prefixes with the shape of what follows `=`.
    prefixed: &'static [(&'static str, Val)],
    /// Short flags with an attached value (`-n5`, `-U3`); `""` means a bare
    /// `-<digits>` count.
    attached: &'static [(&'static str, Val)],
    /// Positional revisions/pathspecs allowed.
    positional: bool,
}

const COLOR: Val = Val::OneOf(&["never", "always", "auto"]);

const STATUS: Spec = Spec {
    exact: &[
        "-s", "--short", "-b", "--branch", "-sb", "--porcelain", "--long", "-z", "--show-stash", "--ahead-behind",
        "--no-ahead-behind", "--renames", "--no-renames", "--ignored", "-u", "-uno", "-unormal", "-uall",
        "--untracked-files", "--", "--no-column",
    ],
    prefixed: &[
        ("--porcelain=", Val::OneOf(&["v1", "v2"])),
        ("--untracked-files=", Val::OneOf(&["no", "normal", "all"])),
        ("--ignored=", Val::OneOf(&["traditional", "no", "matching"])),
    ],
    attached: &[],
    positional: true,
};

const DIFF_COMMON_PREFIXED: &[(&str, Val)] = &[
    ("--unified=", Val::Digits),
    ("--color=", COLOR),
    ("--word-diff=", Val::OneOf(&["plain", "color", "porcelain", "none"])),
    ("--diff-filter=", Val::Word),
    ("--abbrev=", Val::Digits),
    ("--stat=", Val::Digits),
];

const DIFF: Spec = Spec {
    exact: &[
        "--stat", "--shortstat", "--numstat", "--name-only", "--name-status", "--summary", "-p", "--patch", "-u",
        "--no-patch", "-s", "-w", "--ignore-all-space", "--ignore-space-change", "--ignore-blank-lines", "--no-color",
        "--word-diff", "--minimal", "--patience", "--histogram", "-R", "-M", "--find-renames", "--no-renames", "-z",
        "--full-index", "--abbrev", "--no-abbrev", "--raw", "--", "--cached", "--staged", "--check", "--exit-code",
        "--quiet", "-b",
    ],
    prefixed: DIFF_COMMON_PREFIXED,
    attached: &[("-U", Val::Digits)],
    positional: true,
};

const LOG: Spec = Spec {
    exact: &[
        "--stat", "--shortstat", "--numstat", "--name-only", "--name-status", "--summary", "-p", "--patch", "-u",
        "--no-patch", "-s", "-w", "--ignore-all-space", "--ignore-space-change", "--ignore-blank-lines", "--no-color",
        "--word-diff", "--minimal", "--patience", "--histogram", "-R", "-M", "--find-renames", "--no-renames", "-z",
        "--full-index", "--abbrev", "--no-abbrev", "--raw", "--", "--oneline", "--graph", "--decorate", "--no-decorate",
        "--all", "--branches", "--tags", "--no-merges", "--merges", "--first-parent", "--reverse", "--abbrev-commit",
        "--no-abbrev-commit", "--follow", "--date-order", "--topo-order", "-i", "--regexp-ignore-case",
    ],
    prefixed: &[
        ("--unified=", Val::Digits),
        ("--color=", COLOR),
        ("--word-diff=", Val::OneOf(&["plain", "color", "porcelain", "none"])),
        ("--diff-filter=", Val::Word),
        ("--abbrev=", Val::Digits),
        ("--stat=", Val::Digits),
        ("--max-count=", Val::Digits),
        ("--skip=", Val::Digits),
        ("--decorate=", Val::OneOf(&["short", "full", "auto", "no"])),
        ("--date=", Val::Format),
        ("--pretty=", Val::Pretty),
        ("--format=", Val::Pretty),
        ("--since=", Val::Word),
        ("--until=", Val::Word),
        ("--after=", Val::Word),
        ("--before=", Val::Word),
        ("--author=", Val::Format),
        ("--grep=", Val::Format),
    ],
    attached: &[("-n", Val::Digits), ("-U", Val::Digits), ("", Val::Digits)],
    positional: true,
};

/// Listing only: any positional argument would create a branch.
const BRANCH: Spec = Spec {
    exact: &[
        "-a", "--all", "-r", "--remotes", "-v", "-vv", "--verbose", "--list", "--show-current", "--merged",
        "--no-merged", "--no-color", "--no-column", "--ignore-case",
    ],
    prefixed: &[
        ("--color=", COLOR),
        ("--sort=", Val::Word),
    ],
    attached: &[],
    positional: false,
};

const REV_PARSE: Spec = Spec {
    exact: &[
        "--show-toplevel", "--show-prefix", "--show-cdup", "--abbrev-ref", "--short", "--verify", "-q", "--quiet",
        "--git-dir", "--is-inside-work-tree", "--is-bare-repository", "--symbolic-full-name", "--",
    ],
    prefixed: &[("--short=", Val::Digits)],
    attached: &[],
    positional: true,
};

/// A revision or pathspec: no option, no pathspec magic (`:`), no quoting or
/// shell characters. Paths are additionally confined by the caller's
/// workspace path check.
fn positional_ok(a: &str) -> bool {
    !a.is_empty()
        && !a.starts_with('-')
        && a.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/~^@{}-+,".contains(&b))
}

fn args_ok(spec: &Spec, sub: &str, args: &[&str]) -> bool {
    let mut i = 0;
    let mut after_dashdash = false;
    while i < args.len() {
        let a = args[i];
        i += 1;
        if after_dashdash || !a.starts_with('-') {
            if !spec.positional || !positional_ok(a) {
                return false;
            }
            continue;
        }
        if a == "--" {
            after_dashdash = true;
            continue;
        }
        if spec.exact.contains(&a) {
            continue;
        }
        if spec.prefixed.iter().any(|(p, shape)| a.strip_prefix(p).map(|v| value_ok(v, *shape)).unwrap_or(false)) {
            continue;
        }
        // `git log -n 5` (separate count).
        if sub == "log" && a == "-n" && i < args.len() && value_ok(args[i], Val::Digits) {
            i += 1;
            continue;
        }
        let attached = spec.attached.iter().any(|(p, shape)| {
            let value = if p.is_empty() { a.strip_prefix('-') } else { a.strip_prefix(p) };
            value.map(|v| value_ok(v, *shape)).unwrap_or(false)
        });
        if attached {
            continue;
        }
        return false;
    }
    true
}

/// `Some(argv)` (starting with `git`) if `args` (everything after `git`) is
/// auto-approvable, with the hardening options inserted; `None` if the
/// command needs an approval.
pub fn hardened_git_argv(args: &[&str]) -> Option<Vec<String>> {
    let (sub, rest) = args.split_first()?;
    let spec = match *sub {
        "status" => &STATUS,
        "diff" => &DIFF,
        "log" => &LOG,
        "branch" => &BRANCH,
        "rev-parse" => &REV_PARSE,
        _ => return None,
    };
    if !args_ok(spec, sub, rest) {
        return None;
    }
    let mut v: Vec<String> = vec!["git".into(), "--no-pager".into()];
    for kv in [
        "core.fsmonitor=false".to_string(),
        format!("core.hooksPath={}", no_such_dir()),
        "safe.bareRepository=explicit".into(),
        "log.showSignature=false".into(),
        "format.pretty=medium".into(),
        format!("gpg.program={}", no_such_dir()),
        format!("gpg.ssh.program={}", no_such_dir()),
        format!("gpg.x509.program={}", no_such_dir()),
    ] {
        v.push("-c".into());
        v.push(kv);
    }
    v.push(sub.to_string());
    if matches!(*sub, "diff" | "log") {
        v.push("--no-ext-diff".into());
        v.push("--no-textconv".into());
    }
    v.extend(rest.iter().map(|s| s.to_string()));
    Some(v)
}
