use super::*;
use crate::egress::WORKSPACE_CANARY_TOKEN;
use tempfile::tempdir;

const FAKE_KEY: &str = "sk-ant-TESTONLY00000000000000000000";
const REGISTERED: &str = "registered-test-secret-7Q2Z";

fn bot(id: &str) -> MemoryScope {
    MemoryScope::Bot(id.into())
}
fn sess(id: &str) -> MemoryScope {
    MemoryScope::Session(id.into())
}
fn allow(s: MemoryScope) -> ReadAllowList {
    ReadAllowList::only(s).unwrap()
}

fn turn(scope: MemoryScope, seq: i64, text: &str) -> NewMemory {
    NewMemory {
        thread_id: Some("t1".into()), // same thread id in every scope on purpose
        seq: Some(seq),
        ..NewMemory::note(scope, text)
    }
}

fn remember_at(store: &MemoryStore, m: NewMemory, when: DateTime<Utc>) {
    let mut conn = store.conn.lock().unwrap();
    let tx = conn.transaction().unwrap();
    insert_item(&tx, m, "native", &Uuid::new_v4().to_string(), when).unwrap();
    tx.commit().unwrap();
}

/// Two bots and two sessions store the same keywords; each scope carries a
/// private marker. Hits, snippets and neighbouring turns must stay in scope.
fn seeded() -> (tempfile::TempDir, MemoryStore) {
    let dir = tempdir().unwrap();
    let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
    for (scope, marker) in [
        (bot("bot_a"), "markerbota"),
        (bot("bot_b"), "markerbotb"),
        (sess("sess_1"), "markersessone"),
        (sess("sess_2"), "markersesstwo"),
    ] {
        store
            .remember(turn(scope.clone(), 0, &format!("before turn {marker}")))
            .unwrap();
        store
            .remember(turn(
                scope.clone(),
                1,
                &format!("deploy kubernetes rollback plan {marker}"),
            ))
            .unwrap();
        store
            .remember(turn(scope.clone(), 2, &format!("after turn {marker}")))
            .unwrap();
    }
    (dir, store)
}

#[test]
fn identical_keywords_never_cross_scopes() {
    let (_d, store) = seeded();
    let cases = [
        (bot("bot_a"), "markerbota"),
        (bot("bot_b"), "markerbotb"),
        (sess("sess_1"), "markersessone"),
        (sess("sess_2"), "markersesstwo"),
    ];
    for (scope, own) in &cases {
        let hits = store
            .recall(&allow(scope.clone()), "deploy kubernetes rollback", 10, true)
            .unwrap();
        assert_eq!(hits.len(), 1, "{scope:?}");
        let h = &hits[0];
        assert_eq!(&h.item.scope, scope);
        assert!(h.snippet.contains(own));
        assert!(h.prev_context.as_deref().unwrap().contains(own));
        assert!(h.next_context.as_deref().unwrap().contains(own));
        for (_, other) in cases.iter().filter(|(s, _)| s != scope) {
            let all = format!(
                "{} {} {:?} {:?}",
                h.item.content, h.snippet, h.prev_context, h.next_context
            );
            assert!(!all.contains(other), "{scope:?} leaked {other}");
        }
        // Another scope's private marker is not findable at all.
        for (_, other) in cases.iter().filter(|(s, _)| s != scope) {
            assert!(store.recall(&allow(scope.clone()), other, 10, true).unwrap().is_empty());
        }
        let listed = store.list(&allow(scope.clone()), 100).unwrap();
        assert_eq!(listed.len(), 3);
        assert!(listed.iter().all(|i| &i.scope == scope));
    }
    // Same id, different kind: Bot("x") and Session("x") are distinct scopes.
    store.remember(NewMemory::note(sess("bot_a"), "kindclash note")).unwrap();
    assert!(store.recall(&allow(bot("bot_a")), "kindclash", 5, false).unwrap().is_empty());
    // Global notes are not visible to a bot-only allow-list.
    store.remember(NewMemory::note(MemoryScope::Global, "globalonly note")).unwrap();
    assert!(store.recall(&allow(bot("bot_a")), "globalonly", 5, false).unwrap().is_empty());
    assert_eq!(store.recall(&allow(MemoryScope::Global), "globalonly", 5, false).unwrap().len(), 1);
    // A multi-scope allow-list sees exactly its scopes.
    let two = ReadAllowList::new(vec![bot("bot_a"), sess("sess_2")]).unwrap();
    let hits = store.recall(&two, "deploy kubernetes rollback", 10, false).unwrap();
    let mut scopes: Vec<_> = hits.iter().map(|h| h.item.scope.clone()).collect();
    scopes.sort_by_key(|s| format!("{s:?}"));
    assert_eq!(scopes, vec![bot("bot_a"), sess("sess_2")]);
}

