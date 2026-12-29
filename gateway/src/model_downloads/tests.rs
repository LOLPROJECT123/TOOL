//! Tests of the routes, names, redirects and refusals.

use super::fetch::{airplane_words, local_only_words};
use super::names::{self, Space};
use super::test_support::*;
use super::{store, SEARCH_NOTE};
use crate::principal::{AgentPrincipal, Principal};
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::time::Duration;

// ---- who may, and what is asked ----------------------------------------------

#[tokio::test]
async fn only_the_owner_may_use_any_route() {
    let e = env().await;
    let sid = e.state.db.create_session("c", "api_ok", "m", "claude", "Auto", "Standard", "native").unwrap().id;
    let routes: [(&str, &str, Option<Value>); 8] = [
        ("DELETE", "/model-downloads/x/file", None),
        ("GET", "/model-downloads", None),
        ("POST", "/model-downloads", Some(Env::start_body())),
        ("POST", "/model-downloads/search", Some(json!({ "text": "tiny" }))),
        ("POST", "/model-downloads/files", Some(json!({ "repo": REPO }))),
        ("POST", "/model-downloads/x/cancel", None),
        ("POST", "/model-downloads/x/resume", None),
        ("DELETE", "/model-downloads/x", None),
    ];
    // The handlers refuse an agent by themselves.
    let agent = Principal::Agent(AgentPrincipal {
        id: "a".into(),
        agent_id: "helper".into(),
        session_id: sid.clone(),
        caps: Vec::new(),
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    let bare = app_for(&e.state, e.engine.clone(), agent);
    for (method, path, body) in &routes {
        let (st, _) = call(&bare, method, path, ROOT, body.clone()).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path}");
    }
    // And through the whole gateway, with real agent, helper and phone tokens.
    let full = crate::api::build_router(e.state.clone());
    let issue = |agent_id: &str, caps: Value| {
        let req: crate::principal::IssueAgent =
            serde_json::from_value(json!({ "agent_id": agent_id, "session_id": sid, "caps": caps })).unwrap();
        crate::principal::issue_agent(&e.state.db, &req).unwrap().1
    };
    let agent_token = issue("helper", json!(["tools.call"]));
    let helper_token = issue("helper-two", json!([]));
    let req: crate::principal::IssueDevice =
        serde_json::from_value(json!({ "name": "phone", "scopes": ["read_approvals", "decide_approvals"] })).unwrap();
    let phone_token = crate::principal::issue_device(&e.state.db, &req).unwrap().1;
    for (method, path, body) in &routes {
        for token in [&agent_token, &helper_token, &phone_token] {
            let (st, _) = call(&full, method, &format!("/api{path}"), token, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path}");
        }
    }
    assert_eq!(e.stand_in.total(), 0);
    assert!(e.rows().await.is_empty());
}

#[tokio::test]
async fn unknown_fields_are_refused() {
    let e = env().await;
    for (path, mut body) in [
        ("/model-downloads", Env::start_body()),
        ("/model-downloads/search", json!({ "text": "tiny" })),
        ("/model-downloads/files", json!({ "repo": REPO })),
    ] {
        body["size"] = json!(1);
        let (st, _) = e.post(path, Some(body)).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{path}");
    }
    assert_eq!(e.stand_in.total(), 0);
}

#[tokio::test]
async fn search_says_the_words_leave_and_keeps_outside_text_plain() {
    let e = env().await;
    let long = "x".repeat(500);
    e.stand_in.answer(
        "/huggingface.co/api/models",
        ok_json(json!([
            { "id": "acme/tiny", "gated": false, "downloads": 7, "tags": ["gguf", "license:mit"] },
            { "id": "acme/bad\u{1b}[31m", "gated": false },
            { "id": "../etc", "gated": false },
            { "id": "acme/odd", "gated": "manual", "cardData": { "license": format!("a\u{202e}\n\u{0}b{long}") } }
        ])),
    );
    let (st, v) = e.post("/model-downloads/search", Some(json!({ "text": "tiny secretwords" }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["note"], SEARCH_NOTE);
    let results = v["results"].as_array().unwrap();
    assert_eq!(results.len(), 2, "{v}");
    assert_eq!(results[0]["license"], "mit");
    assert_eq!(results[1]["gated"], true);
    let license = results[1]["license"].as_str().unwrap();
    assert!(license.starts_with("abxx") && license.ends_with('…') && license.chars().count() == 100, "{license:?}");
    let sent = &e.stand_in.requests("/huggingface.co/api/models")[0];
    assert!(sent.contains("search=tiny+secretwords") && sent.lines().any(|l| l == "user-agent: TOOL"), "{sent}");
    let low = sent.to_ascii_lowercase();
    assert!(!low.contains("authorization:") && !low.contains("cookie:"), "{sent}");
    // Neither the words nor the results are kept.
    let kept = e
        .state
        .db
        .with_conn(|c| {
            let mut q = c.prepare("SELECT destination || ' ' || reason FROM egress_log")?;
            let all = q.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(all.join(" "))
        })
        .unwrap();
    assert!(!kept.contains("secretwords"), "{kept}");
    assert!(e.rows().await.is_empty());
}

#[tokio::test]
async fn files_are_listed_with_why_they_are_refused() {
    let e = env().await;
    let entry = |path: &str, lfs: bool| {
        let mut v = json!({ "type": "file", "path": path, "size": 5 });
        if lfs {
            v["lfs"] = json!({ "oid": "a".repeat(64), "size": 5 });
        }
        v
    };
    e.stand_in.answer(
        TREE,
        ok_json(json!([
            entry("good.gguf", true),
            entry("nohash.gguf", false),
            entry("part-00001-of-00002.gguf", true),
            entry("CON.gguf", true),
            entry("notes.txt", true),
        ])),
    );
    let (st, v) = e.post("/model-downloads/files", Some(json!({ "repo": REPO }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((v["revision"].as_str(), v["license"].as_str()), (Some(REV), Some("apache-2.0")));
    assert_eq!(v["url"], format!("https://huggingface.co/{REPO}/tree/{REV}"));
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), 4, "{v}");
    assert!(files[0]["refused"].is_null());
    for (i, part) in [(1, "SHA-256"), (2, "split"), (3, "safely")] {
        assert!(files[i]["refused"].as_str().unwrap().contains(part), "{v}");
    }
    // Gated, private, or not saying, all count as closed.
    for info in [
        json!({ "sha": REV, "gated": "auto", "private": false }),
        json!({ "sha": REV, "gated": false, "private": true }),
        json!({ "sha": REV }),
    ] {
        e.stand_in.answer(INFO, ok_json(info.clone()));
        let (_, v) = e.post("/model-downloads/files", Some(json!({ "repo": REPO }))).await;
        assert_eq!(v["gated_or_private"], true, "{info}");
        assert_eq!(v["license"], "not stated", "{info}");
        assert!(v["files"][0]["refused"].as_str().unwrap().contains("gated or private"), "{v}");
    }
}

#[tokio::test]
async fn a_start_is_refused_with_a_reason() {
    let e = env().await;
    let body = |k: &str, v: Value| {
        let mut b = Env::start_body();
        b[k] = v;
        b
    };
    for (body, status, words) in [
        (body("accepted", json!(false)), 400, "Accept"),
        (body("file", json!("tiny.bin")), 400, "Only .gguf"),
        (body("file", json!("t-00001-of-00002.gguf")), 400, "split"),
        (body("file", json!("other.gguf")), 404, "not in this revision"),
        (body("revision", json!("main")), 400, "exact revision"),
        (body("revision", json!("a".repeat(41))), 400, "exact revision"),
        // 64 characters are asked about, and the Hub has no such revision.
        (body("revision", json!("a".repeat(64))), 502, "no such model"),
    ] {
        let (st, v) = e.post("/model-downloads", Some(body.clone())).await;
        assert_eq!(st.as_u16(), status, "{body} {v}");
        assert!(v["error"].as_str().unwrap().contains(words), "{body} {v}");
    }
    e.stand_in.answer(&format!("{INFO}/revision/{REV}"), ok_json(json!({ "sha": REV, "gated": "auto", "private": false })));
    let (st, v) = e.start().await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gated"), "{v}");
    e.hub("apache-2.0");
    e.stand_in.answer(TREE, ok_json(json!([{ "type": "file", "path": FILE, "size": 5 }])));
    let (st, v) = e.start().await;
    assert!(st == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains("SHA-256"), "{v}");
    assert!(e.rows().await.is_empty() && !e.part().exists());
    assert_eq!(e.stand_in.hits(RESOLVE), 0);
}

#[tokio::test]
async fn a_license_that_changed_starts_nothing_and_is_shown() {
    let e = env().await;
    e.hub("cc-by-nc-4.0");
    let (st, v) = e.start().await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["license"], "cc-by-nc-4.0");
    assert!(e.rows().await.is_empty());
    assert_eq!((e.stand_in.hits(TREE), e.stand_in.hits(RESOLVE)), (0, 0));
    // Accepted as it now is, "not stated" too.
    e.stand_in.answer(&format!("{INFO}/revision/{REV}"), ok_json(json!({ "sha": REV, "gated": false, "private": false })));
    let mut body = Env::start_body();
    body["license_seen"] = json!("not stated");
    let (st, v) = e.post("/model-downloads", Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(e.finished(v["id"].as_str().unwrap()).await["license"], "not stated");
}

#[tokio::test]
async fn local_only_and_airplane_mode_send_nothing() {
    let e = env().await;
    for airplane in [false, true] {
        e.lock(!airplane);
        e.state.db.set_setting(crate::privacy::AIRPLANE_SETTING_KEY, &json!({ "enabled": airplane }), true).unwrap();
        let words = if airplane { airplane_words() } else { local_only_words() };
        for (path, body) in [
            ("/model-downloads", Env::start_body()),
            ("/model-downloads/search", json!({ "text": "tiny" })),
            ("/model-downloads/files", json!({ "repo": REPO })),
        ] {
            let (st, v) = e.post(path, Some(body)).await;
            assert_eq!((st, v["error"].as_str()), (StatusCode::FORBIDDEN, Some(words.as_str())), "{path}");
        }
    }
    assert_eq!(e.stand_in.total(), 0);
}

// ---- redirects and addresses --------------------------------------------------

#[tokio::test]
async fn redirects_go_only_to_public_https_hugging_face_hosts() {
    let e = env().await;
    for (to, state) in [
        ("https://evil.example/blob", "failed"),
        ("https://hf.co.evil.example/blob", "failed"),
        ("https://evilhf.co/blob", "failed"),
        ("http://cdn-lfs.hf.co/blob", "failed"),
        ("https://cdn-lfs.hf.co:8443/blob", "failed"),
        ("https://user@cdn-lfs.hf.co/blob", "failed"),
        ("https://127.0.0.1/blob", "failed"),
        ("https://localhost/blob", "failed"),
        ("https://[::1]/blob", "failed"),
        ("https://[2001:db8::1]/blob", "failed"),
        ("https://huggingface.co./blob", "failed"),
        ("https://cdn-lfs.hf.co./blob", "failed"),
        ("HTTPS://EVIL.EXAMPLE/blob", "failed"),
        ("https://here.hf.co/blob", "paused"),
        ("https://private.hf.co/blob", "paused"),
    ] {
        e.stand_in.answer(RESOLVE, redirect(to));
        let before = e.stand_in.total();
        let row = e.download().await;
        assert_eq!(row["state"], state, "{to} {row}");
        // Two questions and the file's address: nothing after the redirect.
        assert_eq!(e.stand_in.total(), before + 3, "{to}");
        assert!(!e.dest().exists() && !e.part().exists(), "{to}");
    }
}

#[tokio::test]
async fn capitals_in_a_hugging_face_host_are_the_same_host() {
    let e = env().await;
    e.stand_in.answer(RESOLVE, redirect("HTTPS://CDN-LFS.HF.CO/blob"));
    assert_eq!(e.download().await["state"], "done");
    assert_eq!(e.stand_in.hits(BLOB), 1);
}

#[tokio::test]
async fn five_redirects_are_followed_and_a_sixth_is_not() {
    let e = env().await;
    let chain = |last: usize| {
        e.stand_in.answer(RESOLVE, redirect("/hop1"));
        for n in 1..last {
            e.stand_in.answer(&format!("/huggingface.co/hop{n}"), redirect(&format!("/hop{}", n + 1)));
        }
        e.stand_in.answer(&format!("/huggingface.co/hop{last}"), reply(200, Sends::All(e.content.clone())));
    };
    chain(6);
    let row = e.download().await;
    assert_eq!(row["state"], "failed", "{row}");
    assert!(row["reason"].as_str().unwrap().contains("too many times"), "{row}");
    assert_eq!(e.stand_in.hits("/huggingface.co/hop6"), 0);
    chain(5);
    assert_eq!(e.download().await["state"], "done");
}

#[tokio::test]
async fn local_only_turned_on_stops_the_next_redirect() {
    let e = env().await;
    let db = e.state.db.clone();
    *e.stand_in.on_hit.lock().unwrap() = Some(Box::new(move |path| {
        if path == RESOLVE {
            db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
        }
    }));
    let row = e.download().await;
    assert_eq!((row["state"].as_str(), row["reason"].as_str()), (Some("paused"), Some(local_only_words().as_str())), "{row}");
    assert_eq!(e.stand_in.hits(BLOB), 0);
}

// ---- names and links ----------------------------------------------------------

#[tokio::test]
async fn names_cannot_leave_the_models_folder() {
    let e = env().await;
    for repo in [
        "../x", "a/..", "a/../../x", "a/b/c", "a", "/x", "a/", "a\\b/c", "C:/x", "a/.hidden", "a/x.", "a/x ", "CON/x",
        "a/nul", "a/com1.x", "a/LPT9", "a/x%2f..", "a/x?y",
    ] {
        assert!(names::repo(repo).is_none(), "{repo:?}");
        let mut body = Env::start_body();
        body["repo"] = json!(repo);
        let (st, _) = e.post("/model-downloads", Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{repo:?}");
    }
    let long = format!("{}.gguf", "a".repeat(196));
    for file in [
        "../x.gguf",
        "..\\x.gguf",
        "/etc/x.gguf",
        "C:\\x.gguf",
        "C:x.gguf",
        "a/b.gguf",
        "a\\b.gguf",
        ".x.gguf",
        "a..b.gguf",
        "x.gguf.",
        "x.gguf ",
        "con.gguf",
        "Aux.x.gguf",
        "x.gguf:stream.gguf",
        "x\u{0}.gguf",
        long.as_str(),
    ] {
        assert!(names::file_refusal(file).is_some(), "{file:?}");
        let mut body = Env::start_body();
        body["file"] = json!(file);
        let (st, _) = e.post("/model-downloads", Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{file:?}");
    }
    assert!(names::repo("Qwen/Qwen3-8B-GGUF").is_some() && names::file_refusal("Qwen3-8B.Q4_K_M.gguf").is_none());
    assert_eq!(e.stand_in.total(), 0);
}

#[tokio::test]
async fn a_link_on_the_way_is_refused() {
    for at in ["models", "models/acme", "models/acme/tiny"] {
        let e = env().await;
        let elsewhere = tempfile::tempdir().unwrap();
        let link = e.dir.path().join(at.replace('/', std::path::MAIN_SEPARATOR_STR));
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        if !link_dir(elsewhere.path(), &link) {
            eprintln!("this system makes no links here; not tested");
            return;
        }
        let (st, v) = e.start().await;
        assert!(st == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains("link"), "{at}: {v}");
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0, "{at}");
        assert!(e.rows().await.is_empty(), "{at}");
    }
}

#[test]
fn a_name_that_is_taken_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let (part, dest) = (dir.path().join("a.part"), dir.path().join("a.gguf"));
    for rename in [names::rename_new, names::reserve_and_rename] {
        std::fs::write(&part, b"new").unwrap();
        std::fs::write(&dest, b"old").unwrap();
        assert!(rename(&part, &dest).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        std::fs::remove_file(&dest).unwrap();
        rename(&part, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert!(!part.exists());
    }
}

#[test]
fn the_free_space_of_a_folder_still_to_be_made_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let space = names::disk_space(&dir.path().join("models").join("a")).expect("a figure");
    assert!(space.total > 0 && space.free <= space.total, "{space:?}");
}

#[test]
fn the_reserve_is_10_gb_or_5_percent_if_that_is_less() {
    let big = |free| Space { free, total: 1000 * GB };
    assert!(big(11 * GB).holds(GB) && !big(11 * GB - 1).holds(GB));
    let small = |free| Space { free, total: 100 * GB };
    assert!(small(6 * GB).holds(GB) && !small(6 * GB - 1).holds(GB));
}

#[tokio::test]
async fn rows_left_running_by_a_restart_are_paused_and_nothing_starts() {
    let e = env().await;
    let at = store::now();
    for (id, state) in [("one", store::DOWNLOADING), ("two", store::CHECKING)] {
        let row = store::Row {
            id: id.into(),
            repo: REPO.into(),
            revision: REV.into(),
            file: FILE.into(),
            size: 10,
            sha256: "a".repeat(64),
            license: "mit".into(),
            license_accepted_at: at.clone(),
            state: state.into(),
            bytes_done: 0,
            final_path: e.dest().to_string_lossy().to_string(),
            reason: String::new(),
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        store::insert(&e.state.db, &row).unwrap();
    }
    for r in e.rows().await {
        assert_eq!((r["state"].as_str(), r["reason"].as_str()), (Some("paused"), Some(store::RESTARTED)), "{r}");
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(e.stand_in.total(), 0);
}
