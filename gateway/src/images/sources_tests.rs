use super::*;
use crate::api::build_router;
use crate::images::tests::{call_json, test_state, TEST_OWNER_TOKEN};
use axum::Router;
use serde_json::Value;

async fn owner(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    call_json(app, method, uri, TEST_OWNER_TOKEN, body).await
}

async fn add_source(app: &Router, folder: &str) -> (StatusCode, Value) {
    let body = json!({ "name": "Mine", "folder": folder, "licence": "CC0, I think" });
    owner(app, "POST", "/api/images/sources", Some(body)).await
}

async fn first_source(app: &Router) -> Value {
    let (status, body) = owner(app, "GET", "/api/images/sources", None).await;
    assert_eq!(status, StatusCode::OK);
    body["sources"][0].clone()
}

#[test]
fn only_a_folder_below_the_workspace_is_taken() {
    assert_eq!(folder_in_workspace(" art/free/ ").unwrap(), "art/free");
    assert_eq!(folder_in_workspace("./art").unwrap(), "art");
    assert_eq!(folder_in_workspace(".").unwrap(), ".");
    for refused in ["", "..", "art/../..", "/etc", "https://example.org/pictures", "a\nb"] {
        assert!(folder_in_workspace(refused).is_err(), "{refused:?}");
    }
    assert_eq!(folder_in_workspace(r"C:\pictures").is_err(), cfg!(windows));
}

#[tokio::test]
async fn pictures_are_listed_with_sizes_and_removing_deletes_no_file() {
    let tmp = tempfile::tempdir().unwrap();
    let state = test_state(tmp.path());
    // Adding works under the Local Only lock: nothing leaves this computer.
    state.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
    let art = tmp.path().join("workspace").join("art");
    std::fs::create_dir_all(art.join("more")).unwrap();
    std::fs::write(art.join("b.PNG"), b"1234").unwrap();
    std::fs::write(art.join("more").join("a.jpg"), b"12").unwrap();
    std::fs::write(art.join("notes.txt"), b"no").unwrap();
    let app = build_router(state);

    assert_eq!(add_source(&app, "art").await.0, StatusCode::CREATED);
    let source = first_source(&app).await;
    assert_eq!(source["pictures"], json!([{ "name": "b.PNG", "size": 4 }, { "name": "more/a.jpg", "size": 2 }]));
    assert_eq!(source["licence"], "CC0, I think");
    assert_eq!(source["more"], false);
    assert_eq!(source["problem"], Value::Null);
    assert_eq!(source["unread_folders"], 0);

    let uri = format!("/api/images/sources/{}", source["id"].as_str().unwrap());
    assert_eq!(owner(&app, "DELETE", &uri, None).await.0, StatusCode::OK);
    assert_eq!(owner(&app, "DELETE", &uri, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(first_source(&app).await, Value::Null);
    assert!(art.join("b.PNG").exists() && art.join("more").join("a.jpg").exists());
}

#[tokio::test]
async fn a_folder_that_has_gone_is_said_to_be_unreadable_not_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let art = tmp.path().join("workspace").join("art");
    std::fs::create_dir_all(&art).unwrap();
    let app = build_router(test_state(tmp.path()));

    assert_eq!(add_source(&app, "nowhere").await.0, StatusCode::CONFLICT);
    assert_eq!(add_source(&app, "art").await.0, StatusCode::CREATED);
    std::fs::remove_dir(&art).unwrap();
    let source = first_source(&app).await;
    assert!(source["problem"].as_str().unwrap().contains("could not read"), "{source}");
}

#[tokio::test]
async fn a_long_list_is_cut_and_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let art = tmp.path().join("workspace").join("art");
    std::fs::create_dir_all(&art).unwrap();
    for n in 0..MAX_PICTURES {
        std::fs::write(art.join(format!("{n:04}.png")), b"x").unwrap();
    }
    let app = build_router(test_state(tmp.path()));
    assert_eq!(add_source(&app, "art").await.0, StatusCode::CREATED);
    assert_eq!(first_source(&app).await["more"], false);

    std::fs::write(art.join("last.png"), b"x").unwrap();
    let source = first_source(&app).await;
    assert_eq!(source["pictures"].as_array().unwrap().len(), MAX_PICTURES);
    assert_eq!(source["more"], true);
}

#[tokio::test]
async fn no_more_than_the_limit_of_sources_is_saved() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("workspace")).unwrap();
    let app = build_router(test_state(tmp.path()));
    for _ in 0..MAX_SOURCES {
        assert_eq!(add_source(&app, ".").await.0, StatusCode::CREATED);
    }
    assert_eq!(add_source(&app, ".").await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn only_the_owner_lists_adds_or_removes() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("workspace")).unwrap();
    let state = test_state(tmp.path());
    let (who, agent) = crate::principal::issue_agent(
        &state.db,
        &crate::principal::IssueAgent {
            agent_id: "worker-1".into(),
            session_id: "sess-1".into(),
            caps: vec![],
            max_sandbox_mode: None,
            ttl_minutes: Some(10),
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    // The routes alone, without what the whole app checks before them.
    let alone = crate::images::routes()
        .layer(axum::Extension(crate::principal::Principal::Agent(who)))
        .with_state(state.clone());
    let app = build_router(state);
    let body = json!({ "name": "x", "folder": "." });
    for (method, uri, sent) in [
        ("GET", "/api/images/sources", None),
        ("POST", "/api/images/sources", Some(body)),
        ("DELETE", "/api/images/sources/x", None),
    ] {
        assert_eq!(call_json(&app, method, uri, &agent, sent.clone()).await.0, StatusCode::FORBIDDEN, "{method}");
        let uri = uri.trim_start_matches("/api");
        assert_eq!(call_json(&alone, method, uri, &agent, sent).await.0, StatusCode::FORBIDDEN, "{method} alone");
    }
}

/// A link is passed over inside a source and refused on the way to one.
#[cfg(unix)]
#[tokio::test]
async fn links_are_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace");
    let (art, other) = (workspace.join("art"), workspace.join("other"));
    std::fs::create_dir_all(&art).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("c.png"), b"x").unwrap();
    std::os::unix::fs::symlink(&other, art.join("linked")).unwrap();
    std::os::unix::fs::symlink(other.join("c.png"), art.join("c.png")).unwrap();
    std::os::unix::fs::symlink(&other, workspace.join("shortcut")).unwrap();
    let app = build_router(test_state(tmp.path()));

    assert_eq!(add_source(&app, "shortcut").await.0, StatusCode::CONFLICT);
    assert_eq!(add_source(&app, "art").await.0, StatusCode::CREATED);
    assert_eq!(first_source(&app).await["pictures"], json!([]));
}
