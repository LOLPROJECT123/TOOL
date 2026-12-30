//! Offload + reversible compaction (#34). No network, no provider.
use super::*;
use crate::principal::{AgentPrincipal, DevicePrincipal, Lineage, OwnerPrincipal, Principal};
use crate::runtime::{compile_context_with, maybe_compact, CompactOptions};

/// Fixture secrets: each must be caught by the shared redactor and must
/// never appear in a pointer, a summary, or a compiled prompt that holds
/// only pointers and summaries.
const SECRET_ANT: &str = "sk-ant-api03-FIXTURExSECRETx0123456789abcdefABCDEF";
const SECRET_GH: &str = "ghp_FIXTURExSECRETx0123456789abcdefABCD";
const SECRET_BEARER: &str = "FIXTUREbearerTOKENx0123456789abcdef";

pub(crate) fn owner() -> Principal {
    Principal::Owner(OwnerPrincipal { session_id: None })
}

pub(crate) fn agent(session_id: &str) -> Principal {
    Principal::Agent(AgentPrincipal {
        id: "p-1".into(),
        agent_id: "helper".into(),
        session_id: session_id.into(),
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Lineage::default(),
    })
}

fn open() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("ctx.db")).unwrap();
    (dir, db)
}

fn session(db: &Database) -> String {
    db.create_session("ctx", "local_only", "m", "local_builtin", "Auto", "Simple", "native").unwrap().id
}

fn msg(db: &Database, sid: &str, i: usize) {
    let kind = if i % 2 == 0 { "user" } else { "assistant" };
    db.append_event(sid, kind, "x", "message", serde_json::json!({ "text": format!("turn {} {}", i, "word ".repeat(30)) }), false)
        .unwrap();
}

fn tool_output(db: &Database, sid: &str, body: &str, pinned: bool) -> EventRecord {
    db.append_event(sid, "tool", "bash", "tool_output", serde_json::json!({ "tool": "bash", "text": body }), pinned).unwrap()
}

fn big_output(marker: &str) -> String {
    let mut s = String::new();
    for i in 0..400 {
        s.push_str(&format!("line {} {} lorem ipsum dolor sit amet\n", i, marker));
    }
    s
}

fn opts(force: bool) -> CompactOptions {
    CompactOptions { context_limit: 1_000_000, threshold_ratio: 0.75, force, blob_cap_bytes: DEFAULT_SESSION_BLOB_CAP_BYTES }
}

fn compile(db: &Database, sid: &str) -> Vec<(String, String)> {
    let (m, _, _, _) = compile_context_with(db, sid, &opts(false)).unwrap();
    m.into_iter().map(|m| (m.role, m.content)).collect()
}

fn force_compact(db: &Database, sid: &str) -> CompactionResult {
    maybe_compact(db, sid, &opts(true)).unwrap().expect("compaction")
}

fn sql_i64(db: &Database, sql: &str, p: &str) -> i64 {
    db.with_conn(|c| Ok(c.query_row(sql, params![p], |r| r.get::<_, i64>(0))?)).unwrap()
}

fn events(db: &Database, sid: &str) -> Vec<EventRecord> {
    db.list_events_since(sid, 0).unwrap()
}

fn summary_event(db: &Database, sid: &str, snapshot_id: &str) -> EventRecord {
    events(db, sid)
        .into_iter()
        .find(|e| e.event_type == "compaction_summary" && e.payload["snapshot_id"] == snapshot_id)
        .unwrap()
}

fn conflict_code(e: ContextError) -> &'static str {
    match e {
        ContextError::Conflict { code, .. } => code,
        other => panic!("expected a conflict, got {other:?}"),
    }
}

/// Everything except the restore bookkeeping, for before/after comparisons.
fn snapshot_state(db: &Database, sid: &str) -> Vec<(i64, bool, String)> {
    events(db, sid).into_iter().map(|e| (e.seq, e.compacted, e.event_type)).collect()
}

// ---------------------------------------------------------------------------

