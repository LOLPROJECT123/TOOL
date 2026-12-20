//! Canonical tool-call layer at the HTTP/dispatch boundary (#63).
//!
//! Models cannot call tools on their own yet (there is no model tool loop in
//! the gateway). This layer sits where tool calls enter today, `/api/tools/call`
//! and `/api/sandbox/exec`, so a future tool loop gets the same checks:
//! one canonical schema, explicit aliases, strict argument validation and
//! value-free structured errors, all before any approval hash, audit row,
//! approval or GateLog row is created.

pub mod canonical;
pub mod json;
pub mod metrics;

use crate::db::Database;
#[cfg(test)]
use crate::sandbox::execute_sandboxed_tool;
use crate::sandbox::{execute_sandboxed_tool_granted, ApprovalPolicy, SandboxMode, ToolExecRequest};
use axum::http::{header, HeaderMap, StatusCode};
use canonical::{canonicalize, resolve_tool, to_exec, CanonicalCall, CanonicalTool, InvalidArgs};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;

/// Tool names `/api/sandbox/exec` still accepts with a raw `command` string.
/// Their bytes are passed through unchanged so pending approvals and GateLog
/// rows created before this change keep matching.
pub const LEGACY_COMMAND_TOOLS: &[&str] = &["shell_exec", "file_read", "file_write", "network_fetch"];

pub type Reply = (StatusCode, Value);

fn invalid(e: InvalidArgs) -> Reply {
    (StatusCode::BAD_REQUEST, serde_json::to_value(e).unwrap_or(Value::Null))
}

/// Keep the JSON-only rule the old `Json` extractor enforced: a cross-site
/// form post cannot send `application/json` without a CORS preflight.
pub fn require_json(headers: &HeaderMap) -> Result<(), Reply> {
    let ok = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json"))
        .unwrap_or(false);
    if ok {
        Ok(())
    } else {
        Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            serde_json::to_value(InvalidArgs::new(
                "unsupported_media_type",
                "Send the request as JSON (Content-Type: application/json). Nothing was run.",
            ))
            .unwrap_or(Value::Null),
        ))
    }
}

/// Parse a request body strictly (duplicate keys rejected at every depth).
pub fn parse_body(body: &[u8]) -> Result<Value, Reply> {
    let text = std::str::from_utf8(body).map_err(|_| {
        invalid(InvalidArgs::new("malformed_json", "The request body is not UTF-8 text. Nothing was run."))
    })?;
    json::parse_strict(text).map_err(|e| invalid(e.to_invalid("request body")))
}

fn metric_name(tool_name: &str) -> &'static str {
    resolve_tool(tool_name).map(|(t, _)| t.name()).unwrap_or("unknown")
}

/// Canonicalize `(tool_name, args)` and record metrics. `args` is an object,
/// or a string holding JSON (the OpenAI-style `arguments` form), which may
/// get lossless repairs. Side-effecting tools refuse repaired payloads.
pub fn canonical_call(
    db: &Database,
    session_id: &str,
    tool_name: &str,
    args: &Value,
) -> Result<(CanonicalCall, Vec<&'static str>), InvalidArgs> {
    let mname = metric_name(tool_name);
    let reject = |e: InvalidArgs, repairs: usize, refused: bool| {
        metrics::record(db, session_id, mname, metrics::Outcome::Rejected { code: e.code, repairs, repair_refused: refused });
        e
    };
    let (value, repairs) = match args {
        Value::String(text) => match json::parse_args_text(text) {
            Ok(p) => (p.value, p.repairs),
            Err(e) => return Err(reject(e.tool(tool_name), 0, false)),
        },
        other => (other.clone(), Vec::new()),
    };
    let call = canonicalize(tool_name, &value).map_err(|e| reject(e, repairs.len(), false))?;
    if !repairs.is_empty() && call.tool.side_effecting() {
        let e = InvalidArgs::new(
            "repaired_payload_refused",
            format!(
                "The arguments were not valid JSON and needed repair ({}). '{}' changes files or runs programs, so it only runs from well-formed JSON. Resend the arguments as valid JSON. Nothing was run.",
                repairs.join(", "),
                call.tool.name()
            ),
        )
        .tool(call.tool.name())
        .expected("valid JSON");
        return Err(reject(e, repairs.len(), true));
    }
    metrics::record(
        db,
        session_id,
        call.tool.name(),
        metrics::Outcome::Accepted { alias_rewrites: call.alias_rewrites, repairs: repairs.len() },
    );
    Ok((call, repairs))
}

/// Shared sandbox fields of both endpoints.
#[derive(Debug, Clone, Deserialize)]
struct ExecContext {
    session_id: String,
    actor: String,
    source_trust: String,
    sandbox_mode: SandboxMode,
    approval_policy: ApprovalPolicy,
    approval_code: Option<String>,
    approver: Option<String>,
    /// Public id of an approval the owner already approved (agents use
    /// this; they never see approval codes).
    #[serde(default)]
    approval_id: Option<String>,
}

