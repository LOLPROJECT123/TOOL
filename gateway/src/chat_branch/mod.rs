//! `/branch` (#110): a copy of a chat that goes on by itself.
//!
//! The new chat and everything it holds are written in one transaction, so a
//! failure leaves no new chat. The copy has its own hash chain, its own stored
//! originals and its own tucked-away summaries. It has no costs: nothing that
//! records a request, a payment or an action is copied, and nothing is sent to
//! a model.

#[cfg(test)]
mod tests;

use crate::api::AppState;
use crate::db::{event_chain_hash, Database, SessionRecord};
use crate::principal::OwnerOnly;
use crate::runtime::offload::{range_digest, sha256_hex};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Longest name for a copy, in characters.
pub const NAME_MAX: usize = 200;

pub const BEING_ANSWERED: &str = "The message being answered was not copied.";
pub const NOTES_STAY: &str = "Notes kept only for the first chat stay there.";
pub const SKILLS_OFF: &str = "Skills are off in the copy. Turn on the ones you need.";

pub fn routes() -> Router<AppState> {
    Router::new().route("/sessions/{id}/branch", post(branch_handler))
}

#[derive(Debug, Default, Deserialize)]
pub struct BranchReq {
    /// How many of the chat's records to take, from the start. All when absent.
    pub fork_at_event_index: Option<usize>,
    /// The copy's name. "Branch of <title>" when absent or blank.
    pub label: Option<String>,
}

#[derive(Debug)]
struct Refusal(StatusCode, String);

impl From<rusqlite::Error> for Refusal {
    fn from(e: rusqlite::Error) -> Self {
        failed(e)
    }
}

impl From<serde_json::Error> for Refusal {
    fn from(e: serde_json::Error) -> Self {
        failed(e)
    }
}

fn failed(e: impl std::fmt::Display) -> Refusal {
    tracing::warn!(error = %e, "a chat could not be copied");
    Refusal(StatusCode::INTERNAL_SERVER_ERROR, "The chat could not be copied. Nothing was changed.".into())
}

fn answer(code: StatusCode, message: &str) -> Response {
    (code, Json(json!({ "error": message }))).into_response()
}

async fn branch_handler(
    _owner: OwnerOnly,
    State(state): State<AppState>,
    Path(parent_id): Path<String>,
    Json(req): Json<BranchReq>,
) -> Response {
    // A send holds this while it stores its message and starts its reply, so a
    // turn that begins now is either wholly there or not there at all.
    let gate = crate::chat_queue::lock(&state, &parent_id).await;
    let working = state.agents.runs.is_working(&parent_id);
    let done = tokio::task::spawn_blocking(move || {
        let copy = copy_chat(&state.db, &parent_id, &req, working, gate)?;
        if let Ok(mut list) = state.engine.session_branches.write() {
            list.push(crate::harness_engine::SessionBranch {
                branch_id: copy.session.id.clone(),
                parent_session_id: parent_id.clone(),
                fork_at_event_index: copy.copied_through as usize,
                label: copy.session.title.clone(),
                created_at: copy.session.created_at.clone(),
            });
        }
        Ok::<_, Refusal>((parent_id, copy))
    })
    .await;
    match done {
        Ok(Ok((parent_id, c))) => (
            StatusCode::CREATED,
            Json(json!({
                "branch_id": c.session.id,
                "parent_session_id": parent_id,
                "fork_at_event_index": c.copied_through,
                "label": c.session.title,
                "created_at": c.session.created_at,
                "session": c.session,
                "left_out": c.left_out,
                "notes": c.notes,
            })),
        )
            .into_response(),
        Ok(Err(Refusal(code, message))) => answer(code, &message),
        Err(e) => {
            let Refusal(code, message) = failed(e);
            answer(code, &message)
        }
    }
}

struct Copied {
    session: SessionRecord,
    /// The last record number that was copied.
    copied_through: i64,
    left_out: usize,
    notes: Vec<String>,
}

struct Event {
    id: String,
    seq: i64,
    ts: String,
    actor_kind: String,
    actor_id: String,
    event_type: String,
    payload_json: String,
    pinned: bool,
    compacted: bool,
    hash: String,
    prev_hash: String,
}

struct Snapshot {
    old_id: String,
    new_id: String,
    undone: bool,
    /// (old event id, record number, old blob id)
    members: Vec<(String, i64, String)>,
}