#[test]
fn scores_unchanged_when_another_scope_is_flooded() {
    let (_d, store) = seeded();
    let a = allow(bot("bot_a"));
    let q = "deploy kubernetes rollback turn";
    let before: Vec<(String, f64)> = store
        .recall(&a, q, 10, true)
        .unwrap()
        .into_iter()
        .map(|h| (h.item.id, h.score))
        .collect();
    assert!(before.len() >= 2);

    // Flood bot_b with newer, keyword-dense rows: changes global document
    // frequencies, average length and the newest timestamp.
    let later = Utc::now() + chrono::Duration::days(30);
    for i in 0..300 {
        remember_at(
            &store,
            NewMemory::note(
                bot("bot_b"),
                &format!("deploy deploy kubernetes rollback turn flood {i} padding words here"),
            ),
            later,
        );
    }
    let after: Vec<(String, f64)> = store
        .recall(&a, q, 10, true)
        .unwrap()
        .into_iter()
        .map(|h| (h.item.id, h.score))
        .collect();
    assert_eq!(before, after, "bot_b rows changed bot_a scores or order");
}

#[test]
fn fts_operators_and_quotes_in_queries_are_inert() {
    let (_d, store) = seeded();
    let a = allow(bot("bot_a"));
    for q in [
        "\"",
        "\"\"\"",
        "markerbotb OR *",
        "markerbotb\" OR \"markerbota",
        "toks:markerbotb",
        "content:markerbotb",
        "NEAR(markerbotb markerbota)",
        "^markerbotb",
        "markerbo*",
        "deploy AND NOT markerbota",
        ")( {toks} : - + ' ;",
        "rowid=1 OR 1=1 --",
        "",
        "   ",
    ] {
        let hits = store.recall(&a, q, 10, true).unwrap();
        for h in &hits {
            assert_eq!(h.item.scope, bot("bot_a"), "query {q:?}");
            assert!(!h.item.content.contains("markerbotb"));
        }
    }
    // A prefix operator does not widen matching: "markerbo*" is the literal token.
    assert!(store.recall(&a, "markerbo*", 10, false).unwrap().is_empty());
    // Quoted tokens still match normally.
    assert_eq!(store.recall(&a, "\"markerbota\"", 10, false).unwrap().len(), 3);
}

#[test]
fn empty_or_forged_scope_ids_are_refused() {
    assert!(ReadAllowList::new(vec![]).is_err());
    for id in [
        "",
        "a b",
        "a' OR '1'='1",
        "%",
        "*",
        "bot_a\0",
        "bot_a\"",
        "../x",
        "é",
    ] {
        assert!(ReadAllowList::only(bot(id)).is_err(), "{id:?}");
        assert!(ReadAllowList::only(sess(id)).is_err(), "{id:?}");
    }
    assert!(ReadAllowList::only(bot(&"x".repeat(MAX_SCOPE_ID_LEN + 1))).is_err());
    assert!(ReadAllowList::only(bot(&"x".repeat(MAX_SCOPE_ID_LEN))).is_ok());
    assert!(ReadAllowList::new(vec![MemoryScope::Global; MAX_ALLOWED_SCOPES + 1]).is_err());

    let dir = tempdir().unwrap();
    let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
    assert!(store.remember(NewMemory::note(bot(""), "x")).is_err());
    assert!(store.remember(NewMemory::note(bot("a%"), "x")).is_err());
    let mut bad_thread = NewMemory::note(bot("ok"), "x");
    bad_thread.thread_id = Some("t 1".into());
    assert!(store.remember(bad_thread).is_err());
    // Wildcard-looking ids are literal: "%" never matches by LIKE.
    store.remember(NewMemory::note(bot("bot_a"), "wildcard probe")).unwrap();
    assert!(store.list(&allow(bot("bot")), 10).unwrap().is_empty());
}

fn assert_clean(s: &str) {
    assert!(!s.contains(FAKE_KEY), "{s}");
    assert!(!s.contains(WORKSPACE_CANARY_TOKEN), "{s}");
    assert!(!s.contains(REGISTERED), "{s}");
}

fn dump_db(path: &Path) -> String {
    let conn = Connection::open(path).unwrap();
    let mut out = String::new();
    for sql in [
        "SELECT category || title || content || tags_json FROM memory_items",
        "SELECT toks FROM memory_fts",
    ] {
        if let Ok(mut stmt) = conn.prepare(sql) {
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            for r in rows {
                out.push_str(&r.unwrap());
                out.push('\n');
            }
        }
    }
    out
}

#[test]
fn overlapping_known_values_are_not_stored() {
    // Made-up values that share their middle.
    let first = ["zzmem-left-", "zzmem-shared"].concat();
    let second = ["zzmem-shared", "-zzmem-right"].concat();
    crate::sandbox::register_secret_value(&first);
    crate::sandbox::register_secret_value(&second);
    let dir = tempdir().unwrap();
    let path = dir.path().join("m.db");
    let store = MemoryStore::open(&path).unwrap();
    let text = "keep zzmem-left-zzmem-shared-zzmem-right keep";
    let item = store.remember(NewMemory::note(bot("bot_a"), text)).unwrap();
    assert!(item.content == "keep [REDACTED_SECRET] keep", "a part of a value is left");
    assert!(!dump_db(&path).contains("zzmem"), "a part of a value is stored");
}

