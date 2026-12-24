//! Each file tool is run as it is once approved, on a file that holds a value
//! the reading tool hides.

use crate::db::Database;
use crate::harness_engine::{line_hash, HashlineEdit, PermissionMode};
use crate::sandbox::tests::req_for;
use crate::sandbox::*;
use tempfile::{tempdir, TempDir};

struct Env {
    _dir: TempDir,
    ws: std::path::PathBuf,
    db: Database,
}

fn env() -> Env {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let db = Database::open(&dir.path().join("h.db")).unwrap();
    Env { _dir: dir, ws, db }
}

/// A made-up key in the shape the redactor knows.
fn key() -> String {
    format!("ghp_{}", "a1B2".repeat(9))
}

impl Env {
    fn put(&self, name: &str, text: &str) {
        std::fs::write(self.ws.join(name), text).unwrap();
    }

    fn get(&self, name: &str) -> String {
        std::fs::read_to_string(self.ws.join(name)).unwrap()
    }

    async fn tool(&self, tool: &str, cmd: &str) -> ToolExecResult {
        let req = req_for("s1", tool, SandboxMode::WorkspaceWrite, cmd, None);
        perform_effect(&self.db, &self.ws, &req, active_sandbox_tier(), "WorkspaceWrite", &persisted_command(&req), None, None)
            .await
            .unwrap()
    }

    /// The file as a model is shown it.
    async fn shown(&self, name: &str) -> String {
        let shown = self.tool("file_read", name).await.stdout;
        assert!(shown.contains("[REDACTED") && !shown.contains(&key()), "{shown}");
        shown
    }

    async fn write(&self, name: &str, text: &str) -> ToolExecResult {
        self.tool("file_write", &format!("{name}\n{text}")).await
    }

    async fn edit(&self, name: &str, old: &str, new: &str) -> ToolExecResult {
        let cmd = serde_json::json!({ "path": name, "old_string": old, "new_string": new, "replace_all": false });
        self.tool("file_edit", &cmd.to_string()).await
    }

    /// Replaces line `n` (from 1); returns whether it was done and the summary.
    fn hashline(&self, name: &str, n: usize, replacement: &str) -> (bool, String) {
        let text = self.get(name);
        let edit = HashlineEdit {
            start_line: n,
            start_hash: line_hash(text.lines().nth(n - 1).unwrap()),
            end_line: None,
            end_hash: None,
            replacement: replacement.into(),
        };
        let ops = vec![crate::durable::CodeModeOp::EditHashline { path: name.into(), edits: vec![edit] }];
        let batch = crate::durable::execute_code_mode(&self.ws, &ops, PermissionMode::FullAccess);
        (batch.results[0].ok, batch.results[0].summary.clone())
    }
}

fn settings() -> String {
    format!("name = demo\ntoken = {}\nsize = 1\n", key())
}

#[tokio::test]
async fn file_write_does_not_put_a_placeholder_over_a_value() {
    let e = env();
    e.put("app.conf", &settings());
    let shown = e.shown("app.conf").await;
    let out = e.write("app.conf", &shown.replace("size = 1", "size = 2")).await;
    assert_eq!((out.status.as_str(), out.stderr.as_str()), ("error", hidden_values::REFUSAL));
    assert_eq!(e.get("app.conf"), settings());
}

#[tokio::test]
async fn file_edit_does_not_put_a_placeholder_over_a_value() {
    let e = env();
    e.put("app.conf", &settings());
    let shown = e.shown("app.conf").await;
    let line = shown.lines().nth(1).unwrap();
    let out = e.edit("app.conf", &key(), line).await;
    assert_eq!(out.status, "error");
    assert!(out.reason.contains(hidden_values::REFUSAL), "{}", out.reason);
    assert_eq!(e.get("app.conf"), settings());
    // The other lines can be edited.
    assert_eq!(e.edit("app.conf", "size = 1", "size = 2").await.status, "executed");
    assert_eq!(e.get("app.conf"), settings().replace("size = 1", "size = 2"));
}