#[test]
fn round_trip_is_byte_identical_over_many_events() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..40 {
        msg(&db, &sid, i);
        if i % 7 == 3 {
            tool_output(&db, &sid, &format!("small output {i}"), false);
        }
        if i == 11 {
            tool_output(&db, &sid, &big_output("ROUNDTRIP"), false);
        }
    }
    let before = compile(&db, &sid);
    let stored_before: Vec<(String, String, String)> = db
        .with_conn(|c| {
            let mut s = c.prepare("SELECT id, payload_json, hash FROM events WHERE session_id = ?1 ORDER BY seq")?;
            let rows = s.query_map(params![sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();

    let res = force_compact(&db, &sid);
    assert!(res.events_compacted > 30, "{res:?}");
    assert_eq!(res.blob_ids.len(), res.events_compacted);

    // Every blob holds its event's stored payload, byte for byte.
    for bid in &res.blob_ids {
        let (meta, body) = read_blob_as(&db, &owner(), bid).unwrap();
        let (_, payload_json, _) = stored_before.iter().find(|(id, _, _)| *id == meta.event_id).unwrap();
        assert_eq!(body, payload_json.as_bytes(), "blob for #{} differs", meta.seq);
        assert_eq!(meta.sha256, sha256_hex(payload_json.as_bytes()));
    }
    assert_ne!(compile(&db, &sid), before, "compaction changed nothing");

    let out = restore(&db, &res.snapshot_id, &owner()).unwrap();
    assert_eq!(out.events_restored, res.events_compacted);
    assert_eq!(out.blobs_verified, res.blob_ids.len());
    assert_eq!(compile(&db, &sid), before, "restore is not byte-identical");

    // The log itself was never rewritten: same payload bytes and hashes.
    let stored_after: Vec<(String, String, String)> = db
        .with_conn(|c| {
            let mut s = c.prepare("SELECT id, payload_json, hash FROM events WHERE session_id = ?1 ORDER BY seq")?;
            let rows = s.query_map(params![sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(&stored_after[..stored_before.len()], &stored_before[..]);
    db.with_conn(|c| Ok(verify_chain(c, &sid).map_err(|e| anyhow::anyhow!(e.to_string()))?)).unwrap();
}

#[test]
fn long_ranges_list_a_bounded_number_of_lines_and_say_so() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..120 {
        msg(&db, &sid, i);
    }
    let res = force_compact(&db, &sid);
    assert_eq!(res.events_compacted, 116);
    assert_eq!(res.summary["lines"].as_array().unwrap().len(), 116, "the payload keeps every line");
    let s = summary_event(&db, &sid, &res.snapshot_id);
    let text = s.payload["text"].as_str().unwrap();
    assert!(text.contains("56 more messages not listed here"), "{text}");
    assert!(text.contains("#1 user") && text.contains("#116 assistant"));
}

#[test]
fn restore_is_idempotent_and_audited() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let res = force_compact(&db, &sid);
    let first = restore(&db, &res.snapshot_id, &owner()).unwrap();
    assert!(!first.already_restored);
    let n = events(&db, &sid).len();
    let again = restore(&db, &res.snapshot_id, &owner()).unwrap();
    assert!(again.already_restored);
    assert_eq!(again.events_restored, 0);
    assert_eq!(events(&db, &sid).len(), n, "a repeat restore must not append or change anything");
    let audits: Vec<_> = events(&db, &sid).into_iter().filter(|e| e.event_type == "context_restored").collect();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].payload["snapshot_id"], res.snapshot_id.as_str());
    assert_eq!(audits[0].payload["by"], "owner");
}

#[test]
fn pointer_is_at_most_2kb_and_redacted() {
    let (_d, db) = open();
    let sid = session(&db);
    // Multi-byte text, secrets at both ends and right at the excerpt edges.
    let mut body = format!("{SECRET_ANT} start\n");
    body.push_str(&"é😀 wide ".repeat(4000));
    body.push_str(&format!("\nAuthorization: Bearer {SECRET_BEARER}\n{SECRET_GH}"));
    let ev = tool_output(&db, &sid, &body, false);
    let ptrs = offload_oversized(&db, &sid, &events(&db, &sid), DEFAULT_SESSION_BLOB_CAP_BYTES);
    let p = ptrs.get(&ev.id).expect("offloaded");
    assert!(p.len() <= POINTER_MAX_BYTES, "pointer is {} bytes", p.len());
    for s in [SECRET_ANT, SECRET_GH, SECRET_BEARER] {
        assert!(!p.contains(s), "pointer leaked a secret: {p}");
    }
    let meta = db.with_conn(|c| Ok(blob_meta_by(c, "event_id", &ev.id)?.unwrap())).unwrap();
    assert!(p.contains(&meta.id) && p.contains(&meta.sha256) && p.contains(&meta.size.to_string()));

    // Offload is stable: same blob, same pointer, next turn.
    let again = offload_oversized(&db, &sid, &events(&db, &sid), DEFAULT_SESSION_BLOB_CAP_BYTES);
    assert_eq!(again.get(&ev.id), Some(p));
    assert_eq!(sql_i64(&db, "SELECT COUNT(*) FROM context_blobs WHERE session_id = ?1", &sid), 1);

    // Even a pathological tool name or a text of only wide characters
    // cannot push it past 2 KB.
    assert!(pointer_text(&meta, &"t".repeat(5000), &body).len() <= POINTER_MAX_BYTES);
    assert!(pointer_text(&meta, "bash", &"😀".repeat(10_000)).len() <= POINTER_MAX_BYTES);
}

#[test]
fn pinned_tool_output_is_never_offloaded_or_compacted() {
    let (_d, db) = open();
    let sid = session(&db);
    let pinned = tool_output(&db, &sid, &big_output("PINNEDMARK"), true);
    let loose = tool_output(&db, &sid, &big_output("LOOSEMARK"), false);
    for i in 0..8 {
        msg(&db, &sid, i);
    }
    let prompt: String = compile(&db, &sid).into_iter().map(|(_, c)| c).collect::<Vec<_>>().join("\n");
    assert_eq!(prompt.matches("PINNEDMARK").count(), 400, "pinned output must stay verbatim");
    assert!(prompt.matches("LOOSEMARK").count() < 400, "oversized output was not offloaded");
    assert_eq!(sql_i64(&db, "SELECT COUNT(*) FROM context_blobs WHERE event_id = ?1", &pinned.id), 0);
    assert_eq!(sql_i64(&db, "SELECT COUNT(*) FROM context_blobs WHERE event_id = ?1", &loose.id), 1);

    let res = force_compact(&db, &sid);
    assert_eq!(res.pinned_preserved, 1);
    let ev = events(&db, &sid).into_iter().find(|e| e.id == pinned.id).unwrap();
    assert!(!ev.compacted, "pinned event was compacted");
    assert_eq!(sql_i64(&db, "SELECT COUNT(*) FROM context_blobs WHERE event_id = ?1", &pinned.id), 0, "pinned event was copied to a blob");
    assert_eq!(sql_i64(&db, "SELECT COUNT(*) FROM compaction_members WHERE event_id = ?1", &pinned.id), 0);
    let s = summary_event(&db, &sid, &res.snapshot_id);
    assert!(!s.payload.to_string().contains("PINNEDMARK"), "pinned text copied into the summary");
    assert!(compile(&db, &sid).iter().any(|(_, c)| c.contains("PINNEDMARK")));
}

#[test]
fn secrets_never_reach_pointer_or_summary() {
    let (_d, db) = open();
    let sid = session(&db);
    db.append_event(&sid, "user", "owner", "message", serde_json::json!({ "text": format!("my key is {SECRET_ANT} keep it") }), false).unwrap();
    db.append_event(&sid, "assistant", "m", "message", serde_json::json!({ "text": format!("Bearer {SECRET_BEARER} and {SECRET_GH}") }), false).unwrap();
    // The secret straddles the 140-character summary cut and the pointer's excerpt edges.
    let pad = "p".repeat(120);
    db.append_event(&sid, "user", "owner", "message", serde_json::json!({ "text": format!("{pad} {SECRET_GH} tail") }), false).unwrap();
    let mut out = big_output("SECRETRUN");
    out.push_str(&format!("final line {SECRET_ANT}"));
    tool_output(&db, &sid, &format!("{} {SECRET_GH}\n{}", "x".repeat(295), out), false);
    for i in 0..5 {
        msg(&db, &sid, i);
    }
    let res = force_compact(&db, &sid);
    let s = summary_event(&db, &sid, &res.snapshot_id);
    let prompt: String = compile(&db, &sid).into_iter().map(|(_, c)| c).collect::<Vec<_>>().join("\n");
    for secret in [SECRET_ANT, SECRET_GH, SECRET_BEARER] {
        assert!(!s.payload.to_string().contains(secret), "summary event leaked {secret}");
        assert!(!res.summary.to_string().contains(secret), "summary leaked {secret}");
        assert!(!prompt.contains(secret), "compiled prompt leaked {secret}");
    }
    assert!(prompt.contains("[REDACTED_SECRET]"), "fixture secrets were not where the test expects");
    // Label: extractive, not a model.
    assert_eq!(s.payload["summary"]["kind"], "extractive");
    assert!(s.payload["summary"]["method"].as_str().unwrap().contains("not written by a model"));
    assert!(s.payload["text"].as_str().unwrap().contains("not written by a model"));
    // The originals (owner view) still hold them: nothing was lost.
    let (_, body) = read_blob_as(&db, &owner(), &res.blob_ids[0]).unwrap();
    assert!(String::from_utf8(body).unwrap().contains(SECRET_ANT));
}

#[test]
fn tampered_blob_fails_restore_and_changes_nothing() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let res = force_compact(&db, &sid);
    let before = snapshot_state(&db, &sid);

    // Updates are refused by the append-only trigger ...
    let blocked = db.with_conn(|c| Ok(c.execute("UPDATE context_blobs SET body = x'00' WHERE id = ?1", params![res.blob_ids[2]])));
    assert!(blocked.unwrap().is_err(), "context_blobs accepted an UPDATE");
    // ... so tamper the way someone with the file would: drop the trigger.
    db.with_conn(|c| {
        c.execute_batch("DROP TRIGGER context_blobs_no_update;")?;
        c.execute(
            "UPDATE context_blobs SET body = CAST(REPLACE(CAST(body AS TEXT), 'turn', 'TURN') AS BLOB) WHERE id = ?1",
            params![res.blob_ids[2]],
        )?;
        Ok(())
    })
    .unwrap();

    let err = restore(&db, &res.snapshot_id, &owner()).unwrap_err();
    assert_eq!(conflict_code(err), "blob_hash_mismatch");
    assert_eq!(snapshot_state(&db, &sid), before, "a failed restore changed the log");
    assert!(!summary_event(&db, &sid, &res.snapshot_id).compacted, "summary must stay active");
    assert_eq!(sql_i64(&db, "SELECT undone FROM compaction_snapshots WHERE id = ?1", &res.snapshot_id), 0);
    // The blob read path refuses it too.
    assert_eq!(conflict_code(read_blob_as(&db, &owner(), &res.blob_ids[2]).unwrap_err()), "blob_hash_mismatch");
}

#[test]
fn tampered_hash_or_sha_column_or_missing_blob_fails_restore() {
    // Blob body and its sha256 column rewritten together: the chain catches it.
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let res = force_compact(&db, &sid);
    let before = snapshot_state(&db, &sid);
    db.with_conn(|c| {
        c.execute_batch("DROP TRIGGER context_blobs_no_update;")?;
        let body: Vec<u8> = c.query_row("SELECT body FROM context_blobs WHERE id = ?1", params![res.blob_ids[0]], |r| r.get(0))?;
        let forged = String::from_utf8(body).unwrap().replace("turn", "TURN");
        c.execute(
            "UPDATE context_blobs SET body = ?1, sha256 = ?2, size = ?3 WHERE id = ?4",
            params![forged.as_bytes(), sha256_hex(forged.as_bytes()), forged.len() as i64, res.blob_ids[0]],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(conflict_code(restore(&db, &res.snapshot_id, &owner()).unwrap_err()), "chain_mismatch");
    assert_eq!(snapshot_state(&db, &sid), before);

    // A missing blob.
    let (_d2, db2) = open();
    let sid2 = session(&db2);
    for i in 0..10 {
        msg(&db2, &sid2, i);
    }
    let res2 = force_compact(&db2, &sid2);
    db2.with_conn(|c| Ok(c.execute("DELETE FROM context_blobs WHERE id = ?1", params![res2.blob_ids[1]])?)).unwrap();
    assert_eq!(conflict_code(restore(&db2, &res2.snapshot_id, &owner()).unwrap_err()), "blob_missing");
    assert!(!summary_event(&db2, &sid2, &res2.snapshot_id).compacted);

    // A broken chain elsewhere in the session (an event that is not a member).
    let (_d3, db3) = open();
    let sid3 = session(&db3);
    for i in 0..10 {
        msg(&db3, &sid3, i);
    }
    let res3 = force_compact(&db3, &sid3);
    let last = events(&db3, &sid3).into_iter().filter(|e| e.event_type == "message").last().unwrap();
    db3.with_conn(|c| Ok(c.execute("UPDATE events SET payload_json = '{\"text\":\"forged\"}' WHERE id = ?1", params![last.id])?)).unwrap();
    assert_eq!(conflict_code(restore(&db3, &res3.snapshot_id, &owner()).unwrap_err()), "chain_broken");
    assert!(!summary_event(&db3, &sid3, &res3.snapshot_id).compacted);
}

#[test]
fn overlapping_snapshots_undo_independently() {
    for order in ["a_then_b", "b_then_a", "b_only"] {
        let (_d, db) = open();
        let sid = session(&db);
        for i in 0..10 {
            msg(&db, &sid, i);
        }
        let a = force_compact(&db, &sid);
        for i in 10..20 {
            msg(&db, &sid, i);
        }
        let b = force_compact(&db, &sid);
        let s_a = summary_event(&db, &sid, &a.snapshot_id);
        let s_b = summary_event(&db, &sid, &b.snapshot_id);
        assert!(s_a.compacted, "B should have folded A's summary in");
        let members = |snap: &str| -> Vec<String> {
            db.with_conn(|c| {
                let mut s = c.prepare("SELECT event_id FROM compaction_members WHERE snapshot_id = ?1")?;
                let v = s.query_map(params![snap], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
                Ok(v)
            })
            .unwrap()
        };
        let a_members = members(&a.snapshot_id);
        let b_members = members(&b.snapshot_id);
        assert!(b_members.contains(&s_a.id));
        assert!(a_members.iter().all(|m| !b_members.contains(m)));
        let compacted = |id: &str| events(&db, &sid).into_iter().find(|e| e.id == id).unwrap().compacted;

        match order {
            "b_only" => {
                restore(&db, &b.snapshot_id, &owner()).unwrap();
                assert!(a_members.iter().all(|m| compacted(m)), "undoing B un-compacted A's originals");
                assert!(!compacted(&s_a.id), "A's summary should be back");
                assert!(b_members.iter().all(|m| !compacted(m)));
                assert!(compacted(&s_b.id));
            }
            "a_then_b" => {
                restore(&db, &a.snapshot_id, &owner()).unwrap();
                assert!(a_members.iter().all(|m| !compacted(m)));
                assert!(compacted(&s_a.id));
                assert!(b_members.iter().filter(|m| **m != s_a.id).all(|m| compacted(m)), "undoing A touched B's range");
                assert!(!compacted(&s_b.id));
                restore(&db, &b.snapshot_id, &owner()).unwrap();
                assert!(compacted(&s_a.id), "A's summary came back although A was put back");
                assert!(compacted(&s_b.id));
                assert!(events(&db, &sid).iter().filter(|e| e.event_type == "message").all(|e| !e.compacted));
            }
            _ => {
                restore(&db, &b.snapshot_id, &owner()).unwrap();
                restore(&db, &a.snapshot_id, &owner()).unwrap();
                assert!(compacted(&s_a.id) && compacted(&s_b.id));
                assert!(events(&db, &sid).iter().filter(|e| e.event_type == "message").all(|e| !e.compacted));
            }
        }
    }
}

#[test]
fn agents_and_phones_cannot_restore() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let res = force_compact(&db, &sid);
    let before = snapshot_state(&db, &sid);
    let phone = Principal::Device(DevicePrincipal { id: "d1".into(), name: "phone".into(), scopes: vec![], expires_at: i64::MAX });
    for p in [agent(&sid), phone] {
        assert!(matches!(restore(&db, &res.snapshot_id, &p), Err(ContextError::Forbidden(_))));
    }
    assert_eq!(snapshot_state(&db, &sid), before);
    assert_eq!(sql_i64(&db, "SELECT undone FROM compaction_snapshots WHERE id = ?1", &res.snapshot_id), 0);
}

#[test]
fn blob_read_scope_owner_any_agent_own_session_only() {
    let (_d, db) = open();
    let mine = session(&db);
    let other = session(&db);
    let ev = tool_output(&db, &mine, &big_output("SCOPE"), false);
    offload_oversized(&db, &mine, &events(&db, &mine), DEFAULT_SESSION_BLOB_CAP_BYTES);
    let id = db.with_conn(|c| Ok(blob_meta_by(c, "event_id", &ev.id)?.unwrap().id)).unwrap();
    assert!(read_blob_as(&db, &owner(), &id).is_ok());
    assert!(read_blob_as(&db, &agent(&mine), &id).is_ok());
    assert!(matches!(read_blob_as(&db, &agent(&other), &id), Err(ContextError::Forbidden(_))));
    let phone = Principal::Device(DevicePrincipal { id: "d1".into(), name: "phone".into(), scopes: vec![], expires_at: i64::MAX });
    assert!(matches!(read_blob_as(&db, &phone, &id), Err(ContextError::Forbidden(_))));
    assert!(matches!(read_blob_as(&db, &owner(), "nope"), Err(ContextError::NotFound(_))));
}

#[test]
fn blob_write_failure_means_no_compaction() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let before = snapshot_state(&db, &sid);
    db.with_conn(|c| {
        Ok(c.execute_batch(
            "CREATE TRIGGER fail_blob BEFORE INSERT ON context_blobs BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )?)
    })
    .unwrap();
    assert!(maybe_compact(&db, &sid, &opts(true)).is_err());
    assert_eq!(snapshot_state(&db, &sid), before, "a failed blob write still changed the log");
    assert_eq!(sql_i64(&db, "SELECT COUNT(*) FROM compaction_snapshots WHERE session_id = ?1", &sid), 0);
    assert_eq!(sql_i64(&db, "SELECT COUNT(*) FROM context_blobs WHERE session_id = ?1", &sid), 0);
    // Auto-compaction (not forced) keeps the chat going, uncompacted.
    let (msgs, res, _, _) = compile_context_with(&db, &sid, &CompactOptions { context_limit: 512, ..opts(false) }).unwrap();
    assert!(res.is_none());
    assert_eq!(msgs.len(), 10);
}

#[test]
fn session_blob_cap_refuses_compaction_never_drops() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let before = snapshot_state(&db, &sid);
    let tiny = CompactOptions { blob_cap_bytes: 200, ..opts(true) };
    let err = maybe_compact(&db, &sid, &tiny).unwrap_err();
    assert_eq!(conflict_code(err), "blob_cap_exceeded");
    assert_eq!(snapshot_state(&db, &sid), before);
    assert_eq!(sql_i64(&db, "SELECT COUNT(*) FROM context_blobs WHERE session_id = ?1", &sid), 0);
    // Offload over the cap: the output stays in the prompt in full.
    let big = tool_output(&db, &sid, &big_output("CAPPED"), false);
    let ptrs = offload_oversized(&db, &sid, &events(&db, &sid), 200);
    assert!(!ptrs.contains_key(&big.id));
    let (msgs, _, _, _) = compile_context_with(&db, &sid, &CompactOptions { blob_cap_bytes: 200, ..opts(false) }).unwrap();
    assert!(msgs.iter().any(|m| m.content.matches("CAPPED").count() == 400));
}

#[test]
fn migration_upgrades_an_existing_database_and_legacy_undo_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    // The schema and data an older build wrote (before #34).
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            r#"
            CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL, workspace_id TEXT NOT NULL DEFAULT 'default',
                privacy_class TEXT NOT NULL DEFAULT 'local_only', model_id TEXT NOT NULL, provider TEXT NOT NULL,
                efficiency_mode TEXT NOT NULL DEFAULT 'Auto', explanation_level TEXT NOT NULL DEFAULT 'Simple',
                runtime_adapter TEXT NOT NULL DEFAULT 'native', status TEXT NOT NULL DEFAULT 'idle',
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE events (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                seq INTEGER NOT NULL, ts TEXT NOT NULL, actor_kind TEXT NOT NULL, actor_id TEXT NOT NULL,
                event_type TEXT NOT NULL, payload_json TEXT NOT NULL, pinned INTEGER NOT NULL DEFAULT 0,
                compacted INTEGER NOT NULL DEFAULT 0, hash TEXT NOT NULL, prev_hash TEXT NOT NULL, UNIQUE(session_id, seq));
            CREATE TABLE compaction_snapshots (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                through_seq INTEGER NOT NULL, summary_json TEXT NOT NULL, undone INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL);
            INSERT INTO sessions (id, title, model_id, provider, created_at, updated_at) VALUES ('s1', 'old', 'm', 'p', 't', 't');
            INSERT INTO compaction_snapshots (id, session_id, through_seq, summary_json, created_at) VALUES ('snap-old', 's1', 4, '{}', 't');
            "#,
        )
        .unwrap();
        let mut prev = "GENESIS".to_string();
        for seq in 1..=6i64 {
            let (etype, payload, compacted) = if seq == 5 {
                ("compaction_summary", r#"{"snapshot_id":"snap-old","text":"old summary","through_seq":4}"#.to_string(), 0)
            } else {
                ("message", format!(r#"{{"text":"old turn {seq}"}}"#), if seq <= 4 { 1 } else { 0 })
            };
            let hash = crate::db::event_chain_hash(&prev, "s1", seq, etype, &payload);
            c.execute(
                "INSERT INTO events (id, session_id, seq, ts, actor_kind, actor_id, event_type, payload_json, pinned, compacted, hash, prev_hash)
                 VALUES (?1, 's1', ?2, 't', 'user', 'owner', ?3, ?4, 0, ?5, ?6, ?7)",
                params![format!("e{seq}"), seq, etype, payload, compacted, hash, prev],
            )
            .unwrap();
            prev = hash;
        }
    }

    let db = Database::open(&path).unwrap();
    for col in ["format", "from_seq", "summary_event_id", "restored_at", "restored_by"] {
        assert_eq!(
            sql_i64(&db, "SELECT COUNT(*) FROM pragma_table_info('compaction_snapshots') WHERE name = ?1", col),
            1,
            "{col}"
        );
    }
    assert_eq!(sql_i64(&db, "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1", "context_blobs"), 1);
    // Opening twice is a no-op.
    drop(db);
    let db = Database::open(&path).unwrap();

    let before: Vec<String> = compile(&db, "s1").into_iter().map(|(_, c)| c).collect();
    assert_eq!(before, vec!["old summary", "old turn 6"]);
    let out = restore(&db, "snap-old", &owner()).unwrap();
    assert!(out.legacy);
    assert_eq!(out.events_restored, 4);
    assert_eq!(out.blobs_verified, 0);
    let after: Vec<String> = compile(&db, "s1").into_iter().map(|(_, c)| c).collect();
    assert_eq!(after, vec!["old turn 1", "old turn 2", "old turn 3", "old turn 4", "old turn 6"]);

    // New compactions on the upgraded database use blobs.
    for i in 0..6 {
        msg(&db, "s1", i);
    }
    let res = force_compact(&db, "s1");
    assert!(!res.blob_ids.is_empty());
    restore(&db, &res.snapshot_id, &owner()).unwrap();
}

/// Run `f` while a second connection holds the database's write lock, which it
/// gives up shortly afterwards. A transaction that reads before it writes must
/// take the lock when it begins, so that it waits; begun without it, SQLite
/// refuses its first write at once.
fn while_another_connection_writes<T>(path: &std::path::Path, f: impl FnOnce() -> T) -> T {
    let other = rusqlite::Connection::open(path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let commit = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        other.execute_batch("COMMIT").unwrap();
    });
    let out = f();
    commit.join().unwrap();
    out
}

#[test]
fn compaction_waits_for_another_writer() {
    let (dir, db) = open();
    let sid = session(&db);
    for i in 0..8 {
        msg(&db, &sid, i);
    }
    let done = while_another_connection_writes(&dir.path().join("ctx.db"), || maybe_compact(&db, &sid, &opts(true)));
    assert_eq!(done.expect("compaction").expect("something to tuck away").events_compacted, 4);
}

#[test]
fn putting_back_waits_for_another_writer() {
    let (dir, db) = open();
    let sid = session(&db);
    for i in 0..8 {
        msg(&db, &sid, i);
    }
    force_compact(&db, &sid);
    // Pinned turns are left in place, so the next compaction starts with the
    // earlier summary: putting it back then reads before it writes.
    for ev in events(&db, &sid) {
        if ev.event_type == "message" && !ev.compacted {
            db.set_event_pinned(&ev.id, true).unwrap();
        }
    }
    for i in 8..16 {
        msg(&db, &sid, i);
    }
    let second = force_compact(&db, &sid);
    let back = while_another_connection_writes(&dir.path().join("ctx.db"), || restore(&db, &second.snapshot_id, &owner()));
    assert!(back.expect("put back").events_restored > 0);
}

#[test]
fn edit_summary_replaces_event_preserves_chain_and_undo_restores_originals() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let before = compile(&db, &sid);
    let res = force_compact(&db, &sid);
    let orig_sev = summary_event(&db, &sid, &res.snapshot_id);

    let edited = edit_compaction_summary(
        &db,
        &res.snapshot_id,
        Some(&sid),
        "Decision: keep SQLite\nOpen item: add retry backoff",
        &owner(),
    )
    .unwrap();
    assert_eq!(edited.snapshot_id, res.snapshot_id);
    assert_eq!(edited.session_id, sid);
    assert!(!edited.redacted);
    assert_ne!(edited.summary_event_id, orig_sev.id);

    let evs = events(&db, &sid);
    let old_after = evs.iter().find(|e| e.id == orig_sev.id).unwrap();
    let new_after = evs.iter().find(|e| e.id == edited.summary_event_id).unwrap();
    assert!(old_after.compacted, "original summary must be retired");
    assert!(!new_after.compacted, "edited summary must be active");
    assert_eq!(old_after.payload, orig_sev.payload, "original summary payload must never be mutated");
    assert_eq!(new_after.payload["edited"], true);
    assert_eq!(new_after.payload["replaces_summary_event_id"], orig_sev.id.as_str());
    assert_eq!(new_after.payload["summary"]["kind"], "owner_edited");
    assert_eq!(new_after.payload["blob_ids"], orig_sev.payload["blob_ids"]);
    assert_eq!(new_after.payload["digest"], orig_sev.payload["digest"]);

    let prompt: String = compile(&db, &sid).into_iter().map(|(_, c)| c).collect::<Vec<_>>().join("\n");
    assert!(prompt.contains("Decision: keep SQLite"), "{prompt}");
    assert!(prompt.contains("Open item: add retry backoff"), "{prompt}");
    db.with_conn(|c| Ok(verify_chain(c, &sid).map_err(|e| anyhow::anyhow!(e.to_string()))?)).unwrap();

    let out = restore(&db, &res.snapshot_id, &owner()).unwrap();
    assert_eq!(out.events_restored, res.events_compacted);
    assert_eq!(compile(&db, &sid), before, "undo after edit must restore originals byte-for-byte");
    assert!(events(&db, &sid).iter().find(|e| e.id == edited.summary_event_id).unwrap().compacted);
}

#[test]
fn edit_summary_twice_keeps_only_latest_active_and_undo_works() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let before = compile(&db, &sid);
    let res = force_compact(&db, &sid);
    let first = edit_compaction_summary(&db, &res.snapshot_id, None, "First draft", &owner()).unwrap();
    let second = edit_compaction_summary(&db, &res.snapshot_id, None, "Second final draft", &owner()).unwrap();

    let evs = events(&db, &sid);
    let active_summaries: Vec<_> = evs.iter().filter(|e| e.event_type == "compaction_summary" && !e.compacted).collect();
    assert_eq!(active_summaries.len(), 1);
    assert_eq!(active_summaries[0].id, second.summary_event_id);
    assert!(evs.iter().find(|e| e.id == first.summary_event_id).unwrap().compacted);
    db.with_conn(|c| Ok(verify_chain(c, &sid).map_err(|e| anyhow::anyhow!(e.to_string()))?)).unwrap();

    restore(&db, &res.snapshot_id, &owner()).unwrap();
    assert_eq!(compile(&db, &sid), before);
}

#[test]
fn edit_summary_subsequent_compaction_carries_edited_lines_and_blocks_old_edit() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let a = force_compact(&db, &sid);
    edit_compaction_summary(&db, &a.snapshot_id, None, "Carried decision: use WAL mode", &owner()).unwrap();

    for i in 10..20 {
        msg(&db, &sid, i);
    }
    let b = force_compact(&db, &sid);
    let lines = b.summary["lines"].as_array().unwrap();
    assert!(
        lines.iter().any(|l| l.as_str().unwrap_or("").contains("Carried decision: use WAL mode")),
        "expected carried edited line in {lines:?}"
    );
    assert_eq!(b.summary["kind"], "mixed");
    assert!(
        b.summary["method"].as_str().unwrap_or("").contains("owner-edited"),
        "expected mixed method metadata, got {:?}",
        b.summary["method"]
    );
    let b_sev = summary_event(&db, &sid, &b.snapshot_id);
    assert!(
        b_sev.payload["text"].as_str().unwrap_or("").contains("Mixed summary"),
        "expected mixed header in {:?}",
        b_sev.payload["text"]
    );
    let err = edit_compaction_summary(&db, &a.snapshot_id, None, "Too late", &owner()).unwrap_err();
    assert_eq!(conflict_code(err), "summary_not_active");
}

#[test]
fn edit_summary_redacts_multiline_pem_private_key() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let res = force_compact(&db, &sid);
    let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA0123456789abcdef\n9876543210fedcba\n-----END RSA PRIVATE KEY-----";
    let input = format!("Server note\n{pem}\nAfter key");

    let edited = edit_compaction_summary(&db, &res.snapshot_id, None, &input, &owner()).unwrap();
    assert!(edited.redacted, "expected redacted=true for multi-line PEM");
    assert!(!edited.text.contains("MIIEowIBAAKCAQEA0123456789abcdef"), "PEM body leaked: {}", edited.text);
    assert!(!edited.text.contains("9876543210fedcba"), "PEM body leaked: {}", edited.text);

    let sev = events(&db, &sid).into_iter().find(|e| e.id == edited.summary_event_id).unwrap();
    let stored_lines = sev.payload["summary"]["lines"].as_array().unwrap();
    for line in stored_lines {
        let s = line.as_str().unwrap();
        assert!(!s.contains("MIIEowIBAAKCAQEA0123456789abcdef"), "PEM leaked in summary.lines: {s}");
        assert!(!s.contains("9876543210fedcba"), "PEM leaked in summary.lines: {s}");
    }
}