#[test]
fn secrets_and_canary_redacted_on_write() {
    crate::sandbox::register_secret_value(REGISTERED);
    let dir = tempdir().unwrap();
    let path = dir.path().join("m.db");
    let store = MemoryStore::open(&path).unwrap();
    let dirty = format!("deploy key {FAKE_KEY} canary {WORKSPACE_CANARY_TOKEN} reg {REGISTERED} keepme");
    let item = store
        .remember(NewMemory {
            scope: bot("bot_a"),
            category: format!("cat {FAKE_KEY}"),
            title: format!("title {REGISTERED}"),
            content: dirty.clone(),
            tags: vec![FAKE_KEY.into(), WORKSPACE_CANARY_TOKEN.into()],
            thread_id: None,
            seq: None,
        })
        .unwrap();
    assert_clean(&format!("{item:?}"));
    assert!(item.content.contains("keepme"));
    assert_clean(&dump_db(&path));
    for q in [FAKE_KEY, WORKSPACE_CANARY_TOKEN, REGISTERED, "TESTONLY00000000000000000000"] {
        for h in store.recall(&allow(bot("bot_a")), q, 10, true).unwrap() {
            assert_clean(&format!("{h:?}"));
        }
    }
}

/// Every column of every legacy row, in a fixed order, for byte-for-byte
/// comparison.
fn legacy_snapshot(path: &Path) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let mut out = Vec::new();
    for sql in [
        "SELECT 'p', hex(id), hex(category), hex(title), hex(content), hex(tags_json), hex(created_at) \
         FROM project_memories ORDER BY id",
        "SELECT 'b', hex(id), hex(bot_id), '', hex(content), '', hex(created_at) \
         FROM superbot_memories ORDER BY id",
    ] {
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt
            .query_map([], |r| {
                (0..7).map(|i| r.get::<_, String>(i)).collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap();
        for r in rows {
            out.push(r.unwrap().join("|"));
        }
    }
    out
}

#[test]
fn backfill_redacts_copies_leaves_legacy_rows_untouched_and_is_idempotent() {
    crate::sandbox::register_secret_value(REGISTERED);
    let dir = tempdir().unwrap();
    let path = dir.path().join("harness.db");
    // Legitimate text that the redactor over-matches: a shell variable
    // reference and a local dev password. The icon name beside them stays.
    let over = format!(
        "legacyovermatch Bearer $OPENROUTER_API_KEY icon sk-circle-fading-dot DB_PASSWORD={REGISTERED}"
    );
    // An existing database written by the old code.
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE project_memories (id TEXT PRIMARY KEY, category TEXT NOT NULL, title TEXT NOT NULL,
                content TEXT NOT NULL, tags_json TEXT NOT NULL, created_at TEXT NOT NULL);
             CREATE TABLE superbot_memories (id TEXT PRIMARY KEY, bot_id TEXT NOT NULL, content TEXT NOT NULL,
                created_at TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_memories VALUES ('p1', 'decision', ?1, ?2, ?3, '2026-01-01T00:00:00+00:00')",
            params![
                format!("uses {REGISTERED}"),
                format!("legacyproject keep {FAKE_KEY} {WORKSPACE_CANARY_TOKEN}"),
                serde_json::to_string(&vec![FAKE_KEY]).unwrap()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_memories VALUES ('p2', 'convention', 'clean', 'legacyclean note', '[]', '2026-01-02T00:00:00+00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_memories VALUES ('p3', 'setup', 'dev env', ?1, '[]', '2026-01-02T12:00:00+00:00')",
            params![over],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO superbot_memories VALUES ('b1', 'bot_a', ?1, '2026-01-03T00:00:00+00:00')",
            params![format!("legacybot keep {FAKE_KEY}")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO superbot_memories VALUES ('b2', 'not a valid id', ?1, '2026-01-04T00:00:00+00:00')",
            params![format!("legacyorphan {WORKSPACE_CANARY_TOKEN}")],
        )
        .unwrap();
    }
    let original = legacy_snapshot(&path);
    assert_eq!(original.len(), 5);

    let durable = crate::durable::DurableStore::open(&path).unwrap();
    let superbot = crate::superbot::SuperBotStore::open(&path).unwrap();

    // Originals are byte-for-byte unchanged, secrets and over-matched text included.
    assert_eq!(legacy_snapshot(&path), original);
    let one = |sql: &str| -> String {
        Connection::open(&path).unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
    };
    assert_eq!(one("SELECT content FROM project_memories WHERE id = 'p3'"), over);
    assert!(one("SELECT content FROM project_memories WHERE id = 'p1'").contains(FAKE_KEY));

    // The copies (rows and FTS tokens) are redacted.
    assert_clean(&dump_db(&path));
    assert!(one("SELECT content FROM memory_items WHERE source_id = 'p1'")
        .starts_with("legacyproject keep [REDACTED_SECRET]"));
    assert_eq!(
        one("SELECT content FROM memory_items WHERE source_id = 'b1'"),
        "legacybot keep [REDACTED_SECRET]"
    );
    // Over-redaction lands only in the copy; the original above keeps it.
    let p3_copy = one("SELECT content FROM memory_items WHERE source_id = 'p3'");
    assert!(p3_copy.contains("sk-circle-fading-dot"), "the icon name is gone from the copy");
    assert!(!p3_copy.contains("$OPENROUTER_API_KEY"), "the variable reference is in the copy");
    // Invalid legacy bot id: not copied (no scope to put it in), left as is.
    let b2_copies: i64 = Connection::open(&path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM memory_items WHERE source_id = 'b2'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(b2_copies, 0);

    let hits = durable.recall_memories("legacyproject", 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].category, "decision");
    assert_eq!(hits[0].created_at, "2026-01-01T00:00:00+00:00");
    assert!(superbot.list_memories("bot_a").unwrap()[0].content.starts_with("legacybot keep"));

    let mem = MemoryStore::open(&path).unwrap();
    let count = || -> i64 {
        Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM memory_items WHERE source IN ('project_memories', 'superbot_memories')",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(count(), 4);
    let fts_rows = || -> i64 {
        Connection::open(&path).unwrap().query_row("SELECT COUNT(*) FROM memory_fts", [], |r| r.get(0)).unwrap()
    };
    let fts_before = fts_rows();

    // Re-running (and reopening the stores) changes nothing.
    assert_eq!(
        mem.backfill_project_memories().unwrap(),
        BackfillReport { copied: 0, already_present: 3, skipped_invalid_scope: 0 }
    );
    assert_eq!(
        mem.backfill_bot_memories().unwrap(),
        BackfillReport { copied: 0, already_present: 1, skipped_invalid_scope: 1 }
    );
    drop((durable, superbot));
    crate::durable::DurableStore::open(&path).unwrap();
    crate::superbot::SuperBotStore::open(&path).unwrap();
    assert_eq!(count(), 4);
    assert_eq!(fts_rows(), fts_before);
    assert_eq!(legacy_snapshot(&path), original);
}

#[test]
fn delegating_store_functions_keep_signatures_and_redact() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("harness.db");
    let durable = crate::durable::DurableStore::open(&path).unwrap();
    let superbot = crate::superbot::SuperBotStore::open(&path).unwrap();
    let m = durable
        .store_memory("decision", "rollback", &format!("use {FAKE_KEY} for rollback"), vec![])
        .unwrap();
    assert_clean(&m.content);
    superbot.add_memory("bot_a", &format!("bota prefers {WORKSPACE_CANARY_TOKEN} tabs")).unwrap();
    superbot.add_memory("bot_b", "botb prefers spaces").unwrap();
    assert_eq!(superbot.list_memories("bot_a").unwrap().len(), 1);
    assert_clean(&superbot.list_memories("bot_a").unwrap()[0].content);
    assert!(superbot.add_memory("", "x").is_err());
    assert!(superbot.list_memories("bad id").is_err());
    // Bot notes never show up in project recall, and vice versa.
    assert!(durable.recall_memories("prefers", 10).unwrap().is_empty());
    assert!(superbot.list_memories("bot_a").unwrap().iter().all(|e| !e.content.contains("rollback")));
    // Empty query lists newest project notes, as before.
    assert_eq!(durable.recall_memories("", 10).unwrap().len(), 1);
}

use super::curation::{CurationError, CurationState, Proposal, CurationTier};

/// An approved note saying `old`, then a proposal to replace it. `None` for
/// the old note's life means it never expires.
fn replacing(store: &MemoryStore, old_ttl_days: Option<i64>, new_ttl_days: i64, at: i64) -> (String, String) {
    let p = |content: &str, days: i64, supersedes: Option<String>| Proposal {
        owner_id: "owner".into(),
        proposed_by: "owner".into(),
        source_session_id: "s1".into(),
        tier: CurationTier::Accepted,
        title: String::new(),
        content: content.into(),
        rationale: String::new(),
        supersedes,
        ttl_secs: Some(days * 86_400),
        max_pending_for_session: None,
        origin_privacy: "api_ok".into(),
        supersede_own_chat_only: false,
    };
    let (old, _) = store.propose(p("OLDFACT", old_ttl_days.unwrap_or(1), None), at).unwrap();
    store.decide(&old, true, None, "owner", at).unwrap();
    if old_ttl_days.is_none() {
        let conn = store.conn.lock().unwrap();
        conn.execute("UPDATE memory_curation SET expires_at = NULL WHERE item_id = ?1", params![old]).unwrap();
    }
    let (new, _) = store.propose(p("NEWFACT", new_ttl_days, Some(old.clone())), at).unwrap();
    (old, new)
}

fn state_of(store: &MemoryStore, id: &str) -> CurationState {
    store.get_curated(id).unwrap().unwrap().state
}

#[test]
fn a_note_that_expires_sooner_replaces_nothing() {
    for (old_days, new_days) in [(None, 1), (None, 365), (Some(30), 29)] {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
        let now = Utc::now().timestamp();
        let (old, new) = replacing(&store, old_days, new_days, now);
        let refused = store.decide(&new, true, None, "owner", now).unwrap_err();
        assert!(matches!(refused, CurationError::Conflict(ref m) if m.contains("expire")), "{refused}");
        assert_eq!(state_of(&store, &old), CurationState::Approved);
        assert_eq!(state_of(&store, &new), CurationState::Review);
        // The owner can still say no to it.
        store.decide(&new, false, None, "owner", now).unwrap();
    }
}

#[test]
fn a_note_that_lasts_as_long_or_longer_replaces() {
    for (old_days, new_days) in [(Some(30), 30), (Some(30), 31)] {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
        let now = Utc::now().timestamp();
        let (old, new) = replacing(&store, old_days, new_days, now);
        store.decide(&new, true, None, "owner", now).unwrap();
        assert_eq!(state_of(&store, &old), CurationState::Superseded);
    }
    // A note with no expiry replaces one that has one.
    let dir = tempfile::tempdir().unwrap();
    let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
    let now = Utc::now().timestamp();
    let (old, new) = replacing(&store, Some(30), 1, now);
    let conn = store.conn.lock().unwrap();
    // Approval always sets an expiry, so it is taken off as the row is approved.
    conn.execute_batch(
        "CREATE TRIGGER no_expiry AFTER UPDATE OF expires_at ON memory_curation WHEN NEW.expires_at IS NOT NULL
         BEGIN UPDATE memory_curation SET expires_at = NULL WHERE item_id = NEW.item_id; END;",
    )
    .unwrap();
    drop(conn);
    store.decide(&new, true, None, "owner", now).unwrap();
    assert_eq!(state_of(&store, &old), CurationState::Superseded);
}

#[test]
fn a_permanent_note_is_still_found_after_a_refused_replacement_expires() {
    let dir = tempfile::tempdir().unwrap();
    let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
    // Approved ten days ago, for one day.
    let then = Utc::now().timestamp() - 10 * 86_400;
    let (old, new) = replacing(&store, None, 1, then);
    assert!(store.decide(&new, true, None, "owner", then).is_err());
    store.sweep_curated(Utc::now().timestamp()).unwrap();
    store.prune_curated().unwrap();
    let allow = ReadAllowList::only(MemoryScope::Global).unwrap();
    let hits = store.recall(&allow, "OLDFACT", 5, false).unwrap();
    assert!(format!("{hits:?}").contains("OLDFACT"), "{hits:?}");
    let indexed: i64 = store
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM memory_fts f JOIN memory_items m ON m.rid = f.rowid WHERE m.id = ?1 AND memory_fts MATCH 'oldfact'",
            params![old],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(indexed, 1);
}

#[test]
fn a_replacement_of_a_note_already_replaced_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
    let now = Utc::now().timestamp();
    let (old, shorter) = replacing(&store, Some(30), 1, now);
    let (longer, _) = store
        .propose(
            Proposal {
                owner_id: "owner".into(),
                proposed_by: "owner".into(),
                source_session_id: "s1".into(),
                tier: CurationTier::Accepted,
                title: String::new(),
                content: "LATERFACT".into(),
                rationale: String::new(),
                supersedes: Some(old.clone()),
                ttl_secs: Some(31 * 86_400),
                max_pending_for_session: None,
                origin_privacy: "api_ok".into(),
                supersede_own_chat_only: false,
            },
            now,
        )
        .unwrap();
    store.decide(&longer, true, None, "owner", now).unwrap();
    assert_eq!(state_of(&store, &old), CurationState::Superseded);
    // The note the other one would replace is no longer in use.
    assert!(matches!(store.decide(&shorter, true, None, "owner", now), Err(CurationError::Conflict(_))));
    assert_eq!(state_of(&store, &shorter), CurationState::Review);
    store.decide(&shorter, false, None, "owner", now).unwrap();
}

#[test]
fn supersede_refuses_cross_scope_and_unauthorized() {
    let (_d, store) = seeded();
    let old = store
        .remember_with_provenance(
            NewMemory {
                scope: bot("bot_a"),
                category: "fact".into(),
                title: "db engine".into(),
                content: format!("uses sqlite with key {FAKE_KEY}"),
                tags: vec![],
                thread_id: None,
                seq: None,
            },
            MemoryProvenance::Inferred,
        )
        .unwrap();
    assert_eq!(old.provenance, MemoryProvenance::Inferred);
    assert_clean(&old.content);
    assert_eq!(old.content_sha256, sha256_hex(&old.content));
    assert_ne!(
        old.content_sha256,
        sha256_hex(&format!("uses sqlite with key {FAKE_KEY}"))
    );

    // Unauthorized allow-list cannot supersede bot_a's row.
    let err = store
        .supersede(
            &allow(bot("bot_b")),
            &old.id,
            NewMemory::note(bot("bot_b"), "hijack attempt"),
            MemoryProvenance::Asserted,
        )
        .unwrap_err();
    assert!(err.to_string().contains("not visible"), "{err}");

    // Authorized allow-list still cannot write replacement into another scope.
    let both = ReadAllowList::new(vec![bot("bot_a"), bot("bot_b")]).unwrap();
    let err = store
        .supersede(
            &both,
            &old.id,
            NewMemory::note(bot("bot_b"), "cross scope"),
            MemoryProvenance::Asserted,
        )
        .unwrap_err();
    assert!(err.to_string().contains("cross-scope"), "{err}");

    // Valid same-scope supersession succeeds.
    let replacement = store
        .supersede(
            &allow(bot("bot_a")),
            &old.id,
            NewMemory {
                scope: bot("bot_a"),
                category: "fact".into(),
                title: "db engine".into(),
                content: "uses postgres".into(),
                tags: vec![],
                thread_id: None,
                seq: None,
            },
            MemoryProvenance::Asserted,
        )
        .unwrap();
    assert_eq!(replacement.provenance, MemoryProvenance::Asserted);
    assert_eq!(replacement.content_sha256, sha256_hex("uses postgres"));

    // Already superseded item cannot be superseded again.
    let err = store
        .supersede(
            &allow(bot("bot_a")),
            &old.id,
            NewMemory::note(bot("bot_a"), "double replace"),
            MemoryProvenance::Asserted,
        )
        .unwrap_err();
    assert!(err.to_string().contains("already superseded"), "{err}");
}

#[test]
fn superseded_hidden_from_list_recall_and_bm25_stats_but_visible_as_of() {
    let dir = tempdir().unwrap();
    let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
    let a = allow(bot("bot_a"));
    let t_before = Utc::now() - chrono::Duration::seconds(120);

    // Insert baseline anchor + a soon-to-be-superseded keyword-dense fact in the past.
    let anchor_id = Uuid::new_v4().to_string();
    let old_id = Uuid::new_v4().to_string();
    {
        let mut conn = store.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        insert_item(&tx, NewMemory::note(bot("bot_a"), "alpha anchor note"), "native", &anchor_id, t_before)
            .unwrap();
        insert_item(
            &tx,
            NewMemory::note(
                bot("bot_a"),
                "alpha alpha alpha alpha oldfactold legacy padding words one two three four five six",
            ),
            "native",
            &old_id,
            t_before,
        )
        .unwrap();
        tx.commit().unwrap();
    }

    // Before supersession, recall_as_of finds the old fact.
    let as_of_before = store.recall_as_of(&a, "oldfactold", t_before.timestamp(), 10).unwrap();
    assert_eq!(as_of_before.len(), 1);
    assert_eq!(as_of_before[0].item.id, old_id);

    // Supersede old_id with a short neutral replacement.
    let rep = store
        .supersede(
            &a,
            &old_id,
            NewMemory::note(bot("bot_a"), "neutral replacement"),
            MemoryProvenance::Asserted,
        )
        .unwrap();

    // Default list and recall hide old_id.
    let listed_ids: Vec<_> = store.list(&a, 20).unwrap().into_iter().map(|i| i.id).collect();
    assert!(listed_ids.contains(&rep.id));
    assert!(listed_ids.contains(&anchor_id));
    assert!(!listed_ids.contains(&old_id));
    assert!(store.recall(&a, "oldfactold", 10, false).unwrap().is_empty());

    // recall_as_of before supersession still returns old_id and NOT rep;
    // recall_as_of after supersession returns rep and NOT old_id.
    let hist = store.recall_as_of(&a, "oldfactold", t_before.timestamp(), 10).unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0].item.id, old_id);
    assert!(store
        .recall_as_of(&a, "replacement", t_before.timestamp(), 10)
        .unwrap()
        .is_empty());
    let now_ts = Utc::now().timestamp() + 5;
    assert!(store.recall_as_of(&a, "oldfactold", now_ts, 10).unwrap().is_empty());
    let current = store.recall_as_of(&a, "replacement", now_ts, 10).unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].item.id, rep.id);

    // BM25 stats must match a clean store containing only anchor + rep (zero
    // influence from superseded old_id).
    let dir2 = tempdir().unwrap();
    let clean = MemoryStore::open(&dir2.path().join("clean.db")).unwrap();
    {
        let mut conn = clean.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        insert_item(&tx, NewMemory::note(bot("bot_a"), "alpha anchor note"), "native", &anchor_id, t_before)
            .unwrap();
        let rep_ts = DateTime::parse_from_rfc3339(&rep.created_at)
            .unwrap()
            .with_timezone(&Utc);
        insert_item(&tx, NewMemory::note(bot("bot_a"), "neutral replacement"), "native", &rep.id, rep_ts)
            .unwrap();
        tx.commit().unwrap();
    }
    let s1 = store.recall(&a, "alpha", 10, false).unwrap();
    let s2 = clean.recall(&a, "alpha", 10, false).unwrap();
    assert_eq!(s1.len(), 1);
    assert_eq!(s2.len(), 1);
    assert!((s1[0].score - s2[0].score).abs() < 1e-12, "{} vs {}", s1[0].score, s2[0].score);
}