#[tokio::test]
async fn a_hashline_edit_does_not_put_a_placeholder_over_a_value() {
    let e = env();
    e.put("app.conf", &settings());
    let shown = e.shown("app.conf").await;
    // The hidden line is not edited, and its placeholder goes on no other.
    let (ok, summary) = e.hashline("app.conf", 2, shown.lines().nth(1).unwrap());
    assert!(!ok && summary.contains("A line in this edit holds a hidden value."), "the hidden line was not refused");
    let (ok, summary) = e.hashline("app.conf", 3, shown.lines().nth(1).unwrap());
    assert!(!ok && summary.contains(hidden_values::REFUSAL), "the placeholder was not refused");
    assert!(e.get("app.conf") == settings(), "the file changed");
    assert!(e.hashline("app.conf", 3, "size = 2").0);
    assert_eq!(e.get("app.conf"), settings().replace("size = 1", "size = 2"));
}

#[tokio::test]
async fn a_file_that_holds_a_placeholder_stays_editable() {
    let e = env();
    let text = "shown as [REDACTED_SECRET] in logs\nsize = 1\n";
    e.put("notes.md", text);
    assert_eq!(e.write("notes.md", &text.replace('1', "2")).await.status, "executed");
    assert_eq!(e.get("notes.md"), text.replace('1', "2"));
    assert_eq!(e.edit("notes.md", "size = 2", "size = 3").await.status, "executed");
    assert!(e.hashline("notes.md", 2, "size = 4").0);
    assert_eq!(e.get("notes.md"), text.replace('1', "4"));
    // One more than the file holds is one too many.
    let two = format!("{text}[REDACTED_EMAIL]\n");
    assert_eq!(e.write("notes.md", &two).await.status, "error");
    assert_eq!(e.get("notes.md"), text.replace('1', "4"));
}

#[tokio::test]
async fn a_placeholder_can_be_removed_and_written_to_a_new_file() {
    let e = env();
    e.put("notes.md", "a [REDACTED_SECRET] b [REDACTED_SECRET]\n");
    assert_eq!(e.write("notes.md", "a [REDACTED_SECRET] b\n").await.status, "executed");
    assert_eq!(e.edit("notes.md", "[REDACTED_SECRET]", "gone").await.status, "executed");
    assert_eq!(e.get("notes.md"), "a gone b\n");

    assert_eq!(e.write("new.md", "x [REDACTED_SECRET]").await.status, "executed");
    assert_eq!(e.get("new.md"), "x [REDACTED_SECRET]");
    e.put("empty.md", "");
    assert_eq!(e.write("empty.md", "x [REDACTED_SECRET]").await.status, "executed");
    assert_eq!(e.get("empty.md"), "x [REDACTED_SECRET]");
}

#[tokio::test]
async fn file_search_shows_lines_as_the_whole_file_does() {
    let e = env();
    // Made-up key block and token.
    let body = "Qz7mK2pX".repeat(7);
    let text = format!(
        "{}\n{body}\n{body}\n{}\ntoken = {}\n",
        ["-----BEGIN ", "PRIVATE KEY", "-----"].concat(),
        ["-----END ", "PRIVATE KEY", "-----"].concat(),
        key(),
    );
    e.put("app.conf", &text);
    for (n, (query, matches)) in [("Qz7m", 2), ("token", 1)].into_iter().enumerate() {
        let cmd = serde_json::json!({ "query": query, "root": null, "case_sensitive": false, "max_matches": null });
        let out = e.tool("file_search", &cmd.to_string()).await;
        assert!(out.status == "executed", "query {n} did not run");
        let found: serde_json::Value = serde_json::from_str(&out.stdout).unwrap();
        let found = found["matches"].as_array().unwrap();
        assert_eq!(found.len(), matches, "query {n}");
        for (at, m) in found.iter().enumerate() {
            let shown = m["text"].as_str().unwrap();
            assert!(shown.contains("[REDACTED_SECRET]"), "query {n}, match {at}: no mark");
            assert!(m["hash"] == line_hash(shown).as_str(), "query {n}, match {at}: hash of another text");
            let all = m.to_string();
            assert!(!all.contains(&body) && !all.contains(&key()), "query {n}, match {at}: a hidden value");
        }
    }
}

