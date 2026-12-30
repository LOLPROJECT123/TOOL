//! Tests for confirm-or-rollback phone-access settings routes (TOOL issue #45).

use super::settings_guard::{
    get_settings_at, rollback_at, PhoneAccessSettings, SETTINGS_KEY,
};
use super::tests::{app_state, OWNER};
use crate::api::AppState;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use tower::ServiceExt;

fn sha256_hex(s: &str) -> String {
    let digest = Sha256::digest(s.as_bytes());
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

fn valid_enable_payload() -> Value {
    json!({
        "enabled": true,
        "interface_name": "tun0",
        "bind_address": "10.77.84.1",
        "prefix": 24,
        "port": 7745,
        "window_secs": 60,
    })
}

async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    peer: Option<[u8; 4]>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700");
    if let Some(tok) = token {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req_body = if let Some(b) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(b.to_string())
    } else {
        Body::empty()
    };
    let mut req = builder.body(req_body).unwrap();
    if let Some(ip) = peer {
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::from((ip, 5555))));
    }
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 16)
        .await
        .unwrap();
    let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

async fn setup() -> (tempfile::TempDir, AppState, axum::Router) {
    let dir = tempfile::tempdir().unwrap();
    let state = app_state(dir.path());
    let app = crate::api::build_router(state.clone());
    (dir, state, app)
}