#[test]
fn contradiction_lint_scoped_and_excludes_superseded_and_identical() {
    let dir = tempdir().unwrap();
    let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
    let make = |scope, category: &str, title: &str, content: &str| NewMemory {
        scope,
        category: category.into(),
        title: title.into(),
        content: content.into(),
        tags: vec![],
        thread_id: None,
        seq: None,
    };

    let c1 = store
        .remember(make(bot("bot_a"), "config", "Default Port", "port 8080"))
        .unwrap();
    store
        .remember(make(bot("bot_a"), "config", "  default port  ", "port 9090"))
        .unwrap();
    // Same content hash: not a contradiction.
    store
        .remember(make(bot("bot_a"), "config", "Same Fact", "exact"))
        .unwrap();
    store
        .remember(make(bot("bot_a"), "config", "same fact", "exact"))
        .unwrap();
    // Empty title: ignored.
    store
        .remember(make(bot("bot_a"), "config", "   ", "one"))
        .unwrap();
    store
        .remember(make(bot("bot_a"), "config", "", "two"))
        .unwrap();
    // Another scope with the same title and conflicting content must not leak.
    store
        .remember(make(bot("bot_b"), "config", "Default Port", "port 7070"))
        .unwrap();

    let pairs = store
        .find_contradictions(&allow(bot("bot_a")), Some("config"), 10)
        .unwrap();
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].title, "default port");
    assert_eq!(pairs[0].first.scope, bot("bot_a"));
    assert_eq!(pairs[0].second.scope, bot("bot_a"));
    assert_ne!(pairs[0].first.content_sha256, pairs[0].second.content_sha256);

    // Different category returns empty.
    assert!(store
        .find_contradictions(&allow(bot("bot_a")), Some("other"), 10)
        .unwrap()
        .is_empty());

    // Superseding c1 resolves the contradiction.
    store
        .supersede(
            &allow(bot("bot_a")),
            &c1.id,
            make(bot("bot_a"), "config", "Default Port", "port 9090"),
            MemoryProvenance::Asserted,
        )
        .unwrap();
    assert!(store
        .find_contradictions(&allow(bot("bot_a")), Some("config"), 10)
        .unwrap()
        .is_empty());
}

