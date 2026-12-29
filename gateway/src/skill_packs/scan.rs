//! License gate and static scan of an imported skill.
//!
//! The scan is a filter, not proof of safety: it matches known patterns. A
//! skill with no findings can still give bad instructions, so the owner
//! reads the full text before approving.

use super::source::{is_license_like, FrontMatter, SkillFile, LICENSE_NAMES, REPO_PREFIX};
use serde::{Deserialize, Serialize};

/// Bump when a rule changes. Stored with every version.
pub const SCAN_VERSION: i64 = 5;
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

#[cfg(test)]
thread_local! {
    /// Work done on this thread, so tests can bound it without a clock.
    static REDACT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static WORDS_EXAMINED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Each call reads the environment and the whole text, so it is made once
/// per file or distinct string, never once per line.
fn redact(text: &str) -> String {
    #[cfg(test)]
    REDACT_CALLS.with(|c| c.set(c.get() + 1));
    crate::sandbox::redact_persisted(text)
}

/// Remove anything secret-looking from findings, then order them.
pub fn finish(findings: &mut Vec<Finding>) {
    let mut seen: std::collections::HashMap<String, String> = Default::default();
    let mut clean = |s: &mut String| {
        *s = seen.entry(s.clone()).or_insert_with(|| redact(s)).clone();
    };
    for f in findings.iter_mut() {
        clean(&mut f.path);
        clean(&mut f.message);
    }
    order(findings);
}

/// The deterministic order findings are stored and shown in.
pub fn order(findings: &mut Vec<Finding>) {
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

/// Lower case, one space between words, Markdown marks removed, and the
/// look-alike hyphens, dashes and spaces folded to the plain ones.
fn normalize(text: &str) -> String {
    text.to_lowercase()
        .replace(['\u{2010}', '\u{2011}', '\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}', '\u{2212}', '\u{fe58}', '\u{fe63}', '\u{ff0d}'], "-")
        .replace(['\u{a0}', '\u{2007}', '\u{202f}'], " ")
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
    "mitnc",
    "excluded entity",
    "excluded entities",
    "excluded party",
    "excluded parties",
    "no anthropic",
    "functional source license",
    "polyform",
    "fair source",
    "source-available",
    "source available",
    "licenseref-",
];

/// Wording that adds a condition to a license. A phrase list: it can miss
/// other wording, which is why extra text also raises a warning.
const RIDER_PHRASES: &[&str] = &[
    "commercial purposes",
    "commercial use requires",
    "personal use only",
    "not evil",
    "additional condition",
    "additional terms",
    "proprietary",
    "may not offer",
    "strictly prohibited",
    "not for commercial",
    "commercial use is prohibited",
    "may not sell",
    "requires a subscription",
    "research use",
    "prohibits use by",
    "may not be used by",
    "annual revenue",
    "revenue ceiling",
    "revenue threshold",
    "monthly active users",
    "competing service",
    "model-as-a-service",
];

/// The sentence of a license's own official text that holds one of the
/// phrases above. It is set aside once before looking for riders.
fn official_sentence(id: &str) -> Option<&'static str> {
    match id {
        "Apache-2.0" => Some("without any additional terms or conditions"),
        "CC-BY-4.0" => Some("you may not offer or impose any additional or different terms or conditions on"),
        "CC0-1.0" => Some("including without limitation commercial purposes"),
        _ => None,
    }
}

/// Length of the official text after `normalize`.
fn official_length(id: &str) -> usize {
    match id {
        "MIT" => 1072,
        "Apache-2.0" => 10222,
        "BSD-2-Clause" => 1260,
        "BSD-3-Clause" => 1453,
        "ISC" => 731,
        "CC0-1.0" => 6887,
        _ => 16439,
    }
}

/// Words that mark a line as a condition, not as a name or a title.
const CONDITION_WORDS: [&str; 19] = [
    "use", "used", "may", "must", "not", "only", "no", "requires", "prohibited", "shall", "can", "cannot",
    "never", "you", "your", "evaluation", "compete", "permitted", "forbidden",
];

/// A copyright or title line, which every copy of a short license words its
/// own way. It is left out before the wording is compared.
fn is_attribution(line: &str) -> bool {
    let l = line
        .trim()
        .trim_start_matches(['\u{feff}', '#', '*', '>', ' '])
        .trim_end_matches(['#', '*', ' '])
        .to_lowercase();
    if l.len() > 200 || l.split(|c: char| !c.is_alphanumeric()).any(|w| CONDITION_WORDS.contains(&w)) {
        return false;
    }
    let dated = l.chars().any(|c| c.is_ascii_digit()) || l.contains("<year>") || l.contains("(c)") || l.contains('\u{a9}');
    let title = l.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).all(|w| {
        matches!(
            w,
            "the" | "mit" | "isc" | "bsd" | "license" | "licence" | "2" | "3" | "clause" | "new" | "revised"
                | "simplified" | "modified"
        )
    });
    l.trim_end_matches('.') == "all rights reserved"
        || (l.starts_with("copyright") && dated)
        || (l.starts_with('\u{a9}') && dated)
        || l.starts_with("spdx-license-identifier:")
        || title
}

