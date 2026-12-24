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
    let (ok, summary) = e.hashline("app.conf", 2, shown.lines().nth(1).unwrap());
    assert!(!ok && summary.contains(hidden_values::REFUSAL), "{summary}");
    assert_eq!(e.get("app.conf"), settings());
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