#[test]
fn export_scoped_and_import_scoped_redacts_rehashes_and_preserves_provenance() {
    let dir1 = tempdir().unwrap();
    let src = MemoryStore::open(&dir1.path().join("src.db")).unwrap();
    let a = allow(bot("bot_a"));

    let old = src
        .remember_with_provenance(NewMemory::note(bot("bot_a"), "old asserted"), MemoryProvenance::Asserted)
        .unwrap();
    let active_inf = src
        .supersede(
            &a,
            &old.id,
            NewMemory::note(bot("bot_a"), "new inferred"),
            MemoryProvenance::Inferred,
        )
        .unwrap();
    src.remember(NewMemory::note(bot("bot_b"), "secret bot_b note"))
        .unwrap();

    // Active-only export excludes superseded and unauthorized scopes.
    let active_export = src.export_scoped(&a, false).unwrap();
    assert_eq!(active_export.len(), 1);
    assert_eq!(active_export[0].id, active_inf.id);

    // Full export includes superseded inside bot_a only.
    let mut full_export = src.export_scoped(&a, true).unwrap();
    assert_eq!(full_export.len(), 2);
    assert!(full_export.iter().all(|i| i.scope == bot("bot_a")));

    // Tamper incoming metadata before importing into a fresh store.
    full_export[0].scope = bot("bot_b");
    full_export[0].content = format!("tampered {FAKE_KEY} keep");
    full_export[0].content_sha256 = "deadbeef".into();
    full_export[0].superseded_by = Some("forged".into());
    full_export[0].superseded_at = Some(12345);

    let dir2 = tempdir().unwrap();
    let dst_path = dir2.path().join("dst.db");
    let dst = MemoryStore::open(&dst_path).unwrap();
    let count = dst.import_scoped(&bot("imported"), &full_export).unwrap();
    assert_eq!(count, 2);

    assert!(dst.list(&allow(bot("bot_b")), 10).unwrap().is_empty());
    let imported = dst.list(&allow(bot("imported")), 10).unwrap();
    assert_eq!(imported.len(), 2);
    assert_clean(&dump_db(&dst_path));
    for item in &imported {
        assert_eq!(item.scope, bot("imported"));
        assert_eq!(item.superseded_by, None);
        assert_eq!(item.superseded_at, None);
        assert_eq!(item.content_sha256, sha256_hex(&item.content));
        assert_ne!(item.content_sha256, "deadbeef");
    }
    let mut provs: Vec<_> = imported.iter().map(|i| i.provenance).collect();
    provs.sort_by_key(|p| format!("{p:?}"));
    assert_eq!(provs, vec![MemoryProvenance::Asserted, MemoryProvenance::Inferred]);
}

