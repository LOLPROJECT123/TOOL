//! Which `git` invocations run without an approval, and how they are run.
//!
//! An allowlist per subcommand of exact flags and `--flag=` prefixes with a
//! checked value shape. Git accepts any unambiguous abbreviation of a long
//! option (`--out=` means `--output=`), so a denylist cannot be complete;
//! anything not listed here needs an approval. Global options before the
//! subcommand (`-c`, `-C`, `--git-dir`, `--exec-path`, ...) are never
//! auto-approved.
//!
//! Auto-approved git runs with `--no-pager`, `core.fsmonitor=false` and
//! `log.showSignature=false`, plus `--no-ext-diff --no-textconv` for `diff`
//! and `log`, so repository config cannot make a "read-only" command start
//! another program. Residual: clean/smudge filters named in
//! `.gitattributes` and defined in the repository's own config can still
//! run during `status`/`diff`; they run inside the same OS sandbox, and
//! defining one needs an approved write to `.git/config`.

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
}

fn value_ok(v: &str, shape: Val) -> bool {
    match shape {
        Val::Digits => !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()),
        Val::Word => !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)),
        Val::Format => {
            !v.is_empty()
                && v.bytes().all(|b| b.is_ascii_graphic() && !b"\"'`\\$;|&<>".contains(&b))
                && !v.contains("%G")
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
        ("--pretty=", Val::Format),
        ("--format=", Val::Format),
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
    let mut v: Vec<String> = ["git", "--no-pager", "-c", "core.fsmonitor=false", "-c", "log.showSignature=false", sub]
        .iter()
        .map(|s| s.to_string())
        .collect();
    if matches!(*sub, "diff" | "log") {
        v.push("--no-ext-diff".into());
        v.push("--no-textconv".into());
    }
    v.extend(rest.iter().map(|s| s.to_string()));
    Some(v)
}