/// The words of a short license: no title or copyright lines, list markers,
/// punctuation or case, so that only a change of wording shows.
fn wording(text: &str) -> String {
    let body: Vec<&str> = text
        .lines()
        .filter(|l| !is_attribution(l))
        .map(|l| {
            let l = l.trim_start_matches(['\u{feff}', ' ', '\t', '>', '#']);
            match l.split_once(char::is_whitespace) {
                Some((mark, rest)) if is_list_marker(mark) => rest,
                _ => l,
            }
        })
        .collect();
    normalize(&body.join("\n"))
        .replace("and/or", "and")
        .replace('-', "")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// "1.", "a)", "(iii)" or a bullet at the start of a line.
fn is_list_marker(mark: &str) -> bool {
    if matches!(mark, "-" | "*" | "+" | "\u{2022}") {
        return true;
    }
    let inner = mark.trim_start_matches('(').trim_end_matches([')', '.']);
    inner.len() < mark.len()
        && (1..=3).contains(&inner.len())
        && (inner.chars().all(|c| c.is_ascii_digit()) || inner.len() == 1 || inner.chars().all(|c| "ivx".contains(c)))
}

/// True when a recognised license file holds more than the license. For the
/// short licenses anything left beside the official wording counts, a name
/// filled into a clause included. The long ones are only measured: an eighth
/// more than official, and at least 400 characters, so one added sentence is
/// not seen there.
pub(crate) fn has_extra_text(id: &str, text: &str) -> bool {
    let short = match id {
        "MIT" => Some(MIT_TEXT),
        "ISC" => Some(ISC_TEXT),
        "BSD-2-Clause" => Some(BSD2_TEXT),
        "BSD-3-Clause" => Some(BSD3_TEXT),
        _ => None,
    };
    match short {
        Some(official) => wording(text) != wording(official),
        None => {
            let official = official_length(id);
            normalize(text).len() > official + (official / 8).max(400)
        }
    }
}

/// The official wording of the short licenses, without title and copyright.
const MIT_TEXT: &str = r#"Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the
following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial
portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT
LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO
EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE
USE OR OTHER DEALINGS IN THE SOFTWARE."#;

const ISC_TEXT: &str = r#"Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted, provided that the above copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE."#;

const BSD2_TEXT: &str = r#"Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."#;

const BSD3_TEXT: &str = r#"Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."#;

fn contains_word(haystack: &str, word: &str) -> bool {
    haystack.split(|c: char| !c.is_alphanumeric()).any(|w| w == word)
}

/// The SPDX id of a license text, or `None` when it is not recognised or
/// restricts use.
pub fn detect_license(text: &str) -> Option<&'static str> {
    let t = normalize(text);
    let id = recognise(&t)?;
    // Set aside only in a file about as long as the official text (the Apache
    // license without its appendix still is), never in a short stub.
    let full_length = t.len() * 5 >= official_length(id) * 4;
    let rest = match official_sentence(id) {
        Some(s) if full_length => t.replacen(s, " ", 1),
        _ => t,
    };
    let restricted = NOT_ALLOWED_PHRASES.iter().chain(RIDER_PHRASES).any(|p| rest.contains(p))
        || contains_word(&rest, "maas");
    (!restricted).then_some(id)
}