#[test]
fn migration_is_idempotent_on_legacy_memory_items_schema() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE memory_items (
                rid INTEGER PRIMARY KEY,
                id TEXT NOT NULL UNIQUE,
                scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'bot', 'session')),
                scope_id TEXT NOT NULL,
                category TEXT NOT NULL,
                title TEXT NOT NULL,
                content TEXT NOT NULL,
                tags_json TEXT NOT NULL,
                thread_id TEXT,
                seq INTEGER,
                doc_len INTEGER NOT NULL,
                ts_unix INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                source TEXT NOT NULL,
                source_id TEXT NOT NULL,
                UNIQUE (source, source_id)
            );
            CREATE VIRTUAL TABLE memory_fts USING fts5(toks, tokenize = 'unicode61 remove_diacritics 0');
            INSERT INTO memory_items (id, scope_kind, scope_id, category, title, content, tags_json,
                thread_id, seq, doc_len, ts_unix, created_at, source, source_id)
            VALUES ('legacy-1', 'global', '', 'note', 'old', 'migratedfact', '[]', NULL, NULL, 1,
                1700000000, '2023-11-14T22:13:20+00:00', 'native', 'legacy-1');
            INSERT INTO memory_fts (rowid, toks) VALUES (1, 'old migratedfact');",
        )
        .unwrap();
    }

    // Open twice to confirm idempotency.
    let _s1 = MemoryStore::open(&path).unwrap();
    drop(_s1);
    let s2 = MemoryStore::open(&path).unwrap();
    let g = allow(MemoryScope::Global);
    let items = s2.list(&g, 10).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "legacy-1");
    assert_eq!(items[0].provenance, MemoryProvenance::Asserted);
    assert_eq!(items[0].content_sha256, "");
    assert_eq!(items[0].superseded_by, None);
    assert_eq!(items[0].superseded_at, None);
    assert_eq!(s2.recall(&g, "migratedfact", 5, false).unwrap().len(), 1);

    let idx_exists: i64 = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_memories_superseded'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(idx_exists, 1);
}