#[test]
fn edit_summary_refuses_running_session_inside_transaction() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let res = force_compact(&db, &sid);
    db.with_conn(|c| Ok(c.execute("UPDATE sessions SET status = 'running' WHERE id = ?1", params![sid])?)).unwrap();
    let err = edit_compaction_summary(&db, &res.snapshot_id, None, "should fail", &owner()).unwrap_err();
    assert_eq!(conflict_code(err), "working");
}

#[test]
fn edit_summary_redacts_secrets_and_validates_inputs() {
    let (_d, db) = open();
    let sid = session(&db);
    for i in 0..10 {
        msg(&db, &sid, i);
    }
    let res = force_compact(&db, &sid);

    let edited = edit_compaction_summary(
        &db,
        &res.snapshot_id,
        None,
        &format!("Key used: {SECRET_ANT}\nNext step: deploy"),
        &owner(),
    )
    .unwrap();
    assert!(edited.redacted);
    assert!(!edited.text.contains(SECRET_ANT));
    assert!(edited.text.contains("[REDACTED_SECRET]"));
    let prompt: String = compile(&db, &sid).into_iter().map(|(_, c)| c).collect::<Vec<_>>().join("\n");
    assert!(!prompt.contains(SECRET_ANT));

    assert!(matches!(edit_compaction_summary(&db, &res.snapshot_id, None, "   \n\t ", &owner()), Err(ContextError::InvalidInput(_))));
    let too_big = "a".repeat(MAX_SUMMARY_EDIT_BYTES + 1);
    assert!(matches!(edit_compaction_summary(&db, &res.snapshot_id, None, &too_big, &owner()), Err(ContextError::InvalidInput(_))));
    assert!(matches!(edit_compaction_summary(&db, &res.snapshot_id, None, "ok", &agent(&sid)), Err(ContextError::Forbidden(_))));
    assert!(matches!(edit_compaction_summary(&db, "missing", None, "ok", &owner()), Err(ContextError::NotFound(_))));
    assert_eq!(
        conflict_code(edit_compaction_summary(&db, &res.snapshot_id, Some("other-session"), "ok", &owner()).unwrap_err()),
        "session_mismatch"
    );

    restore(&db, &res.snapshot_id, &owner()).unwrap();
    assert_eq!(
        conflict_code(edit_compaction_summary(&db, &res.snapshot_id, None, "after undo", &owner()).unwrap_err()),
        "already_undone"
    );
}

#[test]
fn summary_in_prompt_respects_limit_for_owner_edited_summary() {
    let lines: Vec<String> = (0..10).map(|i| format!("line {i}: {}", "x".repeat(20))).collect();
    let text = lines.join("\n");
    let payload = serde_json::json!({
        "summary": {
            "kind": "owner_edited",
            "method": SUMMARY_EDIT_METHOD,
            "lines": lines,
        }
    });
    let out = summary_in_prompt(&text, &payload, Some(SummaryLimit { bytes: 180, lines: 5 }));
    assert!(out.contains("earlier lines not listed here"), "{out}");
    assert!(out.contains("line 9:"), "{out}");
}
