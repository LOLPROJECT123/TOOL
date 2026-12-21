//! Attenuating delegation (#27) through the real router (auth middleware,
//! allowlist, production tool routes). The PR lists the mutation run for
//! each guard.

use super::*;

const DELEGATE: &str = "/api/principals/agents/delegate";

/// Owner issues an agent with extra fields (max_depth, max_calls, ttl).
async fn issue(e: &Env, agent_id: &str, caps: &[&str], mode: &str, extra: Value) -> (String, String) {
    let mut body = json!({ "agent_id": agent_id, "session_id": "s1", "caps": caps, "max_sandbox_mode": mode });
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    let (st, resp) = call(&e.app, "POST", "/api/principals/agents", Some(ROOT), Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{resp}");
    let v = j(&resp);
    (v["token"].as_str().unwrap().to_string(), v["principal"]["id"].as_str().unwrap().to_string())
}

async fn delegate(e: &Env, tok: &str, body: Value) -> (StatusCode, Value) {
    let (st, resp) = call(&e.app, "POST", DELEGATE, Some(tok), Some(body)).await;
    (st, j(&resp))
}

/// Delegate and expect success: (token, principal id, principal json).
async fn helper(e: &Env, tok: &str, body: Value) -> (String, String, Value) {
    let (st, v) = delegate(e, tok, body).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    (v["token"].as_str().unwrap().to_string(), v["principal"]["id"].as_str().unwrap().to_string(), v["principal"].clone())
}

fn principal_count(e: &Env) -> i64 {
    e.db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM principals", [], |r| r.get(0))?)).unwrap()
}

fn read_call(session: &str) -> Value {
    json!({"tool": "read", "args": {"path": "nothing.txt"}, "session_id": session, "actor": "x",
           "source_trust": "agent", "sandbox_mode": "read_only", "approval_policy": "granular"})
}

/// Guard: each widening is refused (403), never clamped, and nothing is
/// made. A helper never gains a device or memory permission its parent
/// lacks. A valid helper gets a server-made id in its parent's session.
#[tokio::test]
async fn every_widening_is_refused() {
    let e = env();
    let (tok, pid) = issue(&e, "lead", &["tools.call", "agents.delegate"], "workspace_write", json!({"max_depth": 2, "max_calls": 10, "ttl_minutes": 60})).await;
    let before = principal_count(&e);
    for (why, body) in [
        ("cap the parent lacks", json!({"caps": ["sandbox.exec"], "max_calls": 1})),
        ("device cap", json!({"caps": ["devices"], "max_calls": 1})),
        ("memory cap", json!({"caps": ["memory.propose"], "max_calls": 1})),
        ("egress cap", json!({"caps": ["egress.proxy"], "max_calls": 1})),
        ("wider mode", json!({"caps": ["tools.call"], "max_sandbox_mode": "container", "max_calls": 1})),
        ("outlives parent", json!({"caps": ["tools.call"], "ttl_minutes": 120, "max_calls": 1})),
        ("more calls than left", json!({"caps": ["tools.call"], "max_calls": 11})),
        ("no limit under a limited parent", json!({"caps": ["tools.call"]})),
    ] {
        let (st, v) = delegate(&e, &tok, body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{why}: {v}");
        assert!(v["error"].as_str().unwrap().contains("No helper was made"), "{why}: {v}");
    }
    assert_eq!(principal_count(&e), before, "a refused helper was stored");

    let (ctok, cid, p) = helper(&e, &tok, json!({"caps": ["tools.call"], "max_sandbox_mode": "read_only", "ttl_minutes": 30, "max_calls": 5})).await;
    assert!(p["agent_id"].as_str().unwrap().starts_with("sub:"), "{p}");
    assert_eq!(p["session_id"], "s1");
    assert_eq!(p["parent_id"], pid.as_str());
    assert_eq!(p["depth_left"], 1);
    assert_eq!(p["max_calls"], 5);
    assert_ne!(cid, pid);
    // The helper's token works and is confined to the parent's session.
    assert_eq!(call(&e.app, "GET", "/api/health", Some(&ctok), None).await.0, StatusCode::OK);
    let (st, _) = call(&e.app, "POST", "/api/tools/call", Some(&ctok), Some(read_call("s2"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    // Its cap list is what it asked for: no sandbox.exec.
    let mut bash = read_call("s1");
    bash["tool"] = json!("bash");
    bash["args"] = json!({"command": "echo hi"});
    let (st, _) = call(&e.app, "POST", "/api/sandbox/exec", Some(&ctok), Some(bash)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

/// Guard: delegating needs the `agents.delegate` capability (allowlist)
/// and depth left; each level has one less; a helper at depth 0 cannot
/// delegate, nor ask for agents.delegate.
#[tokio::test]
async fn delegation_needs_the_capability_and_depth() {
    let e = env();
    let (no_cap, _) = issue(&e, "plain", &["tools.call"], "read_only", json!({"max_depth": 2})).await;
    let (st, _) = delegate(&e, &no_cap, json!({"caps": []})).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "delegated without agents.delegate");

    let (depth0, _) = issue(&e, "flat", &["tools.call", "agents.delegate"], "read_only", json!({})).await;
    let (st, v) = delegate(&e, &depth0, json!({"caps": []})).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    assert!(v["error"].as_str().unwrap().contains("depth"), "{v}");

    let (root, _) = issue(&e, "deep", &["tools.call", "agents.delegate"], "read_only", json!({"max_depth": 2})).await;
    let (c1, _, p1) = helper(&e, &root, json!({"caps": ["tools.call", "agents.delegate"]})).await;
    assert_eq!(p1["depth_left"], 1);
    // Depth 0 left for a grandchild: it cannot hold agents.delegate.
    let (st, v) = delegate(&e, &c1, json!({"caps": ["agents.delegate"]})).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    let (c2, _, p2) = helper(&e, &c1, json!({"caps": ["tools.call"]})).await;
    assert_eq!(p2["depth_left"], 0);
    let (st, _) = delegate(&e, &c2, json!({"caps": []})).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "a depth-0 helper delegated");

    // Owner-side bounds: max_depth and max_calls out of range are refused.
    for extra in [json!({"max_depth": 4}), json!({"max_depth": -1}), json!({"max_calls": 0})] {
        let body = json!({"agent_id": "x", "session_id": "s1", "caps": [], "max_depth": extra.get("max_depth"), "max_calls": extra.get("max_calls")});
        let (st, resp) = call(&e.app, "POST", "/api/principals/agents", Some(ROOT), Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{extra}: {resp}");
    }
}

/// Guard: the body cannot name the helper's agent_id, session or parent
/// (unknown fields are refused), and owners cannot issue the `sub:` prefix.
#[tokio::test]
async fn identity_fields_in_the_body_are_refused() {
    let e = env();
    let (tok, pid) = issue(&e, "lead", &["tools.call", "agents.delegate"], "read_only", json!({"max_depth": 1})).await;
    let before = principal_count(&e);
    for body in [
        json!({"caps": [], "agent_id": "coder"}),
        json!({"caps": [], "parent_id": pid}),
        json!({"caps": [], "session_id": "s2"}),
        json!({"caps": [], "depth_left": 5}),
        json!({"caps": [], "used_calls": 0}),
    ] {
        let (st, v) = delegate(&e, &tok, body.clone()).await;
        assert!(st.is_client_error(), "{body}: {st} {v}");
    }
    assert_eq!(principal_count(&e), before);
    for id in ["sub:abc", "SUB:abc", "Sub:x"] {
        let (st, resp) = call(&e.app, "POST", "/api/principals/agents", Some(ROOT), Some(json!({"agent_id": id, "session_id": "s1"}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{id}: {resp}");
    }
    // The owner token cannot delegate (no parent agent).
    let (st, _) = delegate(&e, ROOT, json!({"caps": []})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

/// Guard: the ancestor walk. A revoked, expired or missing ancestor, a
/// cycle, or an ancestor in another session makes a grandchild's token
/// unknown (401), even when the grandchild's own row is still live.
/// Revoking a parent also marks its whole subtree revoked.
#[tokio::test]
async fn revoke_and_expiry_reach_grandchildren() {
    let e = env();
    let caps = &["tools.call", "agents.delegate"];
    let (root, _) = issue(&e, "lead", caps, "read_only", json!({"max_depth": 3})).await;
    let (c1, c1_id, _) = helper(&e, &root, json!({"caps": ["tools.call", "agents.delegate"]})).await;
    let (g1, g1_id, _) = helper(&e, &c1, json!({"caps": ["tools.call"]})).await;
    let ok = |t: &str| {
        let t = t.to_string();
        let app = e.app.clone();
        async move { call(&app, "GET", "/api/health", Some(&t), None).await.0 }
    };
    assert_eq!(ok(&g1).await, StatusCode::OK);

    // Revoke the child: child and grandchild are refused; the root is not.
    let (st, resp) = call(&e.app, "DELETE", &format!("/api/principals/{}", c1_id), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert_eq!(j(&resp)["helpers_revoked"], 1, "{resp}");
    assert_eq!(ok(&c1).await, StatusCode::UNAUTHORIZED);
    assert_eq!(ok(&g1).await, StatusCode::UNAUTHORIZED);
    assert_eq!(ok(&root).await, StatusCode::OK);
    let revoked: Option<i64> = e
        .db
        .with_conn(|c| Ok(c.query_row("SELECT revoked_at FROM principals WHERE id = ?1", params![g1_id], |r| r.get(0))?))
        .unwrap();
    assert!(revoked.is_some(), "revoke did not cascade to the grandchild row");

    // Expiry of an ancestor: the walk refuses without any cascade.
    let (c2, c2_id, _) = helper(&e, &root, json!({"caps": ["tools.call", "agents.delegate"]})).await;
    let (g2, g2_id, _) = helper(&e, &c2, json!({"caps": ["tools.call"]})).await;
    assert_eq!(ok(&g2).await, StatusCode::OK);
    let set = |sql: &str, id: &str| {
        e.db.with_conn(|c| {
            c.execute(sql, params![id])?;
            Ok(())
        })
        .unwrap()
    };
    set("UPDATE principals SET expires_at = 1 WHERE id = ?1", &c2_id);
    assert_eq!(ok(&g2).await, StatusCode::UNAUTHORIZED, "grandchild of an expired parent still works");
    set("UPDATE principals SET expires_at = 4102444800 WHERE id = ?1", &c2_id);
    assert_eq!(ok(&g2).await, StatusCode::OK);
    // Revoked without cascade (as an older build would leave it).
    set("UPDATE principals SET revoked_at = 1 WHERE id = ?1", &c2_id);
    assert_eq!(ok(&g2).await, StatusCode::UNAUTHORIZED);
    set("UPDATE principals SET revoked_at = NULL WHERE id = ?1", &c2_id);
    // Another session up the chain.
    set("UPDATE principals SET session_id = 's9' WHERE id = ?1", &c2_id);
    assert_eq!(ok(&g2).await, StatusCode::UNAUTHORIZED);
    set("UPDATE principals SET session_id = 's1' WHERE id = ?1", &c2_id);
    assert_eq!(ok(&g2).await, StatusCode::OK);
    // A cycle (corrupt rows): refused, and revoke still terminates.
    e.db.with_conn(|c| {
        c.execute("UPDATE principals SET parent_id = ?1 WHERE id = ?2", params![g2_id, c2_id])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(ok(&g2).await, StatusCode::UNAUTHORIZED);
    assert!(revoke(&e.db, &c2_id).unwrap());
    // Missing ancestor.
    let (c3, c3_id, _) = helper(&e, &root, json!({"caps": ["tools.call", "agents.delegate"]})).await;
    let (g3, _, _) = helper(&e, &c3, json!({"caps": ["tools.call"]})).await;
    set("DELETE FROM principals WHERE id = ?1", &c3_id);
    assert_eq!(ok(&g3).await, StatusCode::UNAUTHORIZED);
}

/// Guard: one budget for the whole tree. Two helpers, each allowed 5
/// calls, under a parent allowed 6: concurrently, exactly 6 calls get
/// through, and then the parent is out too (429, nothing run).
#[tokio::test]
async fn siblings_share_the_parent_budget() {
    let e = env();
    let (root, root_id) = issue(&e, "lead", &["tools.call", "agents.delegate"], "read_only", json!({"max_depth": 1, "max_calls": 6})).await;
    let (a, a_id, _) = helper(&e, &root, json!({"caps": ["tools.call"], "max_calls": 5})).await;
    let (b, _, _) = helper(&e, &root, json!({"caps": ["tools.call"], "max_calls": 5})).await;
    let mut tasks = Vec::new();
    for i in 0..10 {
        let app = e.app.clone();
        let tok = if i % 2 == 0 { a.clone() } else { b.clone() };
        tasks.push(tokio::spawn(async move { call(&app, "POST", "/api/tools/call", Some(&tok), Some(read_call("s1"))).await }));
    }
    let (mut through, mut refused) = (0, 0);
    for t in tasks {
        let (st, resp) = t.await.unwrap();
        if st == StatusCode::TOO_MANY_REQUESTS {
            assert!(resp.contains("Nothing was run"), "{resp}");
            refused += 1;
        } else {
            // Reached the handler (reading a missing file is not a 429).
            through += 1;
        }
    }
    assert_eq!((through, refused), (6, 4));
    let used = |id: &str| -> i64 {
        e.db.with_conn(|c| Ok(c.query_row("SELECT used_calls FROM principals WHERE id = ?1", params![id], |r| r.get(0))?)).unwrap()
    };
    assert_eq!(used(&root_id), 6);
    assert!(used(&a_id) <= 5);
    let (st, _) = call(&e.app, "POST", "/api/tools/call", Some(&root), Some(read_call("s1"))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "the parent's own budget is shared with its helpers");
    // A refused charge changed nothing.
    assert_eq!(used(&root_id), 6);
    // No helper can be made for calls that are not left.
    let (st, _) = delegate(&e, &root, json!({"caps": [], "max_calls": 1})).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

/// Guard: a database error while charging refuses the call (429) and runs
/// nothing; the sandbox route is metered as well as tool calls.
#[tokio::test]
async fn a_charge_that_cannot_be_written_runs_nothing() {
    let e = env();
    let ws = e.data_dir.join("workspace");
    let (tok, _) = issue(&e, "lead", ALL_CAPS, "workspace_write", json!({})).await;
    e.db.with_conn(|c| {
        c.execute_batch("CREATE TRIGGER no_charge BEFORE UPDATE OF used_calls ON principals BEGIN SELECT RAISE(ABORT, 'disk full'); END;")?;
        Ok(())
    })
    .unwrap();
    for route in ["/api/sandbox/exec", "/api/tools/call"] {
        let body = if route == "/api/sandbox/exec" {
            write_req("s1", "charged.txt")
        } else {
            json!({"tool": "write", "args": {"path": "charged.txt", "content": "x"}, "session_id": "s1", "actor": "x",
                   "source_trust": "agent", "sandbox_mode": "workspace_write", "approval_policy": "granular"})
        };
        let (st, resp) = call(&e.app, "POST", route, Some(&tok), Some(body)).await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{route}: {resp}");
    }
    assert!(!ws.join("charged.txt").exists());
    assert!(e.db.list_approvals().unwrap().is_empty(), "a refused call still asked for an approval");
    // Unmetered routes still work.
    assert_eq!(call(&e.app, "GET", "/api/health", Some(&tok), None).await.0, StatusCode::OK);
}

/// Guard: approvals stay bound to the requester. A helper cannot use its
/// parent's approval (by id), list or decide approvals, use phone routes,
/// or send a code; a used approval cannot be replayed.
#[tokio::test]
async fn a_helper_cannot_use_its_parents_approvals() {
    let e = env();
    let ws = e.data_dir.join("workspace");
    let caps = &["tools.call", "sandbox.exec", "agents.delegate"];
    let (parent, _) = issue(&e, "lead", caps, "workspace_write", json!({"max_depth": 1})).await;
    let (child, _, _) = helper(&e, &parent, json!({"caps": ["tools.call", "sandbox.exec"], "max_sandbox_mode": "workspace_write"})).await;
    let id = agent_request_approval(&e, &parent, write_req("s1", "p.txt")).await;
    owner_approve(&e, &id, json!({})).await;
    let mut retry = write_req("s1", "p.txt");
    retry["approval_id"] = json!(id);

    let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&child), Some(retry.clone())).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert_eq!(j(&resp)["status"], "approval_required", "helper used its parent's approval: {resp}");
    assert!(!ws.join("p.txt").exists());
    let row = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id.as_str()).unwrap();
    assert!(row["consumed_at"].is_null(), "{row}");

    let code = pending_code(&e.db, &id);
    for (m, uri) in [
        ("GET", "/api/approvals".to_string()),
        ("POST", format!("/api/approvals/{}/decide", code)),
        ("GET", "/api/phone/approvals".to_string()),
        ("POST", format!("/api/phone/approvals/{}/decide", id)),
        ("POST", "/api/principals/agents".to_string()),
        ("GET", "/api/principals".to_string()),
    ] {
        let (st, _) = call(&e.app, m, &uri, Some(&child), Some(json!({"decision": "approved"}))).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}");
    }
    let mut with_code = write_req("s1", "p.txt");
    with_code["approval_code"] = json!(code);
    let (st, _) = call(&e.app, "POST", "/api/sandbox/exec", Some(&child), Some(with_code)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // The parent runs it once; a replay is refused.
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&parent), Some(retry.clone())).await;
    assert_eq!(j(&resp)["status"], "executed", "{resp}");
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&parent), Some(retry)).await;
    assert!(j(&resp)["reason"].as_str().unwrap().contains("already used"), "{resp}");

    // A helper's own approval names the helper.
    let hid = agent_request_approval(&e, &child, write_req("s1", "h.txt")).await;
    let row = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == hid.as_str()).unwrap();
    assert!(row["requested_by"].as_str().unwrap().starts_with("agent:sub:"), "{row}");
}

/// Guard: live helpers per parent are capped; revoking one frees a slot.
#[tokio::test]
async fn live_helpers_are_capped() {
    let e = env();
    let (root, _) = issue(&e, "lead", &["agents.delegate"], "read_only", json!({"max_depth": 1})).await;
    let mut ids = Vec::new();
    for _ in 0..crate::principal::delegation::MAX_LIVE_CHILDREN {
        ids.push(helper(&e, &root, json!({"caps": []})).await.1);
    }
    let (st, v) = delegate(&e, &root, json!({"caps": []})).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(revoke(&e.db, &ids[0]).unwrap());
    helper(&e, &root, json!({"caps": []})).await;
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = crate::sandbox::scrubbed_host_command("git").arg("-C").arg(dir).args(args).output().expect("git installed");
    assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
}

/// Guard: a helper of an agent with its own worktree works in that
/// worktree (never the main workspace); it cannot get a copy of its own;
/// once the parent's copy is deleted the helper is refused like its parent.
#[tokio::test]
async fn a_helper_of_a_leased_agent_stays_in_the_parents_copy() {
    let e = env();
    let ws = e.data_dir.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    git(&ws, &["init", "-q"]);
    git(&ws, &["config", "user.email", "test@local"]);
    git(&ws, &["config", "user.name", "Test"]);
    std::fs::write(ws.join("base.txt"), "base\n").unwrap();
    git(&ws, &["add", "."]);
    git(&ws, &["commit", "-q", "-m", "initial"]);

    let (parent, pid) = issue(&e, "lead", &["tools.call", "sandbox.exec", "agents.delegate"], "workspace_write", json!({"max_depth": 1})).await;
    let (child, cid, _) = helper(&e, &parent, json!({"caps": ["tools.call", "sandbox.exec"], "max_sandbox_mode": "workspace_write"})).await;

    let (st, body) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({ "principal_id": pid }))).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let task_id = j(&body)["worktree"]["task_id"].as_str().unwrap().to_string();
    let (st, body) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({ "principal_id": cid }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "a helper got a copy of its own: {body}");

    // The helper's request is bound to the parent's copy (folder and HEAD).
    let hid = agent_request_approval(&e, &child, write_req("s1", "child.txt")).await;
    let ws_of = |id: &str| -> (Option<String>, Option<String>) {
        e.db.with_conn(|c| {
            Ok(c.query_row("SELECT workspace, workspace_head FROM approvals WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))?)
        })
        .unwrap()
    };
    let (folder, head) = ws_of(&hid);
    assert_eq!(folder.as_deref(), Some(task_id.as_str()), "helper fell back to the main workspace");
    assert!(head.unwrap_or_default().starts_with("git:"));
    owner_approve(&e, &hid, json!({})).await;
    let mut retry = write_req("s1", "child.txt");
    retry["approval_id"] = json!(hid);
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&child), Some(retry)).await;
    assert_eq!(j(&resp)["status"], "executed", "{resp}");
    assert!(ws.join(".harness-worktrees").join(&task_id).join("child.txt").exists());
    assert!(!ws.join("child.txt").exists());

    // Parent's copy deleted: the helper is refused, not sent to the main workspace.
    let (st, body) = call(&e.app, "DELETE", &format!("/api/worktrees/agents/{}?force=true", task_id), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&child), Some(write_req("s1", "after.txt"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(!ws.join("after.txt").exists());
}