fn edit_of(name: &str, old: &str, new: &str, all: bool) -> String {
    serde_json::json!({ "path": name, "old_string": old, "new_string": new, "replace_all": all }).to_string()
}

#[tokio::test]
async fn replacing_every_occurrence_leaves_hidden_values_alone() {
    let e = env();
    // Made-up values: the same letters stand in plain lines, in a password
    // and in a key block.
    let word = "Qz7mK2pX";
    let block = format!(
        "{}\n{}\n{}",
        ["-----BEGIN ", "PRIVATE KEY", "-----"].concat(),
        word.repeat(7),
        ["-----END ", "PRIVATE KEY", "-----"].concat(),
    );
    let address = ["postgres://app:", word, "pw@db.example.invalid/x"].concat();
    let text = format!("note = {word}\nurl = {address}\n{block}\nlast = {word}\n");
    e.put("app.conf", &text);
    let out = e.tool("file_edit", &edit_of("app.conf", word, "plain", true)).await;
    assert!(out.status == "executed" && out.reason.contains("(2 replacement(s))"), "not two replacements");
    let wanted = text.replace(&format!("note = {word}"), "note = plain").replace(&format!("last = {word}"), "last = plain");
    assert!(e.get("app.conf") == wanted, "a hidden value changed, or a plain line did not");

    // A text that takes a whole value along is not replaced everywhere either.
    let out = e.tool("file_edit", &edit_of("app.conf", &format!("app:{word}pw@"), "x", true)).await;
    assert!(out.reason == "old_string was not found in the file; nothing was changed.", "another answer");
    assert!(e.get("app.conf") == wanted, "the file changed");
}

#[tokio::test]
async fn a_whole_value_can_be_changed_but_not_a_part_of_one() {
    let e = env();
    e.put("app.conf", &settings());
    let parts = [key()[..8].to_string(), key()[8..].to_string(), format!("token = {}", &key()[..6]), "ghp_zzzz".to_string()];
    for (n, part) in parts.iter().enumerate() {
        for all in [false, true] {
            let out = e.tool("file_edit", &edit_of("app.conf", part, "x", all)).await;
            assert!(out.reason == "old_string was not found in the file; nothing was changed.", "text {n}: another answer");
            assert!(e.get("app.conf") == settings(), "text {n}: the file changed");
        }
    }
    let next = format!("ghp_{}", "c3D4".repeat(9));
    let out = e.tool("file_edit", &edit_of("app.conf", &key(), &next, false)).await;
    assert!(out.status == "executed", "the value was not changed");
    assert!(e.get("app.conf") == settings().replace(&key(), &next), "the file is not as wanted");
}

#[tokio::test]
async fn text_with_a_placeholder_keeps_every_hidden_value() {
    let e = env();
    let text = format!("shown as [REDACTED_SECRET] in logs\ntoken = {}\n", key());
    // As many placeholders as before, and the value gone.
    let moved = "shown as a mark in logs\ntoken = [REDACTED_SECRET]\n";
    e.put("app.conf", &text);
    let out = e.write("app.conf", moved).await;
    assert!(out.stderr == hidden_values::REFUSAL, "file_write was not refused");
    let out = e.tool("file_edit", &edit_of("app.conf", text.trim_end(), moved.trim_end(), false)).await;
    assert!(out.reason.contains(hidden_values::REFUSAL), "file_edit was not refused");
    assert!(e.get("app.conf") == text, "the file changed");
    // The value stays, so the rest can be written.
    let kept = text.replace("in logs", "here");
    assert!(e.write("app.conf", &kept).await.status == "executed", "not written");
    assert!(e.get("app.conf") == kept, "the file is not as wanted");
}

/// A made-up token that no form knows; only the word on the line before it
/// marks it.
fn bare_token() -> String {
    ["Nx4qT7", "bLm2Rz9", "Kd5wVc8"].concat()
}

