//! Acceptance tests for the canonical tool-call layer (#63).

use super::canonical::{canonicalize, to_exec};
use super::*;
use crate::harness_engine::PermissionMode;
use crate::sandbox::{approval_action_hash, execute_sandboxed_tool_at, EffectStep};
use axum::http::HeaderValue;
use chrono::{Duration as ChronoDuration, Utc};
use std::path::PathBuf;
use tempfile::TempDir;

const SECRET: &str = "sk-SECRETVALUE0123456789";

struct Env {
    _dir: TempDir,
    db: Database,
    ws: PathBuf,
    outside: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "OUTSIDE needle").unwrap();
    let db = Database::open(&dir.path().join("t.db")).unwrap();
    Env { _dir: dir, db, ws, outside }
}

fn hdr() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    h
}

fn body(tool: &str, args: Value, session: &str, mode: &str) -> Value {
    json!({
        "tool": tool, "args": args, "session_id": session, "actor": "agent",
        "source_trust": "user", "sandbox_mode": mode, "approval_policy": "granular"
    })
}

async fn call(e: &Env, v: &Value) -> Reply {
    tool_call(&e.db, &e.ws, &hdr(), v.to_string().as_bytes()).await
}

fn req_from(tool: &str, args: Value, session: &str, code: Option<&str>) -> ToolExecRequest {
    let c = canonicalize(tool, &args).unwrap();
    let (t, cmd) = to_exec(&c).unwrap();
    ToolExecRequest {
        session_id: session.into(),
        actor: "agent".into(),
        tool_name: t.into(),
        command: cmd,
        source_trust: "user".into(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        approval_policy: ApprovalPolicy::Granular,
        approval_code: code.map(|s| s.into()),
        approver: Some("owner".into()),
    }
}

/// Owner approves exactly this request (bound by the SHA-256 action hash).
fn approve(e: &Env, req: &ToolExecRequest, code: &str) {
    let exp = (Utc::now() + ChronoDuration::minutes(10)).to_rfc3339();
    e.db.create_bound_approval(&req.session_id, "test", Some(&approval_action_hash(req, &e.ws)), "medium", code, &exp)
        .unwrap();
}

fn assert_no_trace(e: &Env, what: &str) {
    assert!(e.db.list_approvals().unwrap().is_empty(), "approval row: {what}");
    assert!(e.db.list_audit_log().unwrap().is_empty(), "audit row: {what}");
    assert!(e.db.list_journal().unwrap().is_empty(), "journal row: {what}");
    assert_eq!(std::fs::read_dir(&e.ws).unwrap().count(), 0, "file created: {what}");
}

fn make_dir_link(link: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/D", "/C", "mklink", "/J", &link.to_string_lossy(), &target.to_string_lossy()])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
}

#[test]
fn all_alias_forms_share_one_approval_hash() {
    let e = env();
    let forms = [
        ("write", json!({"path": "a b.txt", "content": "hi\nthere"})),
        ("file_write", json!({"file_path": "a b.txt", "content": "hi\nthere"})),
        ("Write", json!({"content": "hi\nthere", "file_path": "a b.txt"})),
        ("write_file", json!({"path": "a b.txt", "content": "hi\nthere"})),
    ];
    let hashes: Vec<String> = forms
        .iter()
        .map(|(t, a)| approval_action_hash(&req_from(t, a.clone(), "s", None), &e.ws))
        .collect();
    assert!(hashes.windows(2).all(|w| w[0] == w[1]), "{hashes:?}");
    let edit = [
        ("edit", json!({"path": "f", "old_string": "a", "new_string": "b"})),
        ("Edit", json!({"file_path": "f", "old_str": "a", "new_str": "b", "replace_all": false})),
    ];
    let h: Vec<String> = edit.iter().map(|(t, a)| approval_action_hash(&req_from(t, a.clone(), "s", None), &e.ws)).collect();
    assert_eq!(h[0], h[1]);
    // A different value is a different action.
    let other = approval_action_hash(&req_from("write", json!({"path": "a b.txt", "content": "hi"}), "s", None), &e.ws);
    assert_ne!(hashes[0], other);
}

#[tokio::test]
async fn approval_for_one_form_redeems_from_an_alias_form() {
    let e = env();
    let canonical = req_from("write", json!({"path": "dir/a b.txt", "content": "x y\nz"}), "s1", None);
    approve(&e, &canonical, "CODE1");
    let mut b = body("file_write", json!({"file_path": "dir/a b.txt", "content": "x y\nz"}), "s1", "workspace_write");
    b["approval_code"] = json!("CODE1");
    let (code, v) = call(&e, &b).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(v["status"], "executed", "{v}");
    assert_eq!(v["canonical"]["tool"], "write");
    assert_eq!(v["canonical"]["alias_rewrites"], 2);
    assert_eq!(std::fs::read_to_string(e.ws.join("dir").join("a b.txt")).unwrap(), "x y\nz");
}

/// Every rejection is structured, echoes no value, and leaves no approval,
/// audit or GateLog row and no file.
#[tokio::test]
async fn every_rejection_leaves_no_trace_and_echoes_no_value() {
    let ctx = r#""session_id":"s","actor":"agent","source_trust":"user","sandbox_mode":"workspace_write","approval_policy":"granular""#;
    let s = SECRET;
    let call_bodies: Vec<(&str, String)> = vec![
        ("unknown_tool", format!(r#"{{"tool":"rm_rf","args":{{"command":"{s}"}},{ctx}}}"#)),
        ("unknown_tool", format!(r#"{{"tool":"BASH","args":{{"command":"mkdir {s}"}},{ctx}}}"#)),
        ("unknown_field", format!(r#"{{"tool":"write","args":{{"path":"a","content":"{s}","mode":"{s}"}},{ctx}}}"#)),
        ("conflicting_fields", format!(r#"{{"tool":"write","args":{{"path":"a","file_path":"{s}","content":"x"}},{ctx}}}"#)),
        ("duplicate_key", format!(r#"{{"tool":"write","args":{{"path":"a","path":"{s}","content":"x"}},{ctx}}}"#)),
        ("duplicate_key", format!(r#"{{"tool":"read","tool":"write","args":{{"path":"{s}","content":"x"}},{ctx}}}"#)),
        ("wrong_type", format!(r#"{{"tool":"write","args":{{"path":"a","content":["{s}"]}},{ctx}}}"#)),
        ("invalid_path", format!(r#"{{"tool":"write","args":{{"path":"a\n{s}","content":"x"}},{ctx}}}"#)),
        ("invalid_value", format!(r#"{{"tool":"write","args":{{"path":"a\u0000{s}","content":"x"}},{ctx}}}"#)),
        ("missing_field", format!(r#"{{"tool":"write","args":{{"path":"{s}"}},{ctx}}}"#)),
        ("repaired_payload_refused", format!(r#"{{"tool":"write","args":"{{\"path\":\"a\",\"content\":\"{s}\",}}",{ctx}}}"#)),
        ("repaired_payload_refused", format!(r#"{{"tool":"bash","args":"```json\n{{\"command\":\"mkdir {s}\"}}\n```",{ctx}}}"#)),
        ("malformed_json", format!(r#"{{"tool":"write","args":"{{'path':'a','content':'{s}'}}",{ctx}}}"#)),
        ("malformed_json", format!(r#"{{"tool":"write","args":"{{\"path\":\"a\",\"content\":\"{s}",{ctx}}}"#)),
        ("duplicate_key", format!(r#"{{"tool":"write","args":"{{\"path\":\"a\",\"path\":\"b\",\"content\":\"{s}\"}}",{ctx}}}"#)),
        ("malformed_request", format!(r#"{{"tool":"write","args":{{"path":"a","content":"x"}},"extra":"{s}",{ctx}}}"#)),
        ("malformed_request", format!(r#"{{"tool":"write","args":{{"path":"a","content":"x"}},"session_id":"s","actor":"a","source_trust":"user","sandbox_mode":"{s}","approval_policy":"granular"}}"#)),
        ("malformed_json", format!(r#"{{"tool":"write","args":{{"path":"a","content":"{s}"}},{ctx}"#)),
    ];
    for (want, raw) in &call_bodies {
        let e = env();
        let (code, v) = tool_call(&e.db, &e.ws, &hdr(), raw.as_bytes()).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{want}: {v}");
        assert_eq!(v["code"], *want, "{raw}\n{v}");
        assert_eq!(v["status"], "invalid_args");
        assert_eq!(v["executed"], false);
        assert!(!v.to_string().contains("SECRETVALUE"), "value echoed: {v}");
        assert_no_trace(&e, want);
    }

    let exec_bodies: Vec<(&str, String)> = vec![
        // Unknown tool with a legacy command used to run as shell.
        ("unknown_tool", format!(r#"{{"tool_name":"evil","command":"mkdir {s}",{ctx}}}"#)),
        ("unknown_tool", format!(r#"{{"tool_name":"evil","command":"echo hi",{ctx}}}"#)),
        ("args_required", format!(r#"{{"tool_name":"bash","command":"mkdir {s}",{ctx}}}"#)),
        ("ambiguous_request", format!(r#"{{"tool_name":"shell_exec","command":"mkdir x","args":{{"command":"mkdir {s}"}},{ctx}}}"#)),
        ("missing_field", format!(r#"{{"tool_name":"shell_exec",{ctx}}}"#)),
        ("unknown_field", format!(r#"{{"tool_name":"write","args":{{"path":"a","content":"x","{s}":1}},{ctx}}}"#)),
        ("duplicate_key", format!(r#"{{"tool_name":"shell_exec","command":"echo hi","command":"mkdir {s}",{ctx}}}"#)),
    ];
    for (want, raw) in &exec_bodies {
        let e = env();
        let (code, v) = super::sandbox_exec(&e.db, &e.ws, &hdr(), raw.as_bytes()).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{want}: {v}");
        assert_eq!(v["code"], *want, "{raw}\n{v}");
        assert_eq!(v["executed"], false);
        assert!(!v.to_string().contains("SECRETVALUE"), "value echoed: {v}");
        assert_no_trace(&e, want);
    }

    // No JSON content type: refused before parsing.
    let e = env();
    let (code, v) = tool_call(&e.db, &e.ws, &HeaderMap::new(), call_bodies[0].1.as_bytes()).await;
    assert_eq!(code, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(v["code"], "unsupported_media_type");
    assert_no_trace(&e, "content type");
}

/// Defense in depth: the executor itself refuses unknown tool names, even
/// a "safe" read-only command in ReadOnly mode that used to run unapproved.
#[tokio::test]
async fn executor_never_runs_unknown_tool_as_shell() {
    let e = env();
    for (tool, cmd, mode) in [
        ("evil", "mkdir pwned", SandboxMode::WorkspaceWrite),
        ("anything", "echo hi", SandboxMode::ReadOnly),
        ("", "ls", SandboxMode::ReadOnly),
        ("Shell_exec", "echo hi", SandboxMode::ReadOnly),
    ] {
        let req = ToolExecRequest {
            session_id: "s".into(),
            actor: "agent".into(),
            tool_name: tool.into(),
            command: cmd.into(),
            source_trust: "user".into(),
            sandbox_mode: mode,
            approval_policy: ApprovalPolicy::OnRequest,
            approval_code: None,
            approver: None,
        };
        let r = execute_sandboxed_tool(&e.db, &e.ws, &req).await.unwrap();
        assert_eq!(r.status, "invalid_args", "{tool}: {}", r.reason);
        assert!(r.stdout.is_empty());
        assert_no_trace(&e, tool);
    }
}

/// GateLog rows and pending approvals written by legacy `{tool_name,
/// command}` requests still match after this change (bytes unchanged), and
/// the canonical form of the same action maps onto the same key.
#[tokio::test]
async fn legacy_journal_rows_and_approvals_still_match() {
    let e = env();
    let legacy = ToolExecRequest {
        session_id: "s".into(),
        actor: "agent".into(),
        tool_name: "file_write".into(),
        command: "out.txt\npayload".into(),
        source_trust: "user".into(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        approval_policy: ApprovalPolicy::Granular,
        approval_code: Some("LEG1".into()),
        approver: Some("owner".into()),
    };
    approve(&e, &legacy, "LEG1");
    let step = EffectStep { run_id: "run-legacy", step_index: 0 };
    let first = execute_sandboxed_tool_at(&e.db, &e.ws, &legacy, Some(step)).await.unwrap();
    assert_eq!(first.status, "executed", "{}", first.reason);
    std::fs::write(e.ws.join("out.txt"), "changed later").unwrap();

    // Canonical form of the same action replays the legacy row.
    let canon = req_from("write", json!({"path": "out.txt", "content": "payload"}), "s", None);
    assert_eq!(canon.command, legacy.command);
    let replay = execute_sandboxed_tool_at(&e.db, &e.ws, &canon, Some(step)).await.unwrap();
    assert!(replay.reason.starts_with("Replayed"), "{}", replay.reason);
    assert_eq!(std::fs::read_to_string(e.ws.join("out.txt")).unwrap(), "changed later");

    // A legacy pending approval created through HTTP is redeemed by the same legacy bytes.
    let ctx = json!({"session_id":"s2","actor":"agent","source_trust":"user","sandbox_mode":"workspace_write","approval_policy":"granular"});
    let mut b = ctx.clone();
    b["tool_name"] = json!("shell_exec");
    b["command"] = json!("echo legacy");
    let legacy_req = ToolExecRequest {
        session_id: "s2".into(),
        actor: "agent".into(),
        tool_name: "shell_exec".into(),
        command: "echo legacy".into(),
        source_trust: "user".into(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        approval_policy: ApprovalPolicy::Granular,
        approval_code: None,
        approver: None,
    };
    let canon_bash = req_from("bash", json!({"cmd": "echo legacy"}), "s2", None);
    assert_eq!(approval_action_hash(&legacy_req, &e.ws), approval_action_hash(&canon_bash, &e.ws));
    b["approval_policy"] = json!("untrusted");
    let (_, pending) = super::sandbox_exec(&e.db, &e.ws, &hdr(), b.to_string().as_bytes()).await;
    assert_eq!(pending["status"], "approval_required", "{pending}");
}

#[tokio::test]
async fn confinement_escapes_are_blocked_for_every_tool() {
    let e = env();
    let abs_outside = e.outside.join("secret.txt").to_string_lossy().to_string();
    let linked = make_dir_link(&e.ws.join("link"), &e.outside);
    let mut reads = vec!["../outside/secret.txt".to_string(), abs_outside.clone()];
    if linked {
        reads.push("link/secret.txt".into());
    }
    for p in &reads {
        let (_, v) = call(&e, &body("read", json!({"path": p}), "s", "read_only")).await;
        assert_eq!(v["status"], "blocked_confinement", "read {p}: {v}");
        assert!(!v.to_string().contains("OUTSIDE needle"));
    }
    // Writes and edits (approved, so only confinement can stop them).
    let mut writes = vec!["../outside/w.txt".to_string(), e.outside.join("w.txt").to_string_lossy().to_string()];
    if linked {
        writes.push("link/w.txt".into());
        // Several missing directories behind a link used to skip the check.
        writes.push("link/new/deep/w.txt".into());
    }
    for (i, p) in writes.iter().enumerate() {
        let code = format!("W{i}");
        let r = req_from("write", json!({"path": p, "content": "x"}), "s", None);
        approve(&e, &r, &code);
        let mut b = body("write", json!({"path": p, "content": "x"}), "s", "workspace_write");
        b["approval_code"] = json!(code);
        let (_, v) = call(&e, &b).await;
        assert_eq!(v["status"], "blocked_confinement", "write {p}: {v}");
    }
    for (i, p) in reads.iter().enumerate() {
        let code = format!("E{i}");
        let args = json!({"path": p, "old_string": "needle", "new_string": "pwned"});
        approve(&e, &req_from("edit", args.clone(), "s", None), &code);
        let mut b = body("edit", args, "s", "workspace_write");
        b["approval_code"] = json!(code);
        let (_, v) = call(&e, &b).await;
        assert_eq!(v["status"], "blocked_confinement", "edit {p}: {v}");
    }
    for root in ["..", "../outside", abs_outside.trim_end_matches("secret.txt")] {
        let (_, v) = call(&e, &body("search", json!({"query": "needle", "root": root}), "s", "read_only")).await;
        assert_eq!(v["status"], "blocked_confinement", "search {root}: {v}");
    }
    // Searching the workspace itself does not follow the link out.
    std::fs::write(e.ws.join("in.txt"), "inside needle").unwrap();
    let (_, v) = call(&e, &body("search", json!({"query": "needle"}), "s", "read_only")).await;
    assert_eq!(v["status"], "executed", "{v}");
    let out: Value = serde_json::from_str(v["stdout"].as_str().unwrap()).unwrap();
    assert_eq!(out["matches"].as_array().unwrap().len(), 1, "{out}");
    assert!(!v.to_string().contains("OUTSIDE"));

    // Nothing outside changed or appeared.
    assert_eq!(std::fs::read_to_string(e.outside.join("secret.txt")).unwrap(), "OUTSIDE needle");
    assert!(!e.outside.join("w.txt").exists());
    assert!(!e.outside.join("new").exists());
    assert!(linked || cfg!(not(any(windows, unix))), "could not create a test link");
}

#[tokio::test]
async fn edit_requires_approval_and_needs_a_unique_match() {
    let e = env();
    std::fs::write(e.ws.join("f.txt"), "alpha beta beta").unwrap();
    let args = json!({"path": "f.txt", "old_string": "alpha", "new_string": "ALPHA"});
    let (_, v) = call(&e, &body("edit", args.clone(), "s", "workspace_write")).await;
    assert_eq!(v["status"], "approval_required", "{v}");
    assert_eq!(std::fs::read_to_string(e.ws.join("f.txt")).unwrap(), "alpha beta beta");
    // ReadOnly blocks edits outright.
    let (_, v) = call(&e, &body("edit", args.clone(), "s", "read_only")).await;
    assert_eq!(v["status"], "blocked_policy", "{v}");

    approve(&e, &req_from("edit", args.clone(), "s", None), "ED1");
    let mut b = body("edit", args, "s", "workspace_write");
    b["approval_code"] = json!("ED1");
    let (_, v) = call(&e, &b).await;
    assert_eq!(v["status"], "executed", "{v}");
    assert_eq!(std::fs::read_to_string(e.ws.join("f.txt")).unwrap(), "ALPHA beta beta");

    let amb = json!({"path": "f.txt", "old_string": "beta", "new_string": "x"});
    approve(&e, &req_from("edit", amb.clone(), "s", None), "ED2");
    let mut b = body("edit", amb, "s", "workspace_write");
    b["approval_code"] = json!("ED2");
    let (_, v) = call(&e, &b).await;
    assert_eq!(v["status"], "error", "{v}");
    assert_eq!(std::fs::read_to_string(e.ws.join("f.txt")).unwrap(), "ALPHA beta beta");
    // The audit log has the path and sizes, never the strings.
    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    assert!(audit.contains("f.txt"));
    assert!(!audit.contains("ALPHA"), "{audit}");
}

#[tokio::test]
async fn repaired_payload_runs_only_for_read_only_tools() {
    let e = env();
    std::fs::write(e.ws.join("a.txt"), "hello").unwrap();
    let (_, v) = call(&e, &body("read", json!("{\"path\": \"a.txt\",}"), "s", "read_only")).await;
    assert_eq!(v["status"], "executed", "{v}");
    assert_eq!(v["stdout"], "hello");
    assert_eq!(v["canonical"]["repairs"], json!(["removed_trailing_comma"]));
    let (_, v) = call(&e, &body("write", json!("{\"path\": \"b.txt\", \"content\": \"x\",}"), "s", "workspace_write")).await;
    assert_eq!(v["code"], "repaired_payload_refused", "{v}");
    assert!(!e.ws.join("b.txt").exists());
    // Well-formed string args are not a repair.
    let (_, v) = call(&e, &body("read", json!("{\"path\": \"a.txt\"}"), "s", "read_only")).await;
    assert_eq!(v["canonical"]["repairs"], json!([]));
}

#[tokio::test]
async fn diagnostics_is_canonical_but_never_runs() {
    let e = env();
    std::fs::write(e.ws.join("Cargo.toml"), "[package]\nname='x'\nversion='0.0.0'\n").unwrap();
    let (code, v) = call(&e, &body("diagnostics", json!({}), "s", "workspace_write")).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(v["status"], "blocked_policy");
    assert_eq!(v["executed"], false);
    assert!(e.db.list_approvals().unwrap().is_empty());
    assert!(e.db.list_journal().unwrap().is_empty());
}

#[tokio::test]
async fn metrics_count_aliases_rejections_repairs_and_recovery_without_values() {
    let e = env();
    std::fs::write(e.ws.join("a.txt"), "hello").unwrap();
    let _ = call(&e, &body("read", json!({"path": "a.txt", "offset": SECRET}), "m1", "read_only")).await;
    let _ = call(&e, &body("read_file", json!({"file_path": "a.txt"}), "m1", "read_only")).await;
    let _ = call(&e, &body("read", json!("{\"path\":\"a.txt\",}"), "m2", "read_only")).await;
    let _ = call(&e, &body(SECRET, json!({}), "m1", "read_only")).await;
    let _ = call(&e, &body("write", json!("{\"path\":\"a.txt\",\"content\":\"x\",}"), "m1", "workspace_write")).await;
    let m = metrics_report(&e.db);
    let r = &m["tools"]["read"];
    assert_eq!(r["calls"], 3, "{m}");
    assert_eq!(r["accepted"], 2);
    assert_eq!(r["alias_rewrites"], 2);
    assert_eq!(r["rejections"]["unknown_field"], 1);
    assert_eq!(r["repairs"], 1);
    assert_eq!(r["recoveries"], 1);
    assert_eq!(m["tools"]["unknown"]["rejections"]["unknown_tool"], 1);
    assert_eq!(m["tools"]["write"]["repairs_refused"], 1);
    let persisted = serde_json::to_string(&e.db.get_setting(metrics::SETTINGS_KEY).unwrap()).unwrap();
    for s in [m.to_string(), persisted] {
        assert!(!s.contains("SECRETVALUE") && !s.contains("a.txt") && !s.contains("m1"), "{s}");
    }
}

/// A line that is only a key must be redacted in search results, in the
/// response and in GateLog, for canonical search and Code Mode search.
#[tokio::test]
async fn search_redacts_each_matching_line_before_serializing() {
    let e = env();
    let ant = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCdEf";
    let ghp = "ghp_AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
    let canary = crate::egress::WORKSPACE_CANARY_TOKEN;
    std::fs::write(e.ws.join("keys.txt"), format!("needle {ant}\nneedle {ghp}\nneedle {canary}\n")).unwrap();
    // A word beside the keys is found; a word that only the keys hold is not.
    // The mark of the last line holds "CANARY", so that word is shown text.
    let queries = [("needle", true), ("AbCdEfGhIjKlMnOp", false), ("ant-api03", false), ("ghp_", false), ("CANARY", true)];
    let hidden = |s: &str| !s.contains("QrStUvWxYz0123456789") && !s.contains(canary);
    for (n, (q, found)) in queries.into_iter().enumerate() {
        let (_, v) = call(&e, &body("search", json!({"query": q}), "s", "read_only")).await;
        assert!(v["status"] == "executed", "query {n}: not executed");
        assert!(hidden(&v.to_string()), "query {n}: not marked");
        // Still well-formed JSON, the match present with only its text redacted.
        let out: Value = serde_json::from_str(v["stdout"].as_str().unwrap()).unwrap();
        assert!(out["matches"].as_array().unwrap().is_empty() != found, "query {n}: matches");
    }
    let journal = serde_json::to_string(&e.db.list_journal().unwrap()).unwrap();
    assert!(hidden(&journal), "the journal is not marked");

    for (n, (q, found)) in queries.into_iter().enumerate() {
        let (_, v) = code_mode_call(&e, json!({"ops": [{"op": "search", "query": q}]}), None);
        assert!(v["results"][0]["data"]["matches"].as_array().unwrap().is_empty() != found, "query {n}: code mode matches");
        assert!(hidden(&v.to_string()), "query {n}: code mode not marked");
    }
}

// ---------- /tools/code-mode confinement ----------

fn code_mode_call(e: &Env, v: Value, thread_mode: Option<PermissionMode>) -> Reply {
    code_mode(&e.ws, &hdr(), v.to_string().as_bytes(), move |tid| {
        tid.and(thread_mode).unwrap_or_default()
    })
}

#[test]
fn code_mode_paths_are_confined_and_links_not_followed() {
    let e = env();
    let linked = make_dir_link(&e.ws.join("link"), &e.outside);
    let outside_file = e.outside.join("secret.txt").to_string_lossy().to_string();
    let mut paths = vec!["../outside/secret.txt".to_string(), outside_file.clone()];
    if linked {
        paths.push("link/secret.txt".into());
    }
    for p in &paths {
        let (_, v) = code_mode_call(
            &e,
            json!({"ops": [
                {"op": "read_lines", "path": p},
                {"op": "edit_hashline", "path": p, "edits": [{"start_line": 1, "start_hash": "zz", "replacement": "pwned"}]},
                {"op": "search", "query": "needle", "root": p.trim_end_matches("secret.txt")}
            ], "permission_mode": "full_access", "thread_id": "t"}),
            Some(PermissionMode::FullAccess),
        );
        assert_eq!(v["ok"], false, "{v}");
        for r in v["results"].as_array().unwrap() {
            assert!(r["summary"].as_str().unwrap().contains("blocked"), "{p}: {r}");
        }
        assert!(!v.to_string().contains("OUTSIDE needle"), "{v}");
    }
    let (_, v) = code_mode_call(&e, json!({"ops": [{"op": "search", "query": "needle"}]}), None);
    assert_eq!(v["results"][0]["data"]["matches"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "OUTSIDE needle");
    assert!(linked, "could not create a test link");
}

#[test]
fn code_mode_permission_mode_cannot_widen() {
    let e = env();
    std::fs::write(e.ws.join("f.txt"), "one\n").unwrap();
    let edit = |mode: &str, thread: Option<&str>| {
        let h = crate::harness_engine::line_hash("one");
        let mut v = json!({"ops": [{"op": "edit_hashline", "path": "f.txt",
            "edits": [{"start_line": 1, "start_hash": h, "replacement": "two"}]}], "permission_mode": mode});
        if let Some(t) = thread {
            v["thread_id"] = json!(t);
        }
        v
    };
    // No owner-set thread mode: baseline Supervised, client full_access ignored.
    let (_, v) = code_mode_call(&e, edit("full_access", None), Some(PermissionMode::FullAccess));
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(std::fs::read_to_string(e.ws.join("f.txt")).unwrap(), "one\n");
    // Owner set auto_accept_edits; the client may narrow it but not widen it.
    let (_, v) = code_mode_call(&e, edit("supervised", Some("t")), Some(PermissionMode::AutoAcceptEdits));
    assert_eq!(v["ok"], false, "{v}");
    let (_, v) = code_mode_call(&e, edit("full_access", Some("t")), Some(PermissionMode::AutoAcceptEdits));
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(std::fs::read_to_string(e.ws.join("f.txt")).unwrap(), "two\n");
    use crate::durable::effective_code_mode_permission as eff;
    assert_eq!(eff(PermissionMode::Supervised, Some(PermissionMode::FullAccess)), PermissionMode::Supervised);
    assert_eq!(eff(PermissionMode::Supervised, None), PermissionMode::Supervised);
    assert_eq!(eff(PermissionMode::Auto, Some(PermissionMode::Supervised)), PermissionMode::Supervised);
}

#[test]
fn code_mode_rejects_unknown_fields_and_never_runs_diagnostics() {
    let e = env();
    let (code, v) = code_mode_call(&e, json!({"ops": [{"op": "read_lines", "path": "f.txt", "pth": "x"}]}), None);
    assert_eq!((code, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("malformed_request")), "{v}");
    let (_, v) = code_mode_call(
        &e,
        json!({"ops": [{"op": "edit_hashline", "path": "f.txt", "edits": [{"start_line": 1, "start_hash": "aa", "replacement": "x", "extra": 1}]}]}),
        None,
    );
    assert_eq!(v["code"], "unknown_field", "{v}");
    let (_, v) = code_mode_call(&e, json!({"ops": [], "permision_mode": "auto"}), None);
    assert_eq!(v["code"], "malformed_request", "{v}");
    let (code, v) = code_mode(&e.ws, &hdr(), br#"{"ops":[],"ops":[]}"#, |_| PermissionMode::Supervised);
    assert_eq!((code, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("duplicate_key")));

    std::fs::write(e.ws.join("Cargo.toml"), "[package]\nname='x'\nversion='0.0.0'\n").unwrap();
    let (_, v) = code_mode_call(&e, json!({"ops": [{"op": "diagnostics"}]}), None);
    assert_eq!(v["results"][0]["data"]["executed"], false, "{v}");
    assert!(!e.ws.join("target").exists());
}