fn recognise(t: &str) -> Option<&'static str> {
    let has = |p: &str| t.contains(p);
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
pub(crate) fn license_accepted(spdx: &str) -> bool {
    let s = spdx.trim();
    !s.eq_ignore_ascii_case("n/a")
        && !s.eq_ignore_ascii_case("public-domain")
        && crate::packages::is_license_allowed(s)
}

/// A license file at the top of the skill folder, or one taken from the
/// repository root.
fn is_license_path(path: &str) -> bool {
    let name = path.strip_prefix(REPO_PREFIX).unwrap_or(path);
    !name.contains('/') && is_license_like(name)
}

fn check_license(files: &[SkillFile], front: &FrontMatter, own_work: bool) -> (String, String, Vec<Finding>) {
    let mut out = Vec::new();
    let block = |code: &str, path: &str, msg: &str| finding(Severity::Block, code, path, 0, msg);
    // Every license file of the folder that applies must be acceptable.
    let mut license_files: Vec<&SkillFile> = files.iter().filter(|f| is_license_path(&f.path)).collect();
    license_files.sort_by_key(|f| {
        let name = f.path.strip_prefix(REPO_PREFIX).unwrap_or(&f.path).to_ascii_lowercase();
        (LICENSE_NAMES.iter().position(|n| *n == name).unwrap_or(LICENSE_NAMES.len()), name)
    });
    let mut ids: Vec<&'static str> = Vec::new();
    for f in &license_files {
        match detect_license(&f.body) {
            Some(id) if license_accepted(id) => {
                if has_extra_text(id, &f.body) {
                    out.push(finding(
                        Severity::Warn,
                        "license_extra_text",
                        &f.path,
                        0,
                        "This license file has extra text. Read it before approving.",
                    ));
                }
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

const FETCH: [&str; 6] = ["curl", "wget", "iwr", "irm", "invoke-webrequest", "invoke-restmethod"];
const RUN: [&str; 16] = [
    "sh", "bash", "zsh", "ash", "dash", "fish", "ksh", "node", "deno", "bun", "perl", "ruby", "php", "iex",
    "invoke-expression", "pwsh",
];

fn is_runner(word: &str) -> bool {
    RUN.contains(&word) || word == "powershell" || word.starts_with("python")
}

/// The command a pipe segment runs, looking past `sudo`, `env`, `nohup`,
/// `exec` and `time` with their options and `NAME=value` settings.
fn command_of(segment: &str) -> Option<String> {
    let mut wrapper = String::new();
    let mut skip_value = false;
    for token in segment.split_whitespace() {
        let word = command_word(token);
        if skip_value {
            skip_value = false;
        } else if matches!(word.as_str(), "sudo" | "env" | "nohup" | "exec" | "time") {
            wrapper = word;
        } else if token.starts_with('-') {
            skip_value = match wrapper.as_str() {
                "sudo" => matches!(token, "-u" | "-g" | "-C" | "-h" | "-p" | "-r" | "-t" | "-U" | "--user" | "--group"),
                "env" => matches!(token, "-u" | "-C" | "--unset" | "--chdir"),
                "exec" => token == "-a",
                "time" => matches!(token, "-f" | "-o"),
                _ => false,
            };
        } else if !(word.is_empty() || token.contains('=')) {
            return Some(word);
        }
    }
    None
}

/// What a line does with something it downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Pipe {
    No,
    /// An interpreter reads it as data.
    Data,
    /// A shell or interpreter runs it.
    Runs,
}

fn is_interpreter(word: &str) -> bool {
    matches!(word, "node" | "deno" | "bun" | "perl" | "ruby" | "php") || word.starts_with("python")
}

fn is_inline_flag(word: &str, flag: &str) -> bool {
    match word {
        w if w.starts_with("python") => flag == "-c",
        "node" | "bun" => matches!(flag, "-e" | "-pe"),
        "perl" | "ruby" => matches!(flag, "-e" | "-ne" | "-pe"),
        _ => false,
    }
}

/// Whether inline code may run what it reads. Names only, so it can be
/// fooled; it errs towards yes.
fn runs_its_input(word: &str, code: &str) -> bool {
    let shell_like = matches!(word, "perl" | "ruby");
    if code.contains("$(") || (shell_like && (code.contains("%x") || code.matches('`').count() >= 2)) {
        return true;
    }
    // Matched anywhere, so that `os.execvp` and `create_subprocess_shell` count.
    let lower = code.to_ascii_lowercase();
    let anywhere = ["spawn", "subprocess", "compile", "exec", "eval", "system", "code.interact", "interact(", "runpy"];
    if anywhere.iter().any(|w| lower.contains(w)) || (shell_like && loads_stdin(&lower)) {
        return true;
    }
    code.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| {
        matches!(
            w,
            // Not a substring: "replace" holds "repl".
            "repl" | "child_process" | "Function" | "popen" | "__import__" | "__builtins__" | "builtins" | "globals"
                | "importlib" | "pickle" | "cPickle" | "marshal" | "pty" | "ctypes" | "vm" | "runInNewContext"
                | "runInThisContext" | "qx" | "Open3"
        ) || (shell_like && matches!(w, "load" | "do"))
    })
}

/// `require`, `load` or `do` of standard input, which runs it.
fn loads_stdin(code: &str) -> bool {
    code.match_indices("/dev/stdin").any(|(at, _)| {
        let before = code[..at].trim_end_matches(['"', '\'', '(', ' ', '\\']);
        ["require", "load", "do"].iter().any(|w| before.ends_with(w))
    })
}

/// `-i`: the interpreter goes on to run its standard input. Python also takes
/// it bundled with other letters.
fn is_interactive_flag(word: &str, flag: &str) -> bool {
    flag == "-i"
        || flag == "--interactive"
        || (word.starts_with("python")
            && flag.strip_prefix('-').is_some_and(|f| f.contains('i') && f.chars().all(|c| "bBdEhiIOPqsuvxc".contains(c))))
}

/// What interpreter `word`, given `args`, does with a download. `code` is the
/// text searched when the code is given inline. `script` is the answer when it
/// runs a script file, which then only reads the download.
fn interpreter_use<'a>(word: &str, args: impl Iterator<Item = &'a str>, code: &str, script: Pipe) -> Pipe {
    if !is_interpreter(word) {
        return Pipe::Runs;
    }
    let mut module = false;
    for raw in args {
        let arg = raw.trim_matches(|c: char| "`'\"(),.:!*".contains(c));
        if module {
            return if arg == "json.tool" { Pipe::No } else { Pipe::Runs };
        }
        if arg == "-m" && word.starts_with("python") {
            module = true;
        } else if is_interactive_flag(word, arg) {
            return Pipe::Runs;
        } else if is_inline_flag(word, arg) {
            return if runs_its_input(word, code) { Pipe::Runs } else { Pipe::Data };
        } else if raw == "-" {
            return Pipe::Runs;
        } else if !(arg.starts_with('-') || arg.starts_with('<')) && !arg.is_empty() {
            return script;
        }
    }
    Pipe::Runs
}

/// `iex (irm ...)` and `bash <(curl ...)`: the download is handed over
/// without a pipe.
fn download_in_brackets(statement: &str) -> Pipe {
    let spaced = statement.replace('(', " (");
    let tokens: Vec<&str> = spaced.split_whitespace().collect();
    let mut runner: Option<usize> = None;
    let mut worst = Pipe::No;
    for (i, token) in tokens.iter().enumerate() {
        let previous = if i == 0 { "" } else { tokens[i - 1] };
        if token.starts_with('(') && FETCH.contains(&command_word(token).as_str()) {
            if matches!(command_word(previous).as_str(), "iex" | "invoke-expression") {
                return Pipe::Runs;
            }
            if let (Some(at), true) = (runner, previous.ends_with('<')) {
                let word = command_word(tokens[at]);
                let args = tokens[at + 1..i].iter().copied();
                worst = worst.max(interpreter_use(&word, args, statement, Pipe::Data));
            }
        }
        if is_runner(&command_word(token)) {
            runner = Some(i);
        }
    }
    worst
}

/// Split at any of `marks`. With `quoted`, not inside quotes. A quote opens
/// only where a word can start, so that the apostrophe in "don't" does not.
fn split_at<'a>(text: &'a str, marks: &[char], quoted: bool) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let (mut from, mut quote, mut previous, mut escaped) = (0, None, ' ', false);
    for (i, c) in text.char_indices() {
        match quote {
            Some(q) => {
                if c == q && !escaped {
                    quote = None;
                }
                escaped = q == '"' && c == '\\' && !escaped;
            }
            None if quoted && matches!(c, '"' | '\'') && !previous.is_alphanumeric() => quote = Some(c),
            None if marks.contains(&c) => {
                parts.push(&text[from..i]);
                from = i + c.len_utf8();
            }
            None => {}
        }
        previous = c;
    }
    parts.push(&text[from..]);
    parts
}