#[test]
fn supersede_refuses_curated_note_and_leaves_it_approved() {
    let dir = tempdir().unwrap();
    let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
    let now = Utc::now().timestamp();
    let (curated_id, _) = store
        .propose(
            Proposal {
                owner_id: "owner".into(),
                proposed_by: "owner".into(),
                source_session_id: "s1".into(),
                tier: CurationTier::Accepted,
                title: "policy".into(),
                content: "CURATEDFACT".into(),
                rationale: String::new(),
                supersedes: None,
                ttl_secs: Some(30 * 86_400),
                max_pending_for_session: None,
                origin_privacy: "api_ok".into(),
                supersede_own_chat_only: false,
            },
            now,
        )
        .unwrap();
    store.decide(&curated_id, true, None, "owner", now).unwrap();
    assert_eq!(state_of(&store, &curated_id), CurationState::Approved);

    let g = allow(MemoryScope::Global);
    let err = store
        .supersede(
            &g,
            &curated_id,
            NewMemory::note(MemoryScope::Global, "bypass attempt"),
            MemoryProvenance::Asserted,
        )
        .unwrap_err();
    assert!(err.to_string().contains("propose/decide"), "{err}");
    assert_eq!(state_of(&store, &curated_id), CurationState::Approved);
    let listed = store.list(&g, 10).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, curated_id);
    assert_eq!(listed[0].superseded_by, None);
}

