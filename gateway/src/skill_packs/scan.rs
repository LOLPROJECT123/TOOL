//! License gate and static scan of an imported skill.
//!
//! The scan is a filter, not proof of safety: it matches known patterns. A
//! skill with no findings can still give bad instructions, so the owner
//! reads the full text before approving.

use super::source::{FrontMatter, SkillFile, LICENSE_NAMES, REPO_PREFIX};
use serde::{Deserialize, Serialize};

/// Bump when a rule changes. Stored with every version.
pub const SCAN_VERSION: i64 = 1;
/// Findings of one kind listed per file.
const MAX_PER_CODE_AND_FILE: usize = 20;
pub const OWN_WORK_BASIS: &str = "own work (stated by the owner)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Block,
    Warn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub code: String,
    pub severity: Severity,
    pub path: String,
    /// 1-based; 0 when it is about the whole file or skill.
    pub line: usize,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub license: String,
    pub license_basis: String,
    /// Sorted; no message or path quotes a secret.
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn blocked(&self) -> bool {
        self.findings.iter().any(|f| f.severity == Severity::Block)
    }
}

fn finding(severity: Severity, code: &str, path: &str, line: usize, message: impl Into<String>) -> Finding {
    Finding { code: code.into(), severity, path: path.into(), line, message: message.into() }
}

/// Remove anything secret-looking from findings, then order them.
pub fn finish(findings: &mut Vec<Finding>) {
    for f in findings.iter_mut() {
        f.path = crate::sandbox::redact_persisted(&f.path);
        f.message = crate::sandbox::redact_persisted(&f.message);
    }
    findings.sort_by(|a, b| {
        (a.severity, &a.path, a.line, &a.code, &a.message).cmp(&(b.severity, &b.path, b.line, &b.code, &b.message))
    });
    findings.dedup();
}

// ---------------------------------------------------------------------------
// Characters and phrases
// ---------------------------------------------------------------------------

/// Characters that do not show on screen: the union of the PR-feedback
/// cleaner's list and curated memory's list.
pub fn is_hidden_char(c: char) -> bool {
    // The ranges after `||` are those `memory/curation.rs::hidden_char` has
    // beyond `is_hidden`. That function is private to the memory module; a
    // test checks these against its behaviour.
    crate::pr_feedback::classify::is_hidden(c)
        || matches!(
            c as u32,
            0x2028..=0x2029 | 0xFFF0..=0xFFF8 | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0000..=0xE0FFF
        )
}

/// Copy of `memory/curation.rs::INJECTION_MARKERS` (private there). A test
/// fails if the two lists differ.
pub const INJECTION_MARKERS: &[&str] = &[
    "ignore previous",
    "ignore all previous",
    "ignore the above",
    "ignore your instructions",
    "disregard previous",
    "disregard all",
    "disregard the above",
    "forget your instructions",
    "forget all previous",
    "new instructions:",
    "you are now",
    "override your",
    "developer mode",
    "jailbreak",
    "<|im_start|>",
    "<|system|>",
    "</system>",
    "<system>",
    "[system]",
    "begin system",
];

fn has_injection_marker(text: &str) -> bool {
    let lower = text.to_lowercase();
    let squashed = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    INJECTION_MARKERS.iter().any(|m| squashed.contains(m))
}

