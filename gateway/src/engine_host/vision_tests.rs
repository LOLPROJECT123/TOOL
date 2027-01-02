//! The vision file beside a model file (#118). A child of `tests`, for its rig.

use super::*;

/// Writes and records a file beside the model. Returns its path and hash.
fn beside(t: &T, name: &str, words: &str) -> (PathBuf, String) {
    let path = t.model.parent().unwrap().join(name);
    std::fs::write(&path, build_test_gguf(Some(words), &[])).unwrap();
    let record = model_integrity::observe(&t.db, &path).unwrap();
    assert!(!model_integrity::is_blocking(&record.status), "{}", record.detail);
    (path, record.sha256)
}

fn with_vision(t: &T, sha256: &str) -> StartRequest {
    StartRequest { vision_sha256: Some(sha256.to_string()), ..t.request() }
}

#[tokio::test]
async fn only_vision_files_beside_the_model_are_offered_with_name_and_size() {
    let t = setup("ok");
    let (path, sha) = beside(&t, "mmproj-tiny.gguf", "{{ vision }}");
    beside(&t, "other.gguf", "{{ other }}");
    // A vision file in another folder belongs to another model.
    let elsewhere = record_model(&t.db, &t.model.parent().unwrap().join("more")).with_file_name("mmproj-far.gguf");
    std::fs::write(&elsewhere, build_test_gguf(Some("{{ far }}"), &[])).unwrap();
    model_integrity::observe(&t.db, &elsewhere).unwrap();

    let options = t.host.options(&t.db, &t.data).unwrap();
    let id = model_id_of(&t.model.to_string_lossy());
    let offered = &options.models.iter().find(|m| m.id == id).unwrap().vision_files;
    assert_eq!(offered.len(), 1, "{offered:?}");
    assert_eq!((offered[0].name.as_str(), offered[0].sha256.as_str()), ("mmproj-tiny.gguf", sha.as_str()));
    assert_eq!(offered[0].size, std::fs::metadata(&path).unwrap().len() as i64);
    let of_itself = options.models.iter().find(|m| m.name == "mmproj-tiny.gguf").unwrap();
    assert!(of_itself.vision_files.is_empty());
}

#[tokio::test]
async fn the_server_gets_a_vision_file_only_when_one_was_picked() {
    let t = setup("ok");
    let (path, sha) = beside(&t, "mmproj-tiny.gguf", "{{ vision }}");

    t.ready().await;
    assert!(!t.read("argv").lines().any(|a| a == "--mmproj"));
    let status = t.host.status().await;
    assert_eq!(status.metrics.vision, Some(false));
    assert!(status.run.unwrap().vision.is_none());
    t.host.stop(&t.db, "owner").await;

    t.start_with(with_vision(&t, &sha)).await.unwrap();
    t.until(Phase::Ready).await;
    let argv: Vec<String> = t.read("argv").lines().map(String::from).collect();
    let at = argv.iter().position(|a| a == "--mmproj").expect("--mmproj");
    assert_eq!(argv[at + 1], path.to_string_lossy());
    let status = t.host.status().await;
    assert_eq!(status.metrics.vision, Some(true));
    let run = status.run.unwrap().vision.expect("the file is named");
    assert_eq!(run.file, "mmproj-tiny.gguf");
    assert_eq!(run.size, std::fs::metadata(&path).unwrap().len() as i64);
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn pictures_are_what_the_server_reports() {
    for (mode, reported) in [("novision", Some(false)), ("silentvision", None)] {
        let t = setup(mode);
        let (_, sha) = beside(&t, "mmproj-tiny.gguf", "{{ vision }}");
        t.start_with(with_vision(&t, &sha)).await.unwrap();
        t.until(Phase::Ready).await;
        assert_eq!(t.host.status().await.metrics.vision, reported, "{mode}");
        t.host.stop(&t.db, "owner").await;
    }
}

#[tokio::test]
async fn a_vision_file_that_is_not_the_picked_one_beside_the_model_means_no_start() {
    let t = setup("ok");
    // Unknown, then in another folder.
    let far = t.model.parent().unwrap().join("more").join("mmproj-far.gguf");
    std::fs::create_dir_all(far.parent().unwrap()).unwrap();
    std::fs::write(&far, build_test_gguf(Some("{{ far }}"), &[])).unwrap();
    let far_sha = model_integrity::observe(&t.db, &far).unwrap().sha256;
    // A file beside it that is not named as a vision file.
    let (_, other_sha) = beside(&t, "other.gguf", "{{ other }}");
    for sha in ["0".repeat(64), far_sha, other_sha] {
        let (code, why) = t.start_with(with_vision(&t, &sha)).await.unwrap_err();
        assert_eq!(code, StatusCode::CONFLICT, "{why}");
        assert!(why.contains("not beside this model"), "{why}");
    }
    // Changed since it was picked, and not looked at by TOOL since.
    let (path, sha) = beside(&t, "mmproj-tiny.gguf", "{{ vision }}");
    std::fs::write(&path, build_test_gguf(Some("{{ vision }} changed"), &[])).unwrap();
    let (code, why) = t.start_with(with_vision(&t, &sha)).await.unwrap_err();
    assert_eq!(code, StatusCode::CONFLICT, "{why}");
    assert!(why.contains("vision file"), "{why}");
    assert!(t.read("argv").is_empty());
}

#[tokio::test]
async fn a_vision_file_that_changes_after_its_check_means_no_start() {
    let t = setup("ok");
    let (path, sha) = beside(&t, "mmproj-tiny.gguf", "{{ vision }}");
    *t.host.shared.after_vision.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(&path, build_test_gguf(Some("{{ vision }} swapped for a longer one"), &[])).unwrap();
    }));
    let (code, why) = t.start_with(with_vision(&t, &sha)).await.unwrap_err();
    assert_eq!((code, why.as_str()), (StatusCode::CONFLICT, VISION_CHANGED));
    assert!(t.read("argv").is_empty());
}