/// The name the owner typed, or "Branch of <title>".
fn name_for(label: Option<&str>, parent_title: &str) -> Result<String, Refusal> {
    let hidden = |all: &[char], i: usize| {
        let c = all[i];
        c.is_control() || (crate::skill_packs::scan::is_hidden_char(c) && !crate::commands::own::part_of_emoji(all, i))
    };
    let typed = label.map(str::trim).unwrap_or("");
    if !typed.is_empty() {
        let all: Vec<char> = typed.chars().collect();
        if all.len() > NAME_MAX {
            return Err(Refusal(StatusCode::BAD_REQUEST, format!("A chat name has at most {NAME_MAX} characters.")));
        }
        if let Some(i) = (0..all.len()).find(|&i| hidden(&all, i)) {
            return Err(Refusal(
                StatusCode::BAD_REQUEST,
                format!(
                    "The name has a hidden, control or direction-changing character (U+{:04X}). Remove it and try again.",
                    all[i] as u32
                ),
            ));
        }
        return Ok(typed.to_string());
    }
    let all: Vec<char> = parent_title.chars().collect();
    let title: String = (0..all.len()).filter(|&i| !hidden(&all, i)).map(|i| all[i]).collect();
    Ok(format!("Branch of {title}").chars().take(NAME_MAX).collect())
}