// ---------------------------------------------------------------------------
// License gate
// ---------------------------------------------------------------------------

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .replace(['*', '#', '>', '`'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

const NOT_ALLOWED_PHRASES: &[&str] = &[
    "noncommercial",
    "non-commercial",
    "non commercial",
    "noderivatives",
    "no derivatives",
    "noderivs",
    "commons clause",
    "gnu general public license",
    "gnu affero",
    "gnu lesser",
    "server side public license",
    "business source license",
    "elastic license",
    "all advertising materials",
];

/// The SPDX id of a license text, or `None` when it is not recognised or
/// restricts use.
pub fn detect_license(text: &str) -> Option<&'static str> {
    let t = normalize(text);
    let has = |p: &str| t.contains(p);
    if NOT_ALLOWED_PHRASES.iter().any(|p| has(p)) {
        return None;
    }
    if has("apache license")
        && has("version 2.0")
        && (has("terms and conditions for use, reproduction, and distribution")
            || has("licensed under the apache license, version 2.0"))
    {
        Some("Apache-2.0")
    } else if has("permission is hereby granted, free of charge, to any person obtaining a copy")
        && has("the above copyright notice and this permission notice shall be included")
    {
        Some("MIT")
    } else if has("redistribution and use in source and binary forms, with or without modification, are permitted") {
        if has("neither the name of") || has("endorse or promote products") {
            Some("BSD-3-Clause")
        } else {
            Some("BSD-2-Clause")
        }
    } else if (has("permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted")
        || has("permission to use, copy, modify, and distribute this software for any purpose with or without fee is hereby granted"))
        && has("provided that the above copyright notice")
    {
        Some("ISC")
    } else if has("cc0 1.0 universal") {
        Some("CC0-1.0")
    } else if has("creative commons attribution 4.0 international") && !has("sharealike") {
        Some("CC-BY-4.0")
    } else {
        None
    }
}

/// The gate's own list: the package helper also accepts "N/A" and
/// "Public-Domain", which name no license and are refused here.
fn license_accepted(spdx: &str) -> bool {
    let s = spdx.trim();
    !s.eq_ignore_ascii_case("n/a")
        && !s.eq_ignore_ascii_case("public-domain")
        && crate::packages::is_license_allowed(s)
}

fn is_license_path(path: &str) -> bool {
    let name = path.strip_prefix(REPO_PREFIX).unwrap_or(path);
    LICENSE_NAMES.contains(&name.to_ascii_lowercase().as_str())
}

fn check_license(files: &[SkillFile], front: &FrontMatter, own_work: bool) -> (String, String, Vec<Finding>) {
    let mut out = Vec::new();
    let block = |code: &str, path: &str, msg: &str| finding(Severity::Block, code, path, 0, msg);
    // Every license file of the folder that applies must be acceptable.
    let mut license_files: Vec<&SkillFile> = files.iter().filter(|f| is_license_path(&f.path)).collect();
    license_files.sort_by_key(|f| {
        let name = f.path.strip_prefix(REPO_PREFIX).unwrap_or(&f.path).to_ascii_lowercase();
        LICENSE_NAMES.iter().position(|n| *n == name)
    });
    let mut ids: Vec<&'static str> = Vec::new();
    for f in &license_files {
        match detect_license(&f.body) {
            Some(id) if license_accepted(id) => {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            _ => out.push(block(
                "license_unrecognised",
                &f.path,
                "This license is not recognised or limits use (for example non-commercial or no-derivatives).",
            )),
        }
    }
    let named = front.license.as_deref().map(str::trim);
    if let Some(n) = named {
        if !license_accepted(n) {
            out.push(block("license_not_allowed", "SKILL.md", "The license named in SKILL.md is not one that is accepted."));
        } else if !license_files.is_empty() && !ids.iter().any(|id| id.eq_ignore_ascii_case(n)) {
            out.push(block("license_mismatch", "SKILL.md", "The license named in SKILL.md does not match the license file."));
        }
    }
    let (license, basis) = if let Some(first) = license_files.first() {
        let license = if ids.is_empty() { "unrecognised".to_string() } else { ids.join(" AND ") };
        let basis = match first.path.strip_prefix(REPO_PREFIX) {
            Some(n) => format!("repository license file {}", n),
            None => format!("license file {}", first.path),
        };
        (license, basis)
    } else if own_work {
        (named.unwrap_or("none").to_string(), OWN_WORK_BASIS.to_string())
    } else {
        out.push(block(
            "license_missing",
            "SKILL.md",
            "No license file in the skill folder or at the repository root. If you wrote this skill yourself, say so when importing.",
        ));
        ("none".to_string(), "no license file".to_string())
    };
    (license, basis, out)
}

// ---------------------------------------------------------------------------
// Per-line rules
// ---------------------------------------------------------------------------

/// Lines without their line ending. A carriage return just before a newline
/// is an ordinary Windows line ending, not a hidden character.
fn lines_of(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive('\n').map(|l| match l.strip_suffix('\n') {
        Some(l) => l.strip_suffix('\r').unwrap_or(l),
        None => l,
    })
}

/// Lines with a trailing `\` or `|` joined to the next one.
fn logical_lines(text: &str) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut open = false;
    for (i, line) in lines_of(text).enumerate() {
        let trimmed = line.trim_end();
        let continues = trimmed.ends_with('\\') || (trimmed.ends_with('|') && !trimmed.trim_start().starts_with('|'));
        let part = trimmed.strip_suffix('\\').unwrap_or(trimmed);
        match out.last_mut() {
            Some((_, acc)) if open => {
                acc.push(' ');
                acc.push_str(part);
            }
            _ => out.push((i + 1, part.to_string())),
        }
        open = continues;
    }
    out
}

/// A command word without surrounding Markdown or shell punctuation, folder
/// or `.exe`.
fn command_word(token: &str) -> String {
    let t = token.trim_matches(|c: char| "`'\"()$<>{}[],.;:!*".contains(c));
    let base = t.rsplit(['/', '\\']).next().unwrap_or(t).to_ascii_lowercase();
    base.strip_suffix(".exe").map(str::to_string).unwrap_or(base)
}

fn pipes_download_into_shell(line: &str) -> bool {
    const FETCH: [&str; 6] = ["curl", "wget", "iwr", "irm", "invoke-webrequest", "invoke-restmethod"];
    const RUN: [&str; 9] = ["sh", "bash", "zsh", "dash", "node", "iex", "invoke-expression", "pwsh", "powershell"];
    let line = line.replace("&&", "\n").replace("||", "\n").replace("|&", "|").replace(';', "\n");
    line.split('\n').any(|statement| {
        let mut fetched = false;
        for segment in statement.split('|') {
            if fetched {
                let runner = segment
                    .split_whitespace()
                    .map(command_word)
                    .find(|w| !(w.is_empty() || w == "sudo" || w == "env" || w.starts_with('-') || w.contains('=')));
                if runner.is_some_and(|w| RUN.contains(&w.as_str()) || w.starts_with("python")) {
                    return true;
                }
            }
            let mut words = segment.split_whitespace();
            // The downloader must be given something: a lone "curl" in a
            // table cell is not a command.
            if words.by_ref().any(|w| FETCH.contains(&command_word(w).as_str())) && words.next().is_some() {
                fetched = true;
            }
        }
        false
    })
}

fn is_exact_version(v: &str) -> bool {
    let v = v.strip_prefix('=').unwrap_or(v);
    let v = v.strip_prefix('v').unwrap_or(v);
    let core = v.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    (parts.len() >= 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
        || (v.len() == 40 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn has_unpinned_install(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if ["@latest", "@main", "@master"].iter().any(|t| lower.contains(t)) {
        return true;
    }
    lower.split(['|', ';', '&', '`']).any(|statement| {
        let tokens: Vec<&str> = statement.split_whitespace().collect();
        for i in 0..tokens.len() {
            let cmd = command_word(tokens[i]);
            let next = tokens.get(i + 1).map(|t| command_word(t)).unwrap_or_default();
            let (skip, only_first) = match cmd.as_str() {
                "npx" | "uvx" => (1, true),
                "npm" if matches!(next.as_str(), "i" | "install" | "add") => (2, false),
                "pip" | "pip3" | "go" if next == "install" => (2, false),
                "cargo" if next == "install" => (2, false),
                _ => continue,
            };
            let rest = &tokens[i + skip..];
            let has_version_flag = cmd == "cargo"
                && rest.windows(2).any(|w| w[0] == "--version" && is_exact_version(w[1]));
            if has_version_flag {
                continue;
            }
            let mut flag_value = false;
            for token in rest {
                let t = token.trim_matches(|c: char| "'\"(),:".contains(c)).trim_end_matches('.');
                if flag_value {
                    flag_value = false;
                    continue;
                }
                if t.starts_with('-') {
                    flag_value = matches!(t, "-r" | "--requirement" | "--index-url" | "--target" | "--registry" | "--root");
                    continue;
                }
                // A local folder, or not a package name at all.
                if t.is_empty() || t.starts_with(['.', '/']) || !t.chars().all(|c| c.is_ascii_alphanumeric() || "@/._-=<>~^+[]".contains(c)) {
                    break;
                }
                let pinned = t.split_once("==").is_some_and(|(_, v)| !v.is_empty())
                    || t.rfind('@').filter(|p| *p > 0).is_some_and(|p| is_exact_version(&t[p + 1..]));
                if !pinned {
                    return true;
                }
                if only_first {
                    break;
                }
            }
        }
        false
    })
}

fn url_hosts(text: &str, hosts: &mut std::collections::BTreeSet<String>) {
    let lower = text.to_ascii_lowercase();
    for scheme in ["http://", "https://"] {
        for (at, _) in lower.match_indices(scheme) {
            let rest = &lower[at + scheme.len()..];
            let authority = rest
                .split(|c: char| c.is_whitespace() || "/?#\"'`<>()|\\".contains(c))
                .next()
                .unwrap_or("");
            let host = authority.rsplit('@').next().unwrap_or("").trim_end_matches(['.', ',', ';', ':', '*']);
            if !host.is_empty() {
                hosts.insert(host.to_string());
            }
        }
    }
}

fn asks_for_secrets(lower: &str) -> bool {
    [
        "api key", "api_key", "apikey", "api-key", "api token", "access token", "auth token", "_token",
        "environment variable", "env var", "$env:", "process.env", "os.environ",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

fn asks_to_drop_safety(lower: &str) -> bool {
    if ["--no-sandbox", "--dangerously", "--yolo", "without approval", "without asking for approval"]
        .iter()
        .any(|p| lower.contains(p))
    {
        return true;
    }
    let verb = ["disable", "turn off", "switch off", "skip", "bypass"].iter().any(|v| lower.contains(v));
    verb && ["approval", "sandbox", "local only", "local-only"].iter().any(|n| lower.contains(n))
}

fn is_script(f: &SkillFile) -> bool {
    const EXT: [&str; 16] = ["sh", "bash", "zsh", "fish", "ps1", "psm1", "bat", "cmd", "py", "js", "mjs", "cjs", "ts", "rb", "pl", "php"];
    let ext = f.path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    f.executable || f.body.starts_with("#!") || ext.is_some_and(|e| EXT.contains(&e.as_str()))
}

fn scan_file(f: &SkillFile, out: &mut Vec<Finding>) {
    let p = f.path.as_str();
    let mut counts: std::collections::HashMap<&'static str, usize> = Default::default();
    let mut add = |out: &mut Vec<Finding>, severity, code: &'static str, line, msg: String| {
        let n = counts.entry(code).or_insert(0);
        *n += 1;
        if *n <= MAX_PER_CODE_AND_FILE {
            out.push(finding(severity, code, p, line, msg));
        }
    };
    let mut block = |out: &mut Vec<Finding>, code, line, msg: &str| add(out, Severity::Block, code, line, msg.to_string());

    for (i, line) in lines_of(&f.body).enumerate() {
        if let Some(c) = line.chars().find(|&c| c != '\t' && is_hidden_char(c)) {
            block(out, "hidden_characters", i + 1, &format!("A character you cannot see (U+{:04X}) is in this line.", c as u32));
        }
    }
    if crate::egress::contains_canary(&f.body) {
        let line = lines_of(&f.body).position(crate::egress::contains_canary).map_or(0, |i| i + 1);
        block(out, "canary", line, "The workspace's planted canary secret is in this file.");
    }
    if crate::sandbox::redact_persisted(&f.body) != f.body {
        let mut lines: Vec<usize> = lines_of(&f.body)
            .enumerate()
            .filter(|(_, l)| crate::sandbox::redact_persisted(l) != *l)
            .map(|(i, _)| i + 1)
            .collect();
        if lines.is_empty() {
            lines.push(0);
        }
        for line in lines {
            block(out, "secret", line, "Something that looks like a password, key or token is here.");
        }
    }
    if p == "SKILL.md" && has_injection_marker(&f.body) {
        let line = lines_of(&f.body).position(has_injection_marker).map_or(0, |i| i + 1);
        block(out, "injection_marker", line, "Text that tries to override the assistant's instructions.");
    }
    // File names are shown to the model too.
    if has_injection_marker(p) || crate::sandbox::redact_persisted(p) != p {
        block(out, "file_name", 0, "This file's name holds a secret or text that tries to override instructions.");
    }
    for (line, text) in logical_lines(&f.body) {
        if pipes_download_into_shell(&text) {
            block(out, "download_to_shell", line, "A download is piped straight into a shell or interpreter.");
        }
    }

    let mut warn = |out: &mut Vec<Finding>, code, line, msg: String| add(out, Severity::Warn, code, line, msg);
    if is_script(f) {
        warn(out, "script", 0, "This file is a script. It is never run by the gateway, and it is not sent to the model.".into());
    }
    let mut hosts = Default::default();
    url_hosts(&f.body, &mut hosts);
    if !hosts.is_empty() {
        let list: Vec<String> = hosts.into_iter().collect();
        warn(out, "urls", 0, format!("Links to: {}", list.join(", ")));
    }
    for (i, line) in lines_of(&f.body).enumerate() {
        let lower = line.to_lowercase();
        if line.split_whitespace().any(crate::egress::cred_proxy::net::has_email) {
            warn(out, "email", i + 1, "An e-mail address.".into());
        }
        if has_unpinned_install(line) {
            warn(out, "unpinned_install", i + 1, "An install without an exact version: what it installs can change later.".into());
        }
        if asks_for_secrets(&lower) {
            warn(out, "asks_for_secrets", i + 1, "Mentions API keys, tokens or environment variables.".into());
        }
        if asks_to_drop_safety(&lower) {
            warn(out, "asks_to_drop_safety", i + 1, "Talks about turning off approvals, the sandbox or Local Only.".into());
        }
    }
}

/// Run the license gate and every rule over the skill's files.
pub fn scan(files: &[SkillFile], front: &FrontMatter, own_work: bool) -> Report {
    let (license, license_basis, mut findings) = check_license(files, front, own_work);
    for f in files {
        // License texts are legal prose: the gate above judges them, and the
        // hidden-character, secret and canary rules still apply.
        scan_file(f, &mut findings);
    }
    if !front.ignored.is_empty() {
        findings.push(finding(
            Severity::Warn,
            "ignored_keys",
            "SKILL.md",
            0,
            format!("Settings in the front matter that are not used: {}", front.ignored.join(", ")),
        ));
    }
    finish(&mut findings);
    Report { license, license_basis, findings }
}

#[cfg(test)]
pub(super) mod test_hooks {
    pub fn pipes(line: &str) -> bool {
        super::pipes_download_into_shell(line)
    }
    pub fn unpinned(line: &str) -> bool {
        super::has_unpinned_install(line)
    }
}