#[tokio::test]
async fn file_edit_does_not_show_what_was_hidden() {
    let e = env();
    let token = bare_token();
    let text = format!("Authorization: Bearer\n{token}\nsize = 1\n");
    e.put("app.conf", &text);
    for (n, (old, new)) in [("Bearer", "none"), ("Authorization: Bearer\n", ""), ("Bearer\n", "Bearer x ")].into_iter().enumerate() {
        let out = e.tool("file_edit", &edit_of("app.conf", old, new, false)).await;
        assert!(out.reason.contains(hidden_values::WOULD_SHOW), "edit {n} was not refused");
        assert!(e.get("app.conf") == text, "edit {n}: the file changed");
    }
    let out = e.tool("file_edit", &edit_of("app.conf", "size = 1", "size = 2", false)).await;
    assert!(out.status == "executed", "a line beside the value was not edited");
    // The whole value, replaced by another.
    let out = e.tool("file_edit", &edit_of("app.conf", &token, "none", false)).await;
    assert!(out.status == "executed", "the value was not replaced");
    assert!(e.get("app.conf") == "Authorization: Bearer\nnone\nsize = 2\n", "the file is not as wanted");

    // Text joined to a value can stop it from being recognised.
    e.put("app.conf", &settings());
    let out = e.tool("file_edit", &edit_of("app.conf", " = ghp", "x", false)).await;
    assert!(out.reason == "old_string was not found in the file; nothing was changed.", "a cut into the value");
    let out = e.tool("file_edit", &edit_of("app.conf", "token = ", "token", false)).await;
    assert!(out.reason.contains(hidden_values::WOULD_SHOW), "the joined word was not refused");
    assert!(e.get("app.conf") == settings(), "the file changed");
}

#[tokio::test]
async fn a_key_block_is_removed_whole_or_not_touched() {
    let e = env();
    let header = ["-----BEGIN ", "PRIVATE KEY", "-----"].concat();
    let block = format!("{header}\n{}\n{}", "Qz7mK2pX".repeat(7), ["-----END ", "PRIVATE KEY", "-----"].concat());
    let text = format!("before\n{block}\nafter\n");
    e.put("app.pem", &text);
    let out = e.tool("file_edit", &edit_of("app.pem", &header, "no header", false)).await;
    assert!(out.reason == "old_string was not found in the file; nothing was changed.", "the header was edited");
    assert!(e.get("app.pem") == text, "the file changed");
    let out = e.tool("file_edit", &edit_of("app.pem", &format!("{block}\n"), "", false)).await;
    assert!(out.status == "executed", "the whole block was not removed");
    assert!(e.get("app.pem") == "before\nafter\n", "the file is not as wanted");
}

#[tokio::test]
async fn a_value_that_also_stands_in_plain_sight_does_not_stop_edits() {
    let e = env();
    let word = ["zzPw9", "Qz7mK2"].concat();
    let text = format!("url = postgres://app:{word}@db.example.invalid/x\nnote = {word}\nsize = 1\n");
    e.put("app.conf", &text);
    let out = e.tool("file_edit", &edit_of("app.conf", "size = 1", "size = 2", false)).await;
    assert!(out.status == "executed", "the edit was refused");
    assert!(e.get("app.conf") == text.replace("size = 1", "size = 2"), "the file is not as wanted");
}

#[tokio::test]
async fn a_literal_placeholder_in_a_file_does_not_hold_its_values() {
    let e = env();
    let other = format!("ghp_{}", "c3D4".repeat(9));
    let next = format!("ghp_{}", "e5F6".repeat(9));
    let text = format!("# shown as [REDACTED] in logs\nfirst = {}\nsecond = {other}\n", key());
    e.put("app.conf", &text);

    // A typed placeholder over a value is refused by all three tools.
    let marked = text.replace(&key(), "[REDACTED_SECRET]");
    let out = e.write("app.conf", &marked).await;
    assert!(out.stderr == hidden_values::REFUSAL, "file_write was not refused");
    let out = e.tool("file_edit", &edit_of("app.conf", &key(), "[REDACTED_SECRET]", false)).await;
    assert!(out.reason.contains(hidden_values::REFUSAL), "file_edit was not refused");
    assert!(!e.hashline("app.conf", 2, "first = [REDACTED_SECRET]").0, "edit_hashline was not refused");
    assert!(e.get("app.conf") == text, "the file changed");

    let out = e.tool("file_edit", &edit_of("app.conf", &key(), &next, false)).await;
    assert!(out.status == "executed", "a value was not changed");
    assert!(e.get("app.conf") == text.replace(&key(), &next), "the file is not as wanted");
}