#[tokio::test]
async fn propose_confirm_persists_to_sqlite_and_updates_get() {
    let (_dir, state, app) = setup().await;
    let here = Some([127, 0, 0, 1]);

    // Baseline GET is disabled and honest about listener status.
    let (st, get0) = send(&app, Method::GET, "/api/phone-access/settings", Some(OWNER), here, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get0["phone_access"], "not_built");
    assert_eq!(get0["listener_active"], false);
    assert_eq!(get0["committed"]["enabled"], false);
    assert_eq!(get0["effective"]["enabled"], false);
    assert!(get0["pending"].is_null());

    // Propose enabling on a valid private tunnel address.
    let (st, prop) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/propose",
        Some(OWNER),
        here,
        Some(valid_enable_payload()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(prop["phone_access"], "not_built");
    assert_eq!(prop["listener_active"], false);
    let change_id = prop["change_id"].as_str().unwrap().to_string();
    let confirm_token = prop["confirm_token"].as_str().unwrap().to_string();
    let proposed_sha256 = prop["proposed_sha256"].as_str().unwrap().to_string();
    let token_hash = sha256_hex(&confirm_token);

    // Not persisted to SQLite while pending.
    assert!(state.db.get_setting(SETTINGS_KEY).unwrap().is_none());

    // GET shows pending metadata, effective enabled, committed still false,
    // and NEVER leaks confirm_token or its hash.
    let (st, get1) = send(&app, Method::GET, "/api/phone-access/settings", Some(OWNER), here, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get1["committed"]["enabled"], false);
    assert_eq!(get1["effective"]["enabled"], true);
    assert_eq!(get1["pending"]["change_id"], change_id);
    assert_eq!(get1["pending"]["proposed_sha256"], proposed_sha256);
    assert_eq!(get1["pending"]["attempts_remaining"], 3);
    let get1_text = get1.to_string();
    assert!(!get1_text.contains(&confirm_token));
    assert!(!get1_text.contains(&token_hash));

    // Confirm commits to SQLite.
    let (st, conf) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/confirm",
        Some(OWNER),
        here,
        Some(json!({
            "change_id": change_id,
            "confirm_token": confirm_token,
            "proposed_sha256": proposed_sha256,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(conf["confirmed"], true);
    assert_eq!(conf["committed"]["enabled"], true);
    assert_eq!(conf["committed"]["port"], 7745);
    assert_eq!(conf["phone_access"], "not_built");
    assert_eq!(conf["listener_active"], false);

    // SQLite row matches committed value.
    let (saved_val, _) = state.db.get_setting(SETTINGS_KEY).unwrap().unwrap();
    let saved: PhoneAccessSettings = serde_json::from_value(saved_val).unwrap();
    assert!(saved.enabled);
    assert_eq!(saved.bind_address.as_deref(), Some("10.77.84.1"));
    assert_eq!(saved.prefix, Some(24));
    assert_eq!(saved.port, Some(7745));

    // Subsequent GET reflects committed state and no pending change.
    let (st, get2) = send(&app, Method::GET, "/api/phone-access/settings", Some(OWNER), here, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get2["committed"]["enabled"], true);
    assert_eq!(get2["effective"]["enabled"], true);
    assert!(get2["pending"].is_null());

    // Audit log must NEVER contain confirm_token or its SHA-256 hex.
    let logs = state.db.list_audit_log().unwrap();
    let logs_text = serde_json::to_string(&logs).unwrap();
    assert!(!logs_text.contains(&confirm_token));
    assert!(!logs_text.contains(&token_hash));
    assert!(logs_text.contains("settings_proposed"));
    assert!(logs_text.contains("settings_confirmed"));
}

#[tokio::test]
async fn expiry_auto_rolls_back_and_audits() {
    let (_dir, state, app) = setup().await;
    let here = Some([127, 0, 0, 1]);

    let (st, prop) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/propose",
        Some(OWNER),
        here,
        Some(valid_enable_payload()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let deadline = prop["deadline_unix"].as_i64().unwrap();
    let token = prop["confirm_token"].as_str().unwrap().to_string();

    // Advance past deadline via helper.
    let after = get_settings_at(&state, "owner", deadline + 1);
    assert_eq!(after["committed"]["enabled"], false);
    assert_eq!(after["effective"]["enabled"], false);
    assert!(after["pending"].is_null());
    assert_eq!(after["last_rollback_reason"], "window_expired");

    let logs = serde_json::to_string(&state.db.list_audit_log().unwrap()).unwrap();
    assert!(logs.contains("settings_rolled_back"));
    assert!(!logs.contains(&token));
}

#[tokio::test]
async fn three_wrong_tokens_auto_rollback_with_409() {
    let (_dir, state, app) = setup().await;
    let here = Some([127, 0, 0, 1]);

    let (st, prop) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/propose",
        Some(OWNER),
        here,
        Some(valid_enable_payload()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let change_id = prop["change_id"].as_str().unwrap().to_string();
    let sha = prop["proposed_sha256"].as_str().unwrap().to_string();
    let real_token = prop["confirm_token"].as_str().unwrap().to_string();
    let bad_token = "deadbeef".repeat(8);

    for attempt in 1..=2 {
        let (st, body) = send(
            &app,
            Method::POST,
            "/api/phone-access/settings/confirm",
            Some(OWNER),
            here,
            Some(json!({
                "change_id": change_id,
                "confirm_token": bad_token,
                "proposed_sha256": sha,
            })),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert_eq!(body["attempts_remaining"], 3 - attempt);
        assert!(!body.to_string().contains(&real_token));
    }

    // 3rd wrong attempt triggers auto-rollback (409 Conflict).
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/confirm",
        Some(OWNER),
        here,
        Some(json!({
            "change_id": change_id,
            "confirm_token": bad_token,
            "proposed_sha256": sha,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["reason"], "too_many_failed_attempts");
    assert!(!body.to_string().contains(&real_token));

    // Pending cleared and committed untouched.
    let (st, get_after) = send(&app, Method::GET, "/api/phone-access/settings", Some(OWNER), here, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(get_after["pending"].is_null());
    assert_eq!(get_after["committed"]["enabled"], false);
    assert!(state.db.get_setting(SETTINGS_KEY).unwrap().is_none());
}

#[tokio::test]
async fn manual_rollback_reverts_pending_and_keeps_committed() {
    let (_dir, state, app) = setup().await;
    let here = Some([127, 0, 0, 1]);

    // Propose -> confirm initial enabled=false? Start by staging enable then rollback.
    let (st, _prop) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/propose",
        Some(OWNER),
        here,
        Some(valid_enable_payload()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, rb) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/rollback",
        Some(OWNER),
        here,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rb["rolled_back"], true);
    assert_eq!(rb["committed"]["enabled"], false);
    assert_eq!(rb["effective"]["enabled"], false);
    assert_eq!(rb["phone_access"], "not_built");
    assert_eq!(rb["listener_active"], false);

    // Calling rollback again when idle returns rolled_back=false.
    let (st, rb2) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/rollback",
        Some(OWNER),
        here,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rb2["rolled_back"], false);

    // Direct helper rollback check works too.
    let rb3 = rollback_at(&state, "owner", 1_700_000_000);
    assert_eq!(rb3["rolled_back"], false);
}

#[tokio::test]
async fn airplane_mode_blocks_enable_but_allows_disable_and_rollback() {
    let (_dir, state, app) = setup().await;
    let here = Some([127, 0, 0, 1]);

    state
        .db
        .set_setting(
            crate::privacy::AIRPLANE_SETTING_KEY,
            &json!({ "enabled": true }),
            false,
        )
        .unwrap();

    // Enabling blocked with 403.
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/propose",
        Some(OWNER),
        here,
        Some(valid_enable_payload()),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(body["error"].as_str().unwrap().contains("Airplane Mode"));

    // Disabling remains allowed in Airplane Mode.
    let (st, _body) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/propose",
        Some(OWNER),
        here,
        Some(json!({
            "enabled": false,
            "interface_name": null,
            "bind_address": null,
            "prefix": null,
            "port": null,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Rollback remains allowed in Airplane Mode.
    let (st, rb) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/rollback",
        Some(OWNER),
        here,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rb["rolled_back"], true);
}

#[tokio::test]
async fn invalid_addresses_prefix_port_and_interface_are_rejected() {
    let (_dir, _state, app) = setup().await;
    let here = Some([127, 0, 0, 1]);

    let bad_cases = vec![
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "127.0.0.1", "prefix": 8, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "0.0.0.0", "prefix": 24, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "169.254.1.1", "prefix": 16, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "8.8.8.8", "prefix": 24, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "::1", "prefix": 128, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "10.77.84.1", "prefix": 0, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "10.77.84.1", "prefix": 33, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "fd00::1", "prefix": 129, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "10.77.84.1", "prefix": 24, "port": 80 }),
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "10.77.84.1", "prefix": 24, "port": 1023 }),
        json!({ "enabled": true, "interface_name": "   ", "bind_address": "10.77.84.1", "prefix": 24, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "tun\n0", "bind_address": "10.77.84.1", "prefix": 24, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "a".repeat(129), "bind_address": "10.77.84.1", "prefix": 24, "port": 7745 }),
        json!({ "enabled": true, "interface_name": "tun0", "bind_address": "10.77.84.1", "prefix": 24, "port": 7745, "extra": 1 }),
    ];

    for case in bad_cases {
        let (st, _) = send(
            &app,
            Method::POST,
            "/api/phone-access/settings/propose",
            Some(OWNER),
            here,
            Some(case.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {case}");
    }
}

#[tokio::test]
async fn non_loopback_and_non_owner_are_rejected_on_all_endpoints() {
    let (_dir, _state, app) = setup().await;
    let (_, agent_resp) = send(
        &app,
        Method::POST,
        "/api/principals/agents",
        Some(OWNER),
        Some([127, 0, 0, 1]),
        Some(json!({ "session_id": "s1", "agent_id": "a1" })),
    )
    .await;
    let agent_tok = agent_resp["token"].as_str().unwrap().to_string();

    let endpoints = [
        (Method::GET, "/api/phone-access/settings", None),
        (
            Method::POST,
            "/api/phone-access/settings/propose",
            Some(valid_enable_payload()),
        ),
        (
            Method::POST,
            "/api/phone-access/settings/confirm",
            Some(json!({
                "change_id": "id",
                "confirm_token": "tok",
                "proposed_sha256": "0".repeat(64),
            })),
        ),
        (Method::POST, "/api/phone-access/settings/rollback", None),
    ];

    for (method, path, body) in endpoints {
        // Non-loopback peer with owner token -> 403.
        let (st, _) = send(
            &app,
            method.clone(),
            path,
            Some(OWNER),
            Some([10, 0, 0, 2]),
            body.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "non-loopback on {path}");

        // Agent token from loopback -> 403.
        let (st, _) = send(
            &app,
            method,
            path,
            Some(&agent_tok),
            Some([127, 0, 0, 1]),
            body,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "agent token on {path}");
    }
}

#[tokio::test]
async fn db_write_failure_on_confirm_restores_in_memory_state() {
    let (_dir, state, app) = setup().await;
    let here = Some([127, 0, 0, 1]);

    let (st, prop) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/propose",
        Some(OWNER),
        here,
        Some(valid_enable_payload()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let change_id = prop["change_id"].as_str().unwrap().to_string();
    let confirm_token = prop["confirm_token"].as_str().unwrap().to_string();
    let proposed_sha256 = prop["proposed_sha256"].as_str().unwrap().to_string();

    // Force SQLite writes to `settings` to fail via a trigger.
    state
        .db
        .with_conn(|c| {
            Ok(c.execute_batch(
                "CREATE TRIGGER fail_settings_insert BEFORE INSERT ON settings
                 BEGIN SELECT RAISE(ABORT, 'simulated disk error'); END;",
            )?)
        })
        .unwrap();

    let (st, _) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/confirm",
        Some(OWNER),
        here,
        Some(json!({
            "change_id": change_id,
            "confirm_token": confirm_token,
            "proposed_sha256": proposed_sha256,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);

    // In-memory state must NOT claim committed; pending proposal is restored.
    let (st, get_after) = send(&app, Method::GET, "/api/phone-access/settings", Some(OWNER), here, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get_after["committed"]["enabled"], false);
    assert_eq!(get_after["pending"]["change_id"], change_id);
    assert!(state.db.get_setting(SETTINGS_KEY).unwrap().is_none());

    // Remove trigger and verify the restored ticket can still confirm cleanly.
    state
        .db
        .with_conn(|c| Ok(c.execute_batch("DROP TRIGGER fail_settings_insert;")?))
        .unwrap();
    let (st, conf) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/confirm",
        Some(OWNER),
        here,
        Some(json!({
            "change_id": change_id,
            "confirm_token": confirm_token,
            "proposed_sha256": proposed_sha256,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(conf["committed"]["enabled"], true);
}

#[test]
fn debug_output_never_leaks_confirm_token() {
    let mut guard = crate::offline::confirm_rollback::ConfirmOrRollback::new(
        PhoneAccessSettings::default(),
    );
    let proposed = PhoneAccessSettings {
        enabled: true,
        interface_name: Some("tun0".into()),
        bind_address: Some("10.0.0.1".into()),
        prefix: Some(24),
        port: Some(7745),
    };
    let sha = proposed.canonical_sha256_hex();
    let ticket = guard
        .propose(proposed, &sha, "owner", 60, 1_700_000_000)
        .unwrap();
    let ticket_dbg = format!("{ticket:?}");
    let guard_dbg = format!("{guard:?}");
    assert!(!ticket_dbg.contains(&ticket.confirm_token));
    assert!(!guard_dbg.contains(&ticket.confirm_token));
    assert!(ticket_dbg.contains("[REDACTED]"));
}

#[tokio::test]
async fn corrupt_or_invalid_sqlite_row_fails_closed_to_disabled() {
    let here = Some([127, 0, 0, 1]);

    let tampered_values = vec![
        // Missing required fields when enabled=true.
        json!({ "enabled": true }),
        // Public IP address.
        json!({
            "enabled": true,
            "interface_name": "tun0",
            "bind_address": "8.8.8.8",
            "prefix": 24,
            "port": 7745,
        }),
        // Low privileged port.
        json!({
            "enabled": true,
            "interface_name": "tun0",
            "bind_address": "10.77.84.1",
            "prefix": 24,
            "port": 443,
        }),
    ];

    for bad in tampered_values {
        let (_dir, state, app) = setup().await;
        state.db.set_setting(SETTINGS_KEY, &bad, false).unwrap();
        let (st, get) =
            send(&app, Method::GET, "/api/phone-access/settings", Some(OWNER), here, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(get["committed"]["enabled"], false, "expected fail-closed for {bad}");
        assert_eq!(get["effective"]["enabled"], false);
        assert!(get["committed"]["interface_name"].is_null());
        assert!(get["committed"]["bind_address"].is_null());
        assert!(get["committed"]["prefix"].is_null());
        assert!(get["committed"]["port"].is_null());
    }

    // Corrupt non-JSON string directly in SQLite.
    let (_dir, state, app) = setup().await;
    state
        .db
        .with_conn(|c| {
            Ok(c.execute(
                "INSERT INTO settings (key, value_json, pinned, updated_at) VALUES (?1, ?2, 0, '2026-01-01T00:00:00Z')",
                rusqlite::params![SETTINGS_KEY, "{not valid json"],
            )?)
        })
        .unwrap();
    let (st, get) =
        send(&app, Method::GET, "/api/phone-access/settings", Some(OWNER), here, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get["committed"]["enabled"], false);
    assert_eq!(get["effective"]["enabled"], false);
}

#[tokio::test]
async fn airplane_mode_enabled_between_propose_and_confirm_blocks_and_rolls_back() {
    let (_dir, state, app) = setup().await;
    let here = Some([127, 0, 0, 1]);

    // Propose enabling while Airplane Mode is off.
    let (st, prop) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/propose",
        Some(OWNER),
        here,
        Some(valid_enable_payload()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let change_id = prop["change_id"].as_str().unwrap().to_string();
    let confirm_token = prop["confirm_token"].as_str().unwrap().to_string();
    let proposed_sha256 = prop["proposed_sha256"].as_str().unwrap().to_string();

    // Flip Airplane Mode ON before confirm arrives.
    state
        .db
        .set_setting(
            crate::privacy::AIRPLANE_SETTING_KEY,
            &json!({ "enabled": true }),
            false,
        )
        .unwrap();

    // Confirm must fail closed with 403, roll back pending proposal, and leave committed disabled.
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/confirm",
        Some(OWNER),
        here,
        Some(json!({
            "change_id": change_id,
            "confirm_token": confirm_token,
            "proposed_sha256": proposed_sha256,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(body["error"].as_str().unwrap().contains("Airplane Mode"));

    let (st, get_after) =
        send(&app, Method::GET, "/api/phone-access/settings", Some(OWNER), here, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get_after["committed"]["enabled"], false);
    assert_eq!(get_after["effective"]["enabled"], false);
    assert!(get_after["pending"].is_null());
    assert!(state.db.get_setting(SETTINGS_KEY).unwrap().is_none());

    let logs = serde_json::to_string(&state.db.list_audit_log().unwrap()).unwrap();
    assert!(logs.contains("settings_rolled_back"));
    assert!(!logs.contains(&confirm_token));
}

#[tokio::test]
async fn disabled_proposal_normalizes_optional_fields_to_none() {
    let (_dir, state, app) = setup().await;
    let here = Some([127, 0, 0, 1]);

    let (st, prop) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/propose",
        Some(OWNER),
        here,
        Some(json!({
            "enabled": false,
            "interface_name": "tun0",
            "bind_address": "10.77.84.1",
            "prefix": 24,
            "port": 7745,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(prop["effective"]["enabled"], false);
    assert!(prop["effective"]["interface_name"].is_null());
    assert!(prop["effective"]["bind_address"].is_null());
    assert!(prop["effective"]["prefix"].is_null());
    assert!(prop["effective"]["port"].is_null());

    // Confirm persists normalized disabled settings with all Options None.
    let (st, conf) = send(
        &app,
        Method::POST,
        "/api/phone-access/settings/confirm",
        Some(OWNER),
        here,
        Some(json!({
            "change_id": prop["change_id"].as_str().unwrap(),
            "confirm_token": prop["confirm_token"].as_str().unwrap(),
            "proposed_sha256": prop["proposed_sha256"].as_str().unwrap(),
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(conf["committed"]["enabled"], false);
    assert!(conf["committed"]["interface_name"].is_null());
    assert!(conf["committed"]["bind_address"].is_null());
    assert!(conf["committed"]["prefix"].is_null());
    assert!(conf["committed"]["port"].is_null());

    let (saved_val, _) = state.db.get_setting(SETTINGS_KEY).unwrap().unwrap();
    let saved: PhoneAccessSettings = serde_json::from_value(saved_val).unwrap();
    assert_eq!(saved, PhoneAccessSettings::default());
}