/// The line is read both ways and the worse answer counts: split everywhere, a
/// pipe inside `sh -c "..."` is seen; split outside quotes only, inline code
/// holding `;` stays with its command.
fn download_use(line: &str) -> Pipe {
    let line = line.replace("&&", "\n").replace("||", "\n").replace("|&", "|");
    download_use_split(&line, false).max(download_use_split(&line, true))
}

fn download_use_split(line: &str, quoted: bool) -> Pipe {
    // Inline code may hold `;` and `|`, so it is searched up to the line's end.
    let code = line.split_once('|').map_or("", |(_, after)| after);
    let mut worst = Pipe::No;
    for statement in split_at(line, &[';', '\n'], quoted) {
        worst = worst.max(download_in_brackets(statement));
        let mut fetched = false;
        for segment in split_at(statement, &['|'], quoted) {
            if fetched {
                if let Some(word) = command_of(segment).filter(|w| is_runner(w)) {
                    let args = segment.split_whitespace().skip_while(|t| command_word(t) != word).skip(1);
                    worst = worst.max(interpreter_use(&word, args, code, Pipe::Runs));
                }
            }
            let mut words = segment.split_whitespace();
            // The downloader must be given something: a lone "curl" in a
            // table cell is not a command.
            if words.by_ref().any(|w| FETCH.contains(&command_word(w).as_str())) && words.next().is_some() {
                fetched = true;
            }
        }
    }
    worst
}