#[tokio::test]
async fn everyday_edits_beside_a_value_work() {
    let e = env();
    let key = key();
    let files = [
        (".env", format!("API_KEY={key}\nPORT=8080\n"), "PORT=8080", "PORT=9090", 2),
        ("app.yaml", format!("service:\n  token: {key}\n  replicas: 1\n"), "  replicas: 1", "  replicas: 2", 3),
        ("app.json", format!("{{\n  \"token\": \"{key}\",\n  \"port\": 1\n}}\n"), "  \"port\": 1", "  \"port\": 2", 3),
        ("main.rs", format!("const TOKEN: &str = \"{key}\";\nfn main() {{}}\n"), "fn main() {}", "fn main() { run(); }", 2),
    ];
    for (name, text, old, new, line) in files {
        e.put(name, &text);
        let out = e.tool("file_edit", &edit_of(name, old, new, false)).await;
        assert!(out.status == "executed", "{name}: file_edit failed");
        assert!(e.get(name) == text.replace(old, new), "{name}: not as wanted after file_edit");
        assert!(e.hashline(name, line, old).0, "{name}: edit_hashline failed");
        assert!(e.get(name) == text, "{name}: not as wanted after edit_hashline");
    }
}

#[tokio::test]
async fn an_answer_does_not_depend_on_the_typed_value() {
    let e = env();
    e.put("app.conf", &settings());
    let other = format!("ghp_{}", "z9Y8".repeat(9));
    for (n, typed) in [key(), other].into_iter().enumerate() {
        let old = format!("token = [REDACTED_SECRET]{typed}");
        let out = e.tool("file_edit", &edit_of("app.conf", &old, "x", false)).await;
        assert!(out.reason == "old_string holds a placeholder. Use only the text beside it.", "text {n}: file_edit");
        let (ok, summary) = e.hashline("app.conf", 2, &format!("token = {typed}"));
        assert!(
            !ok && summary.ends_with("A line in this edit holds a hidden value. Change the text beside it with file_edit, or ask the owner to change the value. Nothing was changed."),
            "text {n}: edit_hashline"
        );
        assert!(e.get("app.conf") == settings(), "text {n}: the file changed");
    }
}

#[tokio::test]
async fn what_follows_a_value_is_edited_the_same_whatever_the_value_ends_in() {
    let e = env();
    // Two made-up values that differ only in their last characters. The
    // visible text after each repeats the end of the first.
    for (tail, other) in [("q", "m"), ("7q", "4m"), ("z7q", "k4m")] {
        let values = [tail, other].map(|end| format!("ghp_{}{end}", "a1B2".repeat(8)));
        let old = format!("{tail},{tail}");
        let layouts = [
            format!(",{tail},{tail}\n"),
            format!(",{tail},{tail},{tail}\nnext = {tail},{tail}\n"),
        ];
        for (layout, visible) in layouts.iter().enumerate() {
            for all in [false, true] {
                let mut seen = Vec::new();
                for value in &values {
                    e.put("app.conf", &format!("token = {value}{visible}"));
                    let out = e.tool("file_edit", &edit_of("app.conf", &old, "x", all)).await;
                    let after = e.get("app.conf");
                    assert!(after.starts_with(&format!("token = {value}")), "the value changed");
                    seen.push((out.status, out.reason, after[format!("token = {value}").len()..].to_string()));
                }
                let case = format!("{} characters, layout {layout}, all {all}", tail.len());
                assert!(seen[0] == seen[1], "{case}: the answer or the visible part differs");
                // The first layout has one visible place, the second more.
                assert!(layout > 0 || seen[0].0 == "executed", "{case}: not edited");
            }
        }
    }
}