fn read_events(c: &Connection, sid: &str) -> Result<Vec<Event>, Refusal> {
    let mut stmt = c.prepare(
        "SELECT id, seq, ts, actor_kind, actor_id, event_type, payload_json, pinned, compacted, hash, prev_hash
         FROM events WHERE session_id = ?1 ORDER BY seq ASC",
    )?;
    let rows = stmt
        .query_map(params![sid], |r| {
            Ok(Event {
                id: r.get(0)?,
                seq: r.get(1)?,
                ts: r.get(2)?,
                actor_kind: r.get(3)?,
                actor_id: r.get(4)?,
                event_type: r.get(5)?,
                payload_json: r.get(6)?,
                pinned: r.get::<_, i64>(7)? != 0,
                compacted: r.get::<_, i64>(8)? != 0,
                hash: r.get(9)?,
                prev_hash: r.get(10)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // The copy gets a chain of its own, which must not vouch for a log that
    // does not check out.
    let mut prev = "GENESIS";
    for e in &rows {
        if e.prev_hash != prev || event_chain_hash(&e.prev_hash, sid, e.seq, &e.event_type, &e.payload_json) != e.hash {
            return Err(Refusal(
                StatusCode::CONFLICT,
                format!("This chat's log does not check out at record #{}, so it was not copied.", e.seq),
            ));
        }
        prev = &e.hash;
    }
    Ok(rows)
}

/// Which of the records go into the copy, by position, and whether a turn that
/// is being answered was held back.
fn choose(events: &[Event], upto: usize, answering: bool) -> (Vec<usize>, usize, bool) {
    let message = |e: &Event, who: &str| e.event_type == "message" && e.actor_kind == who;
    let unanswered = answering
        .then(|| events.iter().rposition(|e| message(e, "user")))
        .flatten()
        .filter(|&u| !events[u..].iter().any(|e| message(e, "assistant")));
    let mut take = Vec::new();
    let mut left_out = 0;
    let mut held_back = false;
    for (i, e) in events.iter().enumerate().take(upto) {
        // The turn being answered: its message and what belongs to it.
        let of_that_turn = unanswered.is_some_and(|u| i >= u);
        match e.event_type.as_str() {
            "compaction_summary" | "context_restored" => take.push(i),
            "message" | "tool_output" if of_that_turn => held_back = true,
            "message" | "tool_output" => take.push(i),
            // An answer to a question card belongs to the card, in the first chat.
            "inbox_answer" => {}
            // A kind this version does not know stays, and the owner is told.
            _ => left_out += 1,
        }
    }
    (take, left_out, held_back)
}

/// The stored fields of a message or tool result that a copy carries. Costs and
/// speeds, queue entries and the mark for stored reasoning stay behind.
fn plain_payload(event_type: &str, old: &Value) -> Value {
    let keys: &[&str] = match event_type {
        "tool_output" => &["text", "tool"],
        _ => &["text", "provider", "model", "stopped_early", "cut_off"],
    };
    let mut out = Map::new();
    for k in keys {
        if let Some(v) = old.get(*k) {
            out.insert((*k).to_string(), v.clone());
        }
    }
    if old["metrics"]["cut_off"] == Value::Bool(true) {
        out.insert("cut_off".into(), Value::Bool(true));
    }
    Value::Object(out)
}

/// The chat's lock is let go as soon as the database is held: nothing can be
/// written to the chat from then on, and a send or Stop need not queue behind
/// the whole copy for the lock.
fn copy_chat(
    db: &Database,
    parent_id: &str,
    req: &BranchReq,
    working: bool,
    gate: tokio::sync::OwnedMutexGuard<()>,
) -> Result<Copied, Refusal> {
    db.with_conn(|conn| {
        drop(gate);
        Ok(copy_on(conn, parent_id, req, working))
    })
    .map_err(failed)?
}

fn copy_on(conn: &Connection, parent_id: &str, req: &BranchReq, working: bool) -> Result<Copied, Refusal> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    // Everything about the first chat is read inside the transaction.
    let parent = tx
        .query_row(
            "SELECT title, workspace_id, privacy_class, model_id, provider, efficiency_mode, explanation_level,
                    runtime_adapter, status FROM sessions WHERE id = ?1",
            params![parent_id],
            |r| {
                Ok(SessionRecord {
                    id: String::new(),
                    title: r.get(0)?,
                    workspace_id: r.get(1)?,
                    privacy_class: r.get(2)?,
                    model_id: r.get(3)?,
                    provider: r.get(4)?,
                    efficiency_mode: r.get(5)?,
                    explanation_level: r.get(6)?,
                    runtime_adapter: r.get(7)?,
                    status: r.get(8)?,
                    created_at: String::new(),
                    updated_at: String::new(),
                })
            },
        )
        .optional()?
        .ok_or_else(|| Refusal(StatusCode::NOT_FOUND, "That chat was not found.".into()))?;
    let answering = working || parent.status == "running";
    let now = Utc::now().to_rfc3339();
    let session = SessionRecord {
        id: Uuid::new_v4().to_string(),
        title: name_for(req.label.as_deref(), &parent.title)?,
        privacy_class: crate::privacy::normalize(&parent.privacy_class).to_string(),
        status: "idle".into(),
        created_at: now.clone(),
        updated_at: now.clone(),
        ..parent
    };

    let events = read_events(&tx, parent_id)?;
    let upto = req.fork_at_event_index.unwrap_or(events.len());
    if upto > events.len() {
        return Err(Refusal(
            StatusCode::BAD_REQUEST,
            format!("That place is past the end of the chat, which has {} records.", events.len()),
        ));
    }
    if events.get(upto).is_some_and(|e| e.event_type == "tool_output") {
        return Err(Refusal(
            StatusCode::BAD_REQUEST,
            "Branching there would part a message from its tool results.".into(),
        ));
    }
    let (take, left_out, held_back) = choose(&events, upto, answering);

    tx.execute(
        "INSERT INTO sessions (id, title, workspace_id, privacy_class, model_id, provider, efficiency_mode,
                               explanation_level, runtime_adapter, status, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
        params![
            session.id,
            session.title,
            session.workspace_id,
            session.privacy_class,
            session.model_id,
            session.provider,
            session.efficiency_mode,
            session.explanation_level,
            session.runtime_adapter,
            session.status,
            now
        ],
    )?;
    copy_events(&tx, parent_id, &session.id, &events, &take)?;
    copy_settings(&tx, parent_id, &session.id)?;

    let mut notes = Vec::new();
    if held_back {
        notes.push(BEING_ANSWERED.to_string());
    }
    if left_out > 0 {
        let what = if left_out == 1 { "record" } else { "records" };
        notes.push(format!("{left_out} {what} of an unknown kind stayed in the first chat."));
    }
    let has_notes: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM memory_items WHERE scope_kind = 'session' AND scope_id = ?1)",
        params![parent_id],
        |r| r.get(0),
    )?;
    if has_notes {
        notes.push(NOTES_STAY.to_string());
    }
    let had_skills: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM skill_pack_sessions WHERE session_id = ?1)",
        params![parent_id],
        |r| r.get(0),
    )?;
    if had_skills {
        notes.push(SKILLS_OFF.to_string());
    }
    let copied_through = take.last().map(|&i| events[i].seq).unwrap_or(0);
    tx.commit()?;
    Ok(Copied { session, copied_through, left_out, notes })
}