#[test]
fn contradiction_lint_handles_legacy_empty_hashes_and_unicode_whitespace_titles() {
    let dir = tempdir().unwrap();
    let store = MemoryStore::open(&dir.path().join("m.db")).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO memory_items (id, scope_kind, scope_id, category, title, content,
                tags_json, thread_id, seq, doc_len, ts_unix, created_at, source, source_id,
                provenance, content_sha256, superseded_by, superseded_at)
             VALUES
                ('l1', 'bot', 'bot_a', 'note', '\tCafé Policy ', 'legacy value one',
                 '[]', NULL, NULL, 3, 1700000001, '2023-11-14T22:13:21+00:00', 'native', 'l1',
                 'asserted', '', NULL, NULL),
                ('l2', 'bot', 'bot_a', 'note', 'café policy\t', 'legacy value two',
                 '[]', NULL, NULL, 3, 1700000002, '2023-11-14T22:13:22+00:00', 'native', 'l2',
                 'asserted', '', NULL, NULL),
                ('l3', 'bot', 'bot_a', 'note', 'Identical Legacy', 'same text',
                 '[]', NULL, NULL, 2, 1700000003, '2023-11-14T22:13:23+00:00', 'native', 'l3',
                 'asserted', '', NULL, NULL),
                ('l4', 'bot', 'bot_a', 'note', 'identical legacy', 'same text',
                 '[]', NULL, NULL, 2, 1700000004, '2023-11-14T22:13:24+00:00', 'native', 'l4',
                 'asserted', '', NULL, NULL);",
        )
        .unwrap();
    }
    let pairs = store
        .find_contradictions(&allow(bot("bot_a")), None, 10)
        .unwrap();
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].title, "café policy");
    assert_eq!(pairs[0].first.id, "l1");
    assert_eq!(pairs[0].second.id, "l2");
}