#[tokio::test]
async fn a_value_hidden_only_in_part_after_an_edit_is_not_written() {
    let e = env();
    // A made-up value that is known, at the start of a longer one that only
    // the word before it marks.
    let known = ["zzReg-part-", "7Qm4nW2p"].concat();
    register_secret_value(&known);
    let text = format!("Authorization: Bearer\n{known}Kd5wVc8xT2\nsize = 1\n");
    e.put("app.conf", &text);
    let out = e.tool("file_edit", &edit_of("app.conf", "Bearer", "none", false)).await;
    assert!(out.reason.contains(hidden_values::WOULD_SHOW), "not refused");
    assert!(e.get("app.conf") == text, "the file changed");
}

/// What a tool is shown of the file: each line's hash and text.
fn numbered(e: &Env, name: &str) -> Vec<(String, String)> {
    let ops = vec![crate::durable::CodeModeOp::ReadLines { path: name.into(), start_line: None, end_line: None }];
    let batch = crate::durable::execute_code_mode(&e.ws, &ops, PermissionMode::FullAccess);
    let shown = batch.results[0].data["annotated"].as_str().unwrap();
    shown
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (hash, text) = line.split_once(':').unwrap().1.split_once("| ").unwrap();
            (hash.to_string(), text.to_string())
        })
        .collect()
}

#[tokio::test]
async fn random_edits_keep_values_hidden_and_refuse_only_what_would_show_one() {
    let e = env();
    let mut seed: u64 = 0x2026_1225;
    let mut pick = move |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    let token = key();
    let block = [
        ["-----BEGIN ", "PRIVATE KEY", "-----"].concat(),
        "Qz7mK2pX".repeat(7),
        ["-----END ", "PRIVATE KEY", "-----"].concat(),
    ];
    let replacements = ["", "\u{e9} more", "two\nlines", "a\nb\nc"];
    let (mut refused, mut accepted) = (0, 0);

    for round in 0..600 {
        let newline = ["\n", "\r\n"][pick(2)];
        // Every other round has one edit that would show a value.
        let would_show = round % 2 == 0;
        let by_lines = (round / 2) % 2 == 0;

        // Each line, and whether it is the only thing that marks the next.
        // A line that can be edited carries a tag of its own, "#n.".
        let mut lines: Vec<(String, bool)> = Vec::new();
        let mut secrets = vec![token.clone(), "Qz7mK2pX".to_string()];
        let items = 2 + pick(8);
        let pair_at = pick(items);
        for n in 0..items {
            match if n == pair_at { 4 } else { pick(5) } {
                0 => lines.push((format!("plain \u{e9}\u{2014}\u{4e2d} words #{n}."), false)),
                1 => lines.push((format!("size = {n} #{n}."), false)),
                2 => lines.push((format!("token = {token} #{n}."), false)),
                3 => lines.extend(block.iter().map(|l| (l.clone(), false))),
                _ => {
                    let alone = format!("Nx4qT7bLm2Rz9Kd5w{n}");
                    lines.push((format!("#{n}. Authorization: Bearer"), true));
                    lines.push((alone.clone(), false));
                    secrets.push(alone);
                }
            }
        }
        let mut source = lines.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join(newline);
        if pick(2) == 0 {
            source.push_str(newline);
        }
        e.put("notes.txt", &source);
        let shown = numbered(&e, "notes.txt");
        let marking: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].1).collect();

        let (done, wanted) = if by_lines {
            // Lines that are shown as they are.
            let mut open: Vec<bool> = (0..lines.len()).map(|i| shown[i].1 == lines[i].0).collect();
            // First line, last line and replacement of each edit.
            let mut spans: Vec<(usize, usize, &str)> = Vec::new();
            for edit in 0..1 + pick(4) {
                let starts: Vec<usize> = match (edit, would_show) {
                    (0, true) => marking.clone(),
                    _ => (0..lines.len()).filter(|&i| open[i] && (would_show || !lines[i].1)).collect(),
                };
                if starts.is_empty() {
                    break;
                }
                let first = starts[pick(starts.len())];
                let mut last = first;
                for _ in 0..pick(3) {
                    let next = last + 1;
                    if next < lines.len() && open[next] && (would_show || !lines[next].1) {
                        last = next;
                    }
                }
                open[first..=last].iter_mut().for_each(|o| *o = false);
                spans.push((first, last, replacements[pick(replacements.len())]));
            }
            let edits = spans
                .iter()
                .map(|&(first, last, replacement)| HashlineEdit {
                    start_line: first + 1,
                    start_hash: shown[first].0.clone(),
                    end_line: Some(last + 1),
                    end_hash: None,
                    replacement: replacement.into(),
                })
                .collect();
            let ops = vec![crate::durable::CodeModeOp::EditHashline { path: "notes.txt".into(), edits }];
            let batch = crate::durable::execute_code_mode(&e.ws, &ops, PermissionMode::FullAccess);
            let mut wanted = Vec::new();
            for (i, line) in source.lines().enumerate() {
                match spans.iter().find(|span| (span.0..=span.1).contains(&i)) {
                    Some(span) if span.0 == i => wanted.extend(span.2.lines()),
                    Some(_) => {}
                    None => wanted.push(line),
                }
            }
            (batch.results[0].ok, format!("{}\n", wanted.join("\n")))
        } else {
            let replacement = replacements[pick(replacements.len())];
            let tagged: Vec<&str> = lines.iter().filter(|l| l.0.contains('#')).map(|l| l.0.as_str()).collect();
            let (old, all) = if would_show {
                (lines[marking[pick(marking.len())]].0.clone(), false)
            } else if pick(2) == 0 {
                ("#".to_string(), true)
            } else {
                let line = tagged[pick(tagged.len())];
                let tag = &line[line.find('#').unwrap()..];
                (tag[..tag.find('.').unwrap() + 1].to_string(), false)
            };
            let out = e.tool("file_edit", &edit_of("notes.txt", &old, replacement, all)).await;
            // Only one tag or one line, unless every tag is replaced.
            (out.status == "executed", source.replace(&old, replacement))
        };

        assert!(done != would_show, "round {round}: done {done}, would show {would_show}");
        if done {
            accepted += 1;
            assert!(e.get("notes.txt") == wanted, "round {round}: the file is not as wanted");
        } else {
            refused += 1;
            assert!(e.get("notes.txt") == source, "round {round}: the file changed");
        }
        let after = numbered(&e, "notes.txt");
        for (n, secret) in secrets.iter().enumerate() {
            assert!(after.iter().all(|line| !line.1.contains(secret)), "round {round}: secret {n} is shown");
        }
    }
    // Every round had a hidden value.
    assert!(refused >= 100 && accepted >= 100, "{refused} refused, {accepted} accepted");
}