fn envelope_error(fields: &str) -> Reply {
    invalid(
        InvalidArgs::new(
            "malformed_request",
            format!("The request is missing a field or has one of the wrong type. Expected fields: {}. Nothing was run.", fields),
        )
        .expected(fields.to_string()),
    )
}

async fn run_canonical(
    db: &Database,
    ws: &Path,
    ctx: ExecContext,
    call: CanonicalCall,
    repairs: Vec<&'static str>,
) -> Reply {
    let canonical = json!({ "tool": call.tool.name(), "alias_rewrites": call.alias_rewrites, "repairs": repairs });
    let Some((tool_name, command)) = to_exec(&call) else {
        // Diagnostics: fail closed (see PR decision log).
        debug_assert_eq!(call.tool, CanonicalTool::Diagnostics);
        return (
            StatusCode::OK,
            json!({
                "status": "blocked_policy",
                "executed": false,
                "reason": "Diagnostics runs project build tooling (for example Rust build.rs scripts) outside the OS sandbox, so tool calls cannot start it yet. Nothing was run.",
                "canonical": canonical,
            }),
        );
    };
    let approval_id = ctx.approval_id;
    let req = ToolExecRequest {
        session_id: ctx.session_id,
        actor: ctx.actor,
        tool_name: tool_name.to_string(),
        command,
        source_trust: ctx.source_trust,
        sandbox_mode: ctx.sandbox_mode,
        approval_policy: ctx.approval_policy,
        approval_code: ctx.approval_code,
        approver: ctx.approver,
    };
    match execute_sandboxed_tool_granted(db, ws, &req, None, approval_id.as_deref()).await {
        Ok(res) => {
            let mut v = serde_json::to_value(res).unwrap_or(Value::Null);
            if let Some(o) = v.as_object_mut() {
                o.insert("canonical".into(), canonical);
            }
            (StatusCode::OK, v)
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": e.to_string() })),
    }
}

/// `POST /api/tools/call` `{tool, args, session_id, actor, source_trust,
/// sandbox_mode, approval_policy, approval_code?, approver?}`.
pub async fn tool_call(db: &Database, ws: &Path, headers: &HeaderMap, body: &[u8]) -> Reply {
    if let Err(r) = require_json(headers) {
        return r;
    }
    let v = match parse_body(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    const FIELDS: &str = "tool, args, session_id, actor, source_trust, sandbox_mode, approval_policy, approval_code (optional), approver (optional), approval_id (optional)";
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        tool: String,
        args: Value,
        session_id: String,
        actor: String,
        source_trust: String,
        sandbox_mode: SandboxMode,
        approval_policy: ApprovalPolicy,
        approval_code: Option<String>,
        approver: Option<String>,
        approval_id: Option<String>,
    }
    let env: Envelope = match serde_json::from_value(v) {
        Ok(e) => e,
        Err(_) => return envelope_error(FIELDS),
    };
    let (call, repairs) = match canonical_call(db, &env.session_id, &env.tool, &env.args) {
        Ok(x) => x,
        Err(e) => return invalid(e),
    };
    let ctx = ExecContext {
        session_id: env.session_id,
        actor: env.actor,
        source_trust: env.source_trust,
        sandbox_mode: env.sandbox_mode,
        approval_policy: env.approval_policy,
        approval_code: env.approval_code,
        approver: env.approver,
        approval_id: env.approval_id,
    };
    run_canonical(db, ws, ctx, call, repairs).await
}

/// `POST /api/sandbox/exec`. Legacy `{tool_name, command}` requests keep
/// working byte-for-byte for the four legacy tools; `{tool_name, args}` goes
/// through the canonical layer. Unknown tools never fall through to the shell.
pub async fn sandbox_exec(db: &Database, ws: &Path, headers: &HeaderMap, body: &[u8]) -> Reply {
    if let Err(r) = require_json(headers) {
        return r;
    }
    let v = match parse_body(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    const FIELDS: &str = "session_id, actor, tool_name, command or args, source_trust, sandbox_mode, approval_policy";
    #[derive(Deserialize)]
    struct Envelope {
        tool_name: String,
        command: Option<String>,
        args: Option<Value>,
        #[serde(flatten)]
        ctx: ExecContext,
    }
    let env: Envelope = match serde_json::from_value(v) {
        Ok(e) => e,
        Err(_) => return envelope_error(FIELDS),
    };
    match (env.command, env.args) {
        (Some(_), Some(_)) => {
            let e = InvalidArgs::new(
                "ambiguous_request",
                "Send either 'args' or the legacy 'command', not both. Nothing was run.",
            )
            .tool(&env.tool_name)
            .field("command");
            metrics::record(db, &env.ctx.session_id, metric_name(&env.tool_name), metrics::Outcome::Rejected {
                code: e.code,
                repairs: 0,
                repair_refused: false,
            });
            invalid(e)
        }
        (None, Some(args)) => match canonical_call(db, &env.ctx.session_id, &env.tool_name, &args) {
            Ok((call, repairs)) => run_canonical(db, ws, env.ctx, call, repairs).await,
            Err(e) => invalid(e),
        },
        (None, None) => invalid(
            InvalidArgs::new("missing_field", "Send 'args' (or the legacy 'command'). Nothing was run.")
                .tool(&env.tool_name)
                .field("args"),
        ),
        (Some(command), None) => {
            if !LEGACY_COMMAND_TOOLS.contains(&env.tool_name.as_str()) {
                let e = match resolve_tool(&env.tool_name) {
                    Ok((t, _)) => InvalidArgs::new(
                        "args_required",
                        format!("'{}' takes structured 'args', not a 'command' string. Nothing was run.", t.name()),
                    )
                    .tool(&env.tool_name)
                    .field("args"),
                    Err(e) => e,
                };
                metrics::record(db, &env.ctx.session_id, metric_name(&env.tool_name), metrics::Outcome::Rejected {
                    code: e.code,
                    repairs: 0,
                    repair_refused: false,
                });
                return invalid(e);
            }
            let c = env.ctx;
            let approval_id = c.approval_id;
            let req = ToolExecRequest {
                session_id: c.session_id,
                actor: c.actor,
                tool_name: env.tool_name,
                command,
                source_trust: c.source_trust,
                sandbox_mode: c.sandbox_mode,
                approval_policy: c.approval_policy,
                approval_code: c.approval_code,
                approver: c.approver,
            };
            match execute_sandboxed_tool_granted(db, ws, &req, None, approval_id.as_deref()).await {
                Ok(res) => (StatusCode::OK, serde_json::to_value(res).unwrap_or(Value::Null)),
                Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": e.to_string() })),
            }
        }
    }
}

const HASHLINE_EDIT_KEYS: &[&str] = &["start_line", "start_hash", "end_line", "end_hash", "replacement"];

/// `POST /api/tools/code-mode` `{ops, permission_mode?, thread_id?}`.
/// Strict body (duplicate and unknown keys rejected), paths confined to
/// `ws`, and `permission_mode` may only narrow `baseline(thread_id)`.
pub fn code_mode(
    ws: &Path,
    headers: &HeaderMap,
    body: &[u8],
    baseline: impl Fn(Option<&str>) -> crate::harness_engine::PermissionMode,
) -> Reply {
    if let Err(r) = require_json(headers) {
        return r;
    }
    let v = match parse_body(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    // HashlineEdit (owned by another open PR) does not deny unknown fields,
    // so check its keys here instead of silently ignoring extras.
    if let Some(ops) = v.get("ops").and_then(|o| o.as_array()) {
        for op in ops {
            for edit in op.get("edits").and_then(|e| e.as_array()).into_iter().flatten() {
                if let Some(obj) = edit.as_object() {
                    if let Some(k) = obj.keys().find(|k| !HASHLINE_EDIT_KEYS.contains(&k.as_str())) {
                        return invalid(
                            InvalidArgs::new(
                                "unknown_field",
                                format!("A hashline edit only takes: {}. Nothing was run.", HASHLINE_EDIT_KEYS.join(", ")),
                            )
                            .tool("edit_hashline")
                            .field(k),
                        );
                    }
                }
            }
        }
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        ops: Vec<crate::durable::CodeModeOp>,
        permission_mode: Option<crate::harness_engine::PermissionMode>,
        thread_id: Option<String>,
    }
    let env: Envelope = match serde_json::from_value(v) {
        Ok(e) => e,
        Err(_) => {
            return invalid(InvalidArgs::new(
                "malformed_request",
                "Code Mode takes {ops, permission_mode?, thread_id?}; each op needs 'op' (search, read_lines, edit_hashline, diagnostics) and only that op's fields, with the right types. Nothing was run.",
            ))
        }
    };
    let mode = crate::durable::effective_code_mode_permission(baseline(env.thread_id.as_deref()), env.permission_mode);
    let _ = std::fs::create_dir_all(ws);
    let res = crate::durable::execute_code_mode(ws, &env.ops, mode);
    (StatusCode::OK, serde_json::to_value(res).unwrap_or(Value::Null))
}

/// `GET /api/tools/metrics`.
pub fn metrics_report(db: &Database) -> Value {
    json!({
        "tools": metrics::load(db).tools,
        "known_tool_names": canonical::known_tool_names(),
        "note": "Counts only. Argument values, paths and commands are never recorded.",
    })
}

#[cfg(test)]
mod tests;