/// The tucked-away summaries that come along whole: the summary record and every
/// record it lists are in the copy.
fn snapshots(c: &Connection, parent_id: &str, events: &[Event], take: &[usize]) -> Result<HashMap<String, Snapshot>, Refusal> {
    let taken: HashSet<&str> = take.iter().map(|&i| events[i].id.as_str()).collect();
    let mut out = HashMap::new();
    for &i in take {
        if events[i].event_type != "compaction_summary" {
            continue;
        }
        let payload: Value = serde_json::from_str(&events[i].payload_json)?;
        let Some(old_id) = payload["snapshot_id"].as_str() else { continue };
        let undone: Option<i64> = c
            .query_row(
                "SELECT undone FROM compaction_snapshots WHERE id = ?1 AND session_id = ?2",
                params![old_id, parent_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(undone) = undone else { continue };
        let members = c
            .prepare("SELECT event_id, seq, blob_id FROM compaction_members WHERE snapshot_id = ?1 ORDER BY seq ASC")?
            .query_map(params![old_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if members.iter().all(|m| taken.contains(m.0.as_str())) {
            let snap = Snapshot { old_id: old_id.to_string(), new_id: Uuid::new_v4().to_string(), undone: undone != 0, members };
            out.insert(snap.old_id.clone(), snap);
        }
    }
    Ok(out)
}

fn copy_events(c: &Connection, parent_id: &str, new_id: &str, events: &[Event], take: &[usize]) -> Result<(), Refusal> {
    let snaps = snapshots(c, parent_id, events, take)?;
    let tucked: HashSet<&str> =
        snaps.values().filter(|s| !s.undone).flat_map(|s| s.members.iter().map(|m| m.0.as_str())).collect();
    // Records that any tucking-away of the first chat lists.
    let listed: HashSet<String> = c
        .prepare(
            "SELECT m.event_id FROM compaction_members m JOIN compaction_snapshots s ON s.id = m.snapshot_id
             WHERE s.session_id = ?1",
        )?
        .query_map(params![parent_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let stored: HashMap<String, String> = c
        .prepare("SELECT event_id, id FROM context_blobs WHERE session_id = ?1")?
        .query_map(params![parent_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    // For tuckings-away from before records were listed one by one.
    let mut covered_through = 0;
    for &i in take {
        let e = &events[i];
        if e.event_type == "compaction_summary" && !e.compacted {
            let payload: Value = serde_json::from_str(&e.payload_json)?;
            covered_through = covered_through.max(payload["through_seq"].as_i64().unwrap_or(0));
        }
    }

    // For each snapshot carried over, only its last compaction_summary event in
    // `take` is the effective summary row attached to the new snapshot.
    let mut last_summary_pos: HashMap<String, usize> = HashMap::new();
    for &i in take {
        if events[i].event_type == "compaction_summary" {
            let payload: Value = serde_json::from_str(&events[i].payload_json)?;
            if let Some(old_id) = payload["snapshot_id"].as_str() {
                if snaps.contains_key(old_id) {
                    last_summary_pos.insert(old_id.to_string(), i);
                }
            }
        }
    }

    let mut new_events: HashMap<&str, String> = HashMap::new();
    let mut new_blobs: HashMap<String, (String, String)> = HashMap::new(); // old id -> (new id, sha256)
    let mut prev = "GENESIS".to_string();
    for &i in take {
        let e = &events[i];
        let id = Uuid::new_v4().to_string();
        let old: Value = serde_json::from_str(&e.payload_json)?;
        let mut snapshot: Option<&Snapshot> = None;
        let mut is_superseded = false;
        let payload = match e.event_type.as_str() {
            "compaction_summary" | "context_restored" => {
                let mut p = old.clone();
                let found = if e.event_type == "compaction_summary" {
                    let sid = old["snapshot_id"].as_str();
                    let is_last = sid.and_then(|s| last_summary_pos.get(s)).is_some_and(|&pos| pos == i);
                    if sid.and_then(|s| last_summary_pos.get(s)).is_some() && !is_last {
                        is_superseded = true;
                    }
                    sid.filter(|_| is_last).and_then(|s| snaps.get(s))
                } else {
                    old["snapshot_id"].as_str().and_then(|s| snaps.get(s))
                };
                if let Some(o) = p.as_object_mut() {
                    match found {
                        Some(s) => {
                            o.insert("snapshot_id".into(), json!(s.new_id));
                        }
                        // Nothing to put back, so nothing to offer it on.
                        None => {
                            o.remove("snapshot_id");
                        }
                    }
                    if e.event_type == "compaction_summary" {
                        let moved: Option<Vec<&(String, String)>> = old["blob_ids"]
                            .as_array()
                            .and_then(|a| a.iter().map(|b| b.as_str().and_then(|b| new_blobs.get(b))).collect());
                        match moved.filter(|_| found.is_some()) {
                            Some(moved) => {
                                o.insert("blob_ids".into(), json!(moved.iter().map(|b| &b.0).collect::<Vec<_>>()));
                                let shas: Vec<String> = moved.iter().map(|b| b.1.clone()).collect();
                                o.insert("digest".into(), json!(range_digest(&shas)));
                            }
                            None => {
                                o.remove("blob_ids");
                                o.remove("digest");
                            }
                        }
                        snapshot = found;
                    }
                }
                p
            }
            other => plain_payload(other, &old),
        };
        let payload_json = serde_json::to_string(&payload)?;
        let hash = event_chain_hash(&prev, new_id, e.seq, &e.event_type, &payload_json);
        let compacted = if is_superseded {
            true
        } else if snapshot.is_some() {
            tucked.contains(e.id.as_str()) || snapshot.is_some_and(|s| s.undone)
        } else {
            tucked.contains(e.id.as_str())
                || (e.compacted
                    && !listed.contains(&e.id)
                    && (e.seq <= covered_through || e.event_type == "compaction_summary"))
        };
        c.prepare_cached(
            "INSERT INTO events (id, session_id, seq, ts, actor_kind, actor_id, event_type, payload_json, pinned, compacted, hash, prev_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?
        .execute(params![
            id,
            new_id,
            e.seq,
            e.ts,
            e.actor_kind,
            e.actor_id,
            e.event_type,
            payload_json,
            e.pinned as i64,
            compacted as i64,
            hash,
            prev
        ])?;
        prev = hash;

        if let Some(old_blob) = stored.get(&e.id) {
            let blob = Uuid::new_v4().to_string();
            let sha = sha256_hex(payload_json.as_bytes());
            c.prepare_cached(
                "INSERT INTO context_blobs (id, session_id, event_id, seq, sha256, size, body, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?
            .execute(params![
                blob,
                new_id,
                id,
                e.seq,
                sha,
                payload_json.len() as i64,
                payload_json.as_bytes(),
                Utc::now().to_rfc3339()
            ])?;
            new_blobs.insert(old_blob.clone(), (blob, sha));
        }

        if let Some(s) = snapshot {
            c.execute(
                "INSERT INTO compaction_snapshots (id, session_id, through_seq, summary_json, undone, created_at,
                                                   format, from_seq, summary_event_id, restored_at, restored_by)
                 SELECT ?1, ?2, through_seq, summary_json, undone, created_at, format, from_seq, ?3, restored_at, restored_by
                 FROM compaction_snapshots WHERE id = ?4",
                params![s.new_id, new_id, id, s.old_id],
            )?;
            for (event_id, seq, blob_id) in &s.members {
                let (Some(event), Some(blob)) = (new_events.get(event_id.as_str()), new_blobs.get(blob_id)) else {
                    return Err(failed("a tucked-away record has no stored copy"));
                };
                c.prepare_cached(
                    "INSERT INTO compaction_members (snapshot_id, event_id, seq, blob_id) VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![s.new_id, event, seq, blob.0])?;
            }
        }
        new_events.insert(e.id.as_str(), id);
    }
    Ok(())
}

/// What the owner set for this one chat.
fn copy_settings(c: &Connection, parent_id: &str, new_id: &str) -> Result<(), Refusal> {
    // Automatic compaction, and its pause. Its table is made when first read.
    crate::autocompact::store::effective(c, parent_id).map_err(failed)?;
    c.execute(
        "INSERT INTO autocompact_settings (session_id, enabled, limit_tokens, paused)
         SELECT ?2, enabled, limit_tokens, paused FROM autocompact_settings WHERE session_id = ?1",
        params![parent_id, new_id],
    )?;
    // Skills are not turned on in the copy: a branched chat starts with them off.

    // The strictest privacy the first chat was ever sent with.
    c.execute(
        "INSERT INTO memory_chat_privacy (session_id, class, updated_at)
         SELECT ?2, class, updated_at FROM memory_chat_privacy WHERE session_id = ?1",
        params![parent_id, new_id],
    )?;
    // The model chosen for this chat.
    c.execute(
        "INSERT INTO settings (key, value_json, pinned, updated_at)
         SELECT 'model_picker.pin.' || ?2, value_json, pinned, updated_at FROM settings
         WHERE key = 'model_picker.pin.' || ?1",
        params![parent_id, new_id],
    )?;
    Ok(())
}