/// Run by hand: the time `file_search` takes on 2 MB and 200 files of 16 KB
/// when every file holds a hit.
#[tokio::test]
#[ignore]
async fn file_search_timing() {
    let e = env();
    let filler = "an ordinary line of words and = values\n";
    let hit = "a line to be found here\n";
    // A file of about `size` bytes with the lines of `hits` spread over it.
    let file = |size: usize, hits: &[&str]| {
        let mut text = String::new();
        for (n, line) in hits.iter().enumerate() {
            while text.len() < size * n / hits.len() {
                text.push_str(filler);
            }
            text.push_str(line);
        }
        while text.len() + filler.len() <= size {
            text.push_str(filler);
        }
        text
    };
    let secret = format!("token = {} found\n", key());
    e.put("big.txt", &file(2 * 1024 * 1024 - 100, &[hit; 100]));
    e.put("f0.txt", &file(16 * 1024, &[&secret, hit]));
    for n in 1..200 {
        e.put(&format!("f{n}.txt"), &file(16 * 1024, &[hit, hit]));
    }
    let cmd = serde_json::json!({ "query": "found", "root": null, "case_sensitive": false, "max_matches": 500 });
    for _ in 0..2 {
        let started = std::time::Instant::now();
        let out = e.tool("file_search", &cmd.to_string()).await;
        println!("TIME file_search {:?}", started.elapsed());
        assert_eq!(out.status, "executed");
        let found: serde_json::Value = serde_json::from_str(&out.stdout).unwrap_or_default();
        assert_eq!(found["matches"].as_array().map(Vec::len), Some(500), "hits");
        assert_eq!(found["files_scanned"], 201, "files");
        assert!(out.stdout.contains("[REDACTED_SECRET]") && !out.stdout.contains(&key()), "the value is not shown marked");
    }
}