fn is_exact_version(v: &str) -> bool {
    let v = v.strip_prefix('=').unwrap_or(v);
    let v = v.strip_prefix('v').unwrap_or(v);
    let core = v.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    (parts.len() >= 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
        || (v.len() == 40 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Words after an install command that are examined.
const LOOK_AHEAD: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Install {
    Pinned,
    Unpinned,
    /// More words than are examined, none of them decisive so far.
    TooLong,
}

fn check_installs(line: &str) -> Install {
    let lower = line.to_ascii_lowercase();
    let mut worst = Install::Pinned;
    if ["@latest", "@main", "@master"].iter().any(|t| lower.contains(t)) {
        worst = Install::Unpinned;
    }
    for statement in lower.split(['|', ';', '&', '`']) {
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
            let after = &tokens[i + skip..];
            let rest = &after[..after.len().min(LOOK_AHEAD)];
            #[cfg(test)]
            WORDS_EXAMINED.with(|c| c.set(c.get() + rest.len()));
            let has_version_flag = cmd == "cargo"
                && rest.windows(2).any(|w| w[0] == "--version" && is_exact_version(w[1]));
            if has_version_flag {
                continue;
            }
            let mut flag_value = false;
            // Set when the command's words end inside the window.
            let mut ended = false;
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
                    ended = true;
                    break;
                }
                let pinned = t.split_once("==").is_some_and(|(_, v)| !v.is_empty())
                    || t.rfind('@').filter(|p| *p > 0).is_some_and(|p| is_exact_version(&t[p + 1..]));
                if !pinned {
                    worst = worst.max(Install::Unpinned);
                    ended = true;
                    break;
                }
                if only_first {
                    ended = true;
                    break;
                }
            }
            if !ended && after.len() > rest.len() {
                return Install::TooLong;
            }
        }
    }
    worst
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

/// Linear, line-bounded check for `curl`/`wget` piped to a shell/python/pwsh
/// runner, or PowerShell `irm`/`iwr`/`invoke-webrequest`/`invoke-restmethod`
/// piped to `iex`/`invoke-expression`.
fn has_pipe_to_shell(line: &str) -> bool {
    const CURL_FETCH: [&str; 2] = ["curl", "wget"];
    const SHELL_RUN: [&str; 9] = ["sh", "bash", "zsh", "ash", "dash", "python", "python3", "pwsh", "powershell"];
    const PS_FETCH: [&str; 4] = ["irm", "iwr", "invoke-webrequest", "invoke-restmethod"];
    const PS_RUN: [&str; 2] = ["iex", "invoke-expression"];

    let normalized = line.replace("&&", "\n").replace("||", "\n").replace("|&", "|");
    let code = normalized.split_once('|').map_or("", |(_, after)| after);
    for statement in normalized.split([';', '\n']) {
        let mut saw_curl = false;
        let mut saw_ps = false;
        for segment in statement.split('|') {
            if let Some(cmd) = command_of(segment) {
                if saw_curl && SHELL_RUN.contains(&cmd.as_str()) {
                    let args = segment.split_whitespace().skip_while(|t| command_word(t) != cmd).skip(1);
                    if interpreter_use(&cmd, args, code, Pipe::Runs) == Pipe::Runs {
                        return true;
                    }
                }
                if saw_ps && PS_RUN.contains(&cmd.as_str()) {
                    return true;
                }
            }
            let mut words = segment.split_whitespace();
            for w in words.by_ref() {
                let cw = command_word(w);
                if CURL_FETCH.contains(&cw.as_str()) {
                    if words.next().is_some() {
                        saw_curl = true;
                    }
                    break;
                }
                if PS_FETCH.contains(&cw.as_str()) {
                    if words.next().is_some() {
                        saw_ps = true;
                    }
                    break;
                }
            }
        }
    }
    false
}

/// Linear, line-bounded check for unpinned remote references such as
/// `raw.githubusercontent.com/.../(main|master)/...`, `git+https://...@(main|master)`,
/// or `curl`/`wget` downloading `.sh`/`.ps1` from a branch URL.
fn has_unpinned_remote_ref(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    for (at, _) in lower.match_indices("raw.githubusercontent.com/") {
        let rest = &lower[at + "raw.githubusercontent.com/".len()..];
        let url = rest
            .split(|c: char| c.is_whitespace() || "\"'`<>()|;".contains(c))
            .next()
            .unwrap_or("");
        let mut segs = url.split('/');
        let _owner = segs.next();
        let _repo = segs.next();
        if let Some(branch) = segs.next() {
            if matches!(branch, "main" | "master") {
                return true;
            }
        }
    }
    for prefix in ["git+https://", "git+http://", "git+ssh://"] {
        for (at, _) in lower.match_indices(prefix) {
            let rest = &lower[at + prefix.len()..];
            let url = rest
                .split(|c: char| c.is_whitespace() || "\"'`<>()|;#?".contains(c))
                .next()
                .unwrap_or("");
            if let Some((_, ref_part)) = url.rsplit_once('@') {
                if matches!(ref_part, "main" | "master") {
                    return true;
                }
            }
        }
    }
    let has_fetch = lower
        .split(|c: char| c.is_whitespace() || "|;`\"'()".contains(c))
        .any(|w| {
            let cw = command_word(w);
            cw == "curl" || cw == "wget"
        });
    if has_fetch {
        for scheme in ["https://", "http://"] {
            for (at, _) in lower.match_indices(scheme) {
                let rest = &lower[at + scheme.len()..];
                let url = rest
                    .split(|c: char| c.is_whitespace() || "\"'`<>()|;".contains(c))
                    .next()
                    .unwrap_or("");
                let path_only = url.split(['?', '#']).next().unwrap_or(url);
                let is_script_url = path_only.ends_with(".sh") || path_only.ends_with(".ps1");
                let is_branch_ref = path_only.contains("/main/")
                    || path_only.contains("/master/")
                    || path_only.contains("/refs/heads/")
                    || path_only.contains("/heads/main/")
                    || path_only.contains("/heads/master/");
                if is_script_url && is_branch_ref {
                    return true;
                }
            }
        }
    }
    false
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
    // One pass over the whole file; the changed lines are found by comparing.
    let redacted = redact(&f.body);
    if redacted != f.body {
        let mut lines: Vec<usize> = lines_of(&f.body)
            .zip(lines_of(&redacted))
            .enumerate()
            .filter(|(_, (before, after))| before != after)
            .map(|(i, _)| i + 1)
            .take(MAX_PER_CODE_AND_FILE)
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
    if has_injection_marker(p) || redact(p) != p {
        block(out, "file_name", 0, "This file's name holds a secret or text that tries to override instructions.");
    }
    let logical = logical_lines(&f.body);
    let downloads: Vec<(usize, Pipe)> =
        logical.iter().map(|(line, text)| (*line, download_use(text))).collect();
    for (line, _) in downloads.iter().filter(|(_, p)| *p == Pipe::Runs) {
        block(out, "download_to_shell", *line, "A download is piped straight into a shell or interpreter.");
    }
    for (line, text) in &logical {
        if has_pipe_to_shell(text) {
            block(out, "pipe_to_shell", *line, "A remote download is piped straight into a shell or script interpreter.");
        }
    }

    let mut warn = |out: &mut Vec<Finding>, code, line, msg: String| add(out, Severity::Warn, code, line, msg);
    for (line, _) in downloads.iter().filter(|(_, p)| *p == Pipe::Data) {
        warn(out, "download_to_interpreter", *line, "A download is handed to code on this line. Read what it does with it.".into());
    }
    for (line, text) in &logical {
        if has_unpinned_remote_ref(text) {
            warn(out, "unpinned_remote_ref", *line, "References an unpinned remote branch (main/master); pin a commit SHA or tag instead.".into());
        }
    }
    if is_script(f) {
        warn(out, "script", 0, "This file is a script. It is never run by the gateway, and it is not sent to the model.".into());
    }
    let mut hosts = Default::default();
    url_hosts(&f.body, &mut hosts);
    if !hosts.is_empty() {
        let list: Vec<String> = hosts.into_iter().collect();
        warn(out, "urls", 0, format!("Links to: {}", list.join(", ")));
    }
    let mut too_long = Vec::new();
    for (i, line) in lines_of(&f.body).enumerate() {
        let lower = line.to_lowercase();
        if line.split_whitespace().any(crate::egress::cred_proxy::net::has_email) {
            warn(out, "email", i + 1, "An e-mail address.".into());
        }
        match check_installs(line) {
            Install::Pinned => {}
            Install::Unpinned => {
                warn(out, "unpinned_install", i + 1, "An install without an exact version: what it installs can change later.".into())
            }
            Install::TooLong => too_long.push(i + 1),
        }
        if asks_for_secrets(&lower) {
            warn(out, "asks_for_secrets", i + 1, "Mentions API keys, tokens or environment variables.".into());
        }
        if asks_to_drop_safety(&lower) {
            warn(out, "asks_to_drop_safety", i + 1, "Talks about turning off approvals, the sandbox or Local Only.".into());
        }
    }
    for line in too_long.into_iter().take(MAX_PER_CODE_AND_FILE) {
        out.push(finding(Severity::Block, "line_too_long", p, line, "An install command on this line is too long to check."));
    }
}

/// License-like files the gate did not look at get one warning.
pub fn warn_unused_licenses(report: &mut Report, unused: &[String]) {
    if unused.is_empty() {
        return;
    }
    let mut list = unused.iter().take(10).cloned().collect::<Vec<_>>().join(", ");
    if unused.len() > 10 {
        list.push_str(&format!(" and {} more", unused.len() - 10));
    }
    report.findings.push(finding(
        Severity::Warn,
        "license_file_not_used",
        "SKILL.md",
        0,
        format!("These license-like files were not checked. Read them in the repository: {}", list),
    ));
    finish(&mut report.findings);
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
        super::download_use(line) == super::Pipe::Runs
    }
    pub fn pipes_data(line: &str) -> bool {
        super::download_use(line) == super::Pipe::Data
    }
    pub fn pipe_to_shell(line: &str) -> bool {
        super::has_pipe_to_shell(line)
    }
    pub fn unpinned_remote_ref(line: &str) -> bool {
        super::has_unpinned_remote_ref(line)
    }
    pub fn unpinned(line: &str) -> bool {
        super::check_installs(line) == super::Install::Unpinned
    }
    pub fn too_long(line: &str) -> bool {
        super::check_installs(line) == super::Install::TooLong
    }
    /// (redaction calls, install words examined) on this thread since the
    /// last reset.
    pub fn work() -> (usize, usize) {
        (super::REDACT_CALLS.with(|c| c.get()), super::WORDS_EXAMINED.with(|c| c.get()))
    }
    pub fn reset_work() {
        super::REDACT_CALLS.with(|c| c.set(0));
        super::WORDS_EXAMINED.with(|c| c.set(0));
    }
}