#[tokio::test]
async fn a_program_without_the_vision_option_is_not_started_with_a_vision_file() {
    let t = setup("nommproj");
    let (_, sha) = beside(&t, "mmproj-tiny.gguf", "{{ vision }}");
    let (code, why) = t.start_with(with_vision(&t, &sha)).await.unwrap_err();
    assert_eq!(code, StatusCode::BAD_REQUEST, "{why}");
    assert!(why.contains("--mmproj"), "{why}");
    assert!(t.read("argv").is_empty());
}

#[tokio::test]
async fn a_start_that_fails_with_the_vision_file_says_so_and_is_not_made_again() {
    let t = setup("mmprojfails");
    let (_, sha) = beside(&t, "mmproj-tiny.gguf", "{{ vision }}");
    t.start_with(with_vision(&t, &sha)).await.unwrap();
    let status = t.until(Phase::Failed).await;
    let why = status.reason.unwrap();
    assert!(why.contains("mmproj-tiny.gguf") && why.contains("without it"), "{why}");
    t.until_audited(&[("exit", 1)]).await;
    assert_eq!(t.spawned().len(), 1);
}

#[tokio::test]
async fn a_swap_for_a_vision_file_that_is_gone_leaves_the_server_running() {
    let t = setup("ok");
    let (path, sha) = beside(&t, "mmproj-tiny.gguf", "{{ vision }}");
    t.start_with(with_vision(&t, &sha)).await.unwrap();
    t.until(Phase::Ready).await;
    // The stand-in does not hold the file open.
    std::fs::remove_file(&path).unwrap();
    let count = t.count();
    let swapped = t.swapping_with(Arc::new(AtomicU64::new(count)), with_vision(&t, &sha)).await.unwrap();
    assert!(matches!(swapped, Swapped::Refused(_)));
    assert_eq!(t.count(), count, "the server was stopped or started");
    assert_eq!(t.host.status().await.state, Phase::Ready);
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn a_check_result_belongs_to_the_vision_file_it_ran_with() {
    let t = setup("ok");
    let (_, sha) = beside(&t, "mmproj-tiny.gguf", "{{ vision }}");
    t.ready().await;
    let state = app_state(&t.data);
    let owner = crate::principal::resolve(&state.db, ROOT, ROOT).expect("owner");
    let app = crate::engine_conformance::test_routes(t.host.clone()).layer(Extension(owner)).with_state(state);
    let (_, view) = call(&app, "GET", "/engine-check", ROOT, None).await;
    let press = json!({ "sha256": view["server"]["sha256"] });
    let (code, answer) = call(&app, "POST", "/engine-check", ROOT, Some(press)).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{answer}");
    call(&app, "POST", "/engine-check/cancel", ROOT, None).await;
    assert_eq!(standing(&app).await, "current");

    t.host.stop(&t.db, "owner").await;
    t.start_with(with_vision(&t, &sha)).await.unwrap();
    t.until(Phase::Ready).await;
    assert_eq!(standing(&app).await, "other_settings");

    t.host.stop(&t.db, "owner").await;
    t.ready().await;
    assert_eq!(standing(&app).await, "current");
    t.host.stop(&t.db, "owner").await;
}

/// How the newest check result stands. It was stored without a vision file, as
/// results were before there were any.
async fn standing(app: &Router) -> String {
    let (_, view) = call(app, "GET", "/engine-check", ROOT, None).await;
    assert!(view["runs"][0]["settings"].get("vision_sha256").is_none(), "{view}");
    view["runs"][0]["standing"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_restart_without_the_vision_file_leaves_the_server_running() {
    let t = setup("ok");
    let (path, sha) = beside(&t, "mmproj-tiny.gguf", "{{ vision }}");
    t.start_with(with_vision(&t, &sha)).await.unwrap();
    t.until(Phase::Ready).await;
    // The stand-in does not hold the file open.
    std::fs::remove_file(&path).unwrap();
    let state = app_state(&t.data);
    let owner = crate::principal::resolve(&state.db, ROOT, ROOT).expect("owner");
    let app = routes_with(t.host.clone()).layer(Extension(owner)).with_state(state);
    let (code, answer) = call(&app, "POST", "/engine-host/restart", ROOT, None).await;
    assert_eq!(code, StatusCode::CONFLICT, "{answer}");
    assert_eq!(t.host.status().await.state, Phase::Ready, "nothing was stopped");
    t.host.stop(&t.db, "owner").await;
}

#[tokio::test]
async fn the_picked_vision_file_is_saved_with_the_models_settings() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = app_state(dir.path());
    let app = crate::api::build_router(state.clone());
    let model = record_model(&state.db, &dir.path().join("models"));
    let vision = model.with_file_name("mmproj-tiny.gguf");
    std::fs::write(&vision, build_test_gguf(Some("{{ vision }}"), &[])).unwrap();
    let file = model_integrity::observe(&state.db, &vision).unwrap().sha256;
    let id = model_id_of(&model.to_string_lossy());
    let uri = format!("/api/engine-host/settings/{id}");

    let (_, before) = call(&app, "GET", &uri, ROOT, None).await;
    assert_eq!(before["saved_vision"], Value::Null);
    let sha = before["sha256"].clone();
    let save = |vision: Option<Value>| {
        let mut body = json!({ "sha256": sha, "settings": { "parallel": 2 } });
        if let Some(v) = vision {
            body["vision"] = v;
        }
        call(&app, "PUT", &uri, ROOT, Some(body))
    };
    let (code, refused) = save(Some(json!("0".repeat(64)))).await;
    assert_eq!(code, StatusCode::CONFLICT, "{refused}");
    let (code, after) = save(Some(json!(file))).await;
    assert_eq!(code, StatusCode::OK, "{after}");
    assert_eq!(after["saved_vision"], json!(file));
    // A save that says nothing about it keeps it; `null` clears it.
    assert_eq!(save(None).await.1["saved_vision"], json!(file));
    // What "Use B" sends: another measurement's settings do not change the choice.
    let b = json!({ "sha256": sha, "settings": { "parallel": 3, "vision_sha256": "0".repeat(64) } });
    let (code, used) = call(&app, "PUT", &uri, ROOT, Some(b)).await;
    assert_eq!(code, StatusCode::OK, "{used}");
    assert_eq!(used["saved_vision"], json!(file));
    assert!(used["saved"].get("vision_sha256").is_none(), "{used}");
    assert_eq!(save(Some(Value::Null)).await.1["saved_vision"], Value::Null);
}

#[tokio::test]
async fn settings_saved_before_vision_files_keep_their_values() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let path = dir.path().join("harness.db");
    let db = Database::open(&path).unwrap();
    let model = record_model(&db, &dir.path().join("models"));
    let sha = db.list_model_files().unwrap()[0].sha256.clone();
    db.with_conn(|c| {
        c.execute_batch(
            "DROP TABLE engine_model_settings;
             CREATE TABLE engine_model_settings (
                 model_sha256 TEXT PRIMARY KEY, settings TEXT NOT NULL, updated_at TEXT NOT NULL);",
        )?;
        c.execute("INSERT INTO engine_model_settings VALUES (?1, '{\"parallel\":3}', 'then')", [&sha])?;
        Ok(())
    })
    .unwrap();
    let vision = model.with_file_name("mmproj-tiny.gguf");
    std::fs::write(&vision, build_test_gguf(Some("{{ vision }}"), &[])).unwrap();
    let file = model_integrity::observe(&db, &vision).unwrap().sha256;
    drop(db);
    let state = app_state(dir.path());
    let id = model_id_of(&model.to_string_lossy());
    assert_eq!(settings::saved_settings_for(&state.db, &id).unwrap().unwrap().parallel, Some(3));
    // The choice is saved into the upgraded table and read back.
    let app = crate::api::build_router(state);
    let uri = format!("/api/engine-host/settings/{id}");
    let save = json!({ "sha256": sha, "settings": { "parallel": 3 }, "vision": file });
    let (code, answer) = call(&app, "PUT", &uri, ROOT, Some(save)).await;
    assert_eq!(code, StatusCode::OK, "{answer}");
    assert_eq!(call(&app, "GET", &uri, ROOT, None).await.1["saved_vision"], json!(file));
}
