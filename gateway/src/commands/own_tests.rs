use super::own::{self, *};
use super::*;
use crate::btw::tests::{call, env, Env, ROOT};
use crate::db::Database;
use axum::http::StatusCode;
use serde_json::{json, Value};

async fn save(e: &Env, name: &str, body: &str) -> (StatusCode, Value) {
    let draft = json!({ "name": name, "description": "", "body": body });
    call(&e.app, "POST", "/api/commands/own", ROOT, Some(draft)).await
}

async fn parse(e: &Env, text: &str) -> Value {
    call(&e.app, "POST", "/api/commands/parse", ROOT, Some(json!({ "text": text }))).await.1
}

async fn all(e: &Env) -> Vec<Value> {
    let (st, list) = call(&e.app, "GET", "/api/commands/own", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    list["commands"].as_array().unwrap().clone()
}

/// A row written past the checks, as an older version could have left it.
fn insert(e: &Env, id: &str, name: &str, body: &str) {
    e.db.with_conn(|c| {
        c.execute(
            "INSERT INTO own_commands (id, name, description, body, version) VALUES (?1, ?2, '', ?3, 1)",
            rusqlite::params![id, name, body],
        )?;
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn a_saved_command_fills_the_box_and_sends_nothing() {
    let e = env();
    let (st, made) = save(&e, "review", "Review $1 for $ARGUMENTS.").await;
    assert_eq!(st, StatusCode::OK, "{made}");
    let got = parse(&e, "/review api.rs bugs").await;
    assert_eq!((got["kind"].as_str(), got["yours"].as_bool()), (Some("own"), Some(true)), "{got}");
    assert_eq!(got["text"], "Review api.rs for api.rs bugs.");
    assert_eq!(got["available"], true);
    assert!(e.db.list_sessions().unwrap().is_empty(), "filling in starts no chat and sends nothing");

    let (_, list) = call(&e.app, "GET", "/api/commands", ROOT, None).await;
    assert_eq!(list["own"], json!([{ "name": "review", "help": "", "yours": true }]), "{list}");
    let unknown = parse(&e, "/reviews x").await;
    assert_eq!(unknown["kind"], "unknown");
    assert!(unknown["text"].is_null());
    assert_eq!(parse(&e, "/REVIEW a b").await["kind"], "own");
}

#[test]
fn filling_in_is_one_pass() {
    let f = fill("a=$1 b=$2 all=$ARGUMENTS", "$2 $ARGUMENTS $1").unwrap();
    assert_eq!(f.text, "a=$2 b=$ARGUMENTS all=$2 $ARGUMENTS $1");
    assert_eq!(f.added, "");
    // Other dollar signs are ordinary text.
    assert_eq!(fill("$0 $10 $100 $HOME ${1} $$ $", "x").unwrap().text, "$0 $10 $100 $HOME ${1} $$ $\n\nx");
}

#[test]
fn missing_words_are_named_and_unused_words_are_added() {
    let f = fill("[$1][$2][$3][$2]", "one").unwrap();
    assert_eq!(f.text, "[one][][][]");
    assert_eq!(f.missing, ["$2", "$3"]);
    assert_eq!(fill("do $ARGUMENTS", "").unwrap().missing, ["$ARGUMENTS"]);

    let f = fill("fix $2", "a b c d").unwrap();
    assert_eq!((f.text.as_str(), f.added.as_str()), ("fix b\n\na c d", "a c d"));
    let f = fill("No placeholders.", "keep\nthese  words").unwrap();
    assert_eq!((f.text.as_str(), f.added.as_str()), ("No placeholders.\n\nkeep\nthese  words", "keep\nthese  words"));
    // Quotes do not group words.
    assert_eq!(fill("<$1>", "\"two words\"").unwrap().text, "<\"two>\n\nwords\"");
    // With $ARGUMENTS every word is already in the text.
    assert_eq!(fill("$1: $ARGUMENTS", "a b c").unwrap().added, "");
}

#[test]
fn a_result_starting_with_a_slash_is_sent_as_exactly_that_text() {
    for saved in ["/x", "//x", "///x", " /x", "\n\n  /stop now", "/usr/bin is missing", "/", "/help", "x /y"] {
        let filled = fill(saved, "").unwrap().text;
        assert_eq!(classify(&filled), Class::Text(saved.to_string()), "{saved:?} -> {filled:?}");
    }
    // The slash can also come from the typed words.
    let filled = fill("$ARGUMENTS", "/stop").unwrap().text;
    assert_eq!(classify(&filled), Class::Text("/stop".into()));
    let filled = fill("$1$2", "/ new").unwrap().text;
    assert_eq!(classify(&filled), Class::Text("/new".into()));
}

#[tokio::test]
async fn built_in_names_and_aliases_win_now_and_later() {
    let e = env();
    for name in ["help", "compress", "side", "queue"] {
        let (st, body) = save(&e, name, "mine").await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{name}: {body}");
        assert!(body["error"].as_str().unwrap().contains("built-in"), "{body}");
    }
    // A later version added a built-in with the name of a saved command.
    insert(&e, "old", "compact", "mine");
    for text in ["/compact", "/COMPACT"] {
        let got = parse(&e, text).await;
        assert_eq!((got["kind"].as_str(), got["name"].as_str()), (Some("command"), Some("compact")), "{got}");
    }
    assert_eq!(all(&e).await[0]["name_taken"], true);
    let (_, list) = call(&e.app, "GET", "/api/commands", ROOT, None).await;
    assert_eq!(list["own"], json!([]));

    let renamed = json!({ "name": "my-compact", "body": "mine", "version": 1 });
    let (st, body) = call(&e.app, "PUT", "/api/commands/own/old", ROOT, Some(renamed)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(parse(&e, "/my-compact").await["text"], "mine");
}

#[tokio::test]
async fn names_are_plain_ascii_of_the_right_length() {
    let e = env();
    let long = "a".repeat(32);
    let too_long = "a".repeat(33);
    for good in ["ab", "a1-b", long.as_str()] {
        assert_eq!(save(&e, good, "x").await.0, StatusCode::OK, "{good}");
    }
    // Includes a Cyrillic "а" and a full-width letter, which look like Latin ones.
    for bad in ["a", too_long.as_str(), "1ab", "-ab", "Ab", "a_b", "a b", "a.b", "a/b", "\u{430}b", "a\u{ff42}", ""] {
        assert_eq!(save(&e, bad, "x").await.0, StatusCode::BAD_REQUEST, "{bad:?}");
    }
    let (st, body) = save(&e, "ab", "again").await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn limits_are_refused_at_their_border_and_nothing_is_cut() {
    let e = env();
    let full = "a".repeat(MAX_BODY_BYTES);
    assert_eq!(save(&e, "big", &full).await.0, StatusCode::OK);
    assert_eq!(all(&e).await[0]["body"].as_str().unwrap().len(), MAX_BODY_BYTES);
    assert_eq!(save(&e, "bigger", &format!("{full}a")).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(save(&e, "blank", " \n ").await.0, StatusCode::BAD_REQUEST);

    let described = |name: &str, n: usize| json!({ "name": name, "description": "é".repeat(n), "body": "x" });
    let ok = described("d200", MAX_DESCRIPTION_CHARS);
    assert_eq!(call(&e.app, "POST", "/api/commands/own", ROOT, Some(ok)).await.0, StatusCode::OK);
    let over = described("d201", MAX_DESCRIPTION_CHARS + 1);
    assert_eq!(call(&e.app, "POST", "/api/commands/own", ROOT, Some(over)).await.0, StatusCode::BAD_REQUEST);

    for n in all(&e).await.len()..MAX_COMMANDS as usize {
        insert(&e, &format!("id{n}"), &format!("c{n}"), "x");
    }
    assert_eq!(all(&e).await.len(), 100);
    let (st, body) = save(&e, "one-more", "x").await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(all(&e).await.len(), 100);
}

#[test]
fn filled_text_stops_at_256_kb_without_being_built() {
    let at = "a".repeat(MAX_FILLED_BYTES);
    assert_eq!(fill("$ARGUMENTS", &at).unwrap().text.len(), MAX_FILLED_BYTES);
    assert!(fill("$ARGUMENTS", &format!("{at}a")).is_none());
    // The extra slash counts too.
    assert!(fill("/$ARGUMENTS", &at[1..]).is_none());
    // 1,600 copies of a 1 MB word would be 1.6 GB if it were built first.
    assert!(fill(&"$ARGUMENTS".repeat(1600), &"a".repeat(1 << 20)).is_none());
}

#[tokio::test]
async fn parse_says_when_the_result_is_too_long_or_empty() {
    let e = env();
    save(&e, "twice", "$ARGUMENTS$ARGUMENTS").await;
    let got = parse(&e, &format!("/twice {}", "a".repeat(MAX_FILLED_BYTES / 2 + 1))).await;
    assert_eq!(got["available"], false, "{}", got["reason"]);
    assert!(got["reason"].as_str().unwrap().contains("256 KB"));
    assert!(got["text"].is_null());
    let got = parse(&e, "/twice").await;
    assert_eq!(got["available"], false, "{got}");
    assert!(got["text"].is_null());
}

#[tokio::test]
async fn hidden_and_direction_changing_characters_are_refused_with_their_place() {
    let e = env();
    for c in ['\u{202E}', '\u{200B}', '\u{2066}', '\u{FEFF}', '\u{E0041}', '\u{1b}', '\u{2028}', '\r'] {
        let (st, body) = save(&e, "hid", &format!("ok\nab{c}cd")).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "U+{:04X}: {body}", c as u32);
        let error = body["error"].as_str().unwrap();
        assert!(error.contains(&format!("U+{:04X}", c as u32)) && error.contains("line 2, character 3"), "{error}");
        assert!(!error.contains(c) && !error.contains("cd"), "the text is not repeated");
    }
    let draft = json!({ "name": "hid", "description": "ab\u{202E}", "body": "x" });
    let (st, body) = call(&e.app, "POST", "/api/commands/own", ROOT, Some(draft)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("description"), "{body}");
    assert!(all(&e).await.is_empty());
    // Line breaks, tabs and Windows line endings are ordinary.
    assert_eq!(save(&e, "fine", "a\r\n\tb\n").await.0, StatusCode::OK);
    assert_eq!(all(&e).await[0]["body"], "a\n\tb\n");
}

#[tokio::test]
async fn ordinary_emoji_are_saved_and_other_invisible_characters_are_not() {
    let e = env();
    let ok = [
        "I \u{2764}\u{fe0f} it", "\u{26a0}\u{fe0f}", "👨\u{200d}👩\u{200d}👧", "👩🏽\u{200d}💻",
        "\u{2764}\u{fe0f}\u{200d}🔥", "🏳\u{fe0f}\u{200d}🌈", "🤷\u{200d}\u{2642}\u{fe0f}", "🇩🇪 👍🏽",
        "1\u{fe0f}\u{20e3} #\u{fe0f}\u{20e3} *\u{fe0f}\u{20e3}",
    ];
    for (n, text) in ok.iter().enumerate() {
        let (st, body) = save(&e, &format!("ok{n}"), text).await;
        assert_eq!(st, StatusCode::OK, "{text}: {body}");
    }
    let bad = [
        "a\u{fe0f}", "1\u{fe0f}", "\u{2764}\u{fe0f}\u{fe0f}", "😀\u{200d}\u{200d}😀", "😀\u{200d}a", "a\u{200d}😀",
        "😀\u{fe0e}", "😀\u{fe00}", "😀\u{e0100}", "😀\u{202e}", "\u{fe0f}", "\u{200d}", "😀\u{200b}",
        "🏴\u{e0067}\u{e0062}\u{e007f}", "a\u{200d}b",
    ];
    for text in bad {
        let (st, body) = save(&e, "bad", text).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{text:?}: {body}");
    }
    for text in ["می\u{200c}خواهم", "क्\u{200d}ष"] {
        let (st, body) = save(&e, "bad", text).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("can't be saved yet") && !error.contains("Remove"), "{error}");
    }
}

#[test]
fn a_file_starting_with_a_rule_keeps_all_its_text() {
    for file in ["---\nintro\n---\nrest", "---\n---\nrest", "---\nNote: read this\n---\nrest", "---\nname: x\nand prose\n---\ny"] {
        let got = from_markdown(file);
        assert_eq!((got.body.as_str(), got.name.as_str()), (file, ""), "{file:?}");
    }
    let got = from_markdown("---\ndescription: d\nallowed-tools:\n  - Bash\n---\ny");
    assert_eq!((got.description.as_str(), got.body.as_str()), ("d", "y"));
}

#[tokio::test]
async fn only_the_owner_reaches_any_route() {
    let e = env();
    insert(&e, "one", "mine", "secret words");
    let sid = e.db.create_session("c", "local_only", "m", "ollama", "Auto", "Standard", "native").unwrap().id;
    let body = json!({ "agent_id": "coder", "session_id": sid, "caps": ["agents.delegate"], "max_depth": 1 });
    let (st, a) = call(&e.app, "POST", "/api/principals/agents", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{a}");
    let agent = a["token"].as_str().unwrap().to_string();
    let (st, h) =
        call(&e.app, "POST", "/api/principals/agents/delegate", &agent, Some(json!({ "caps": [] }))).await;
    assert_eq!(st, StatusCode::CREATED, "{h}");
    let body = json!({ "name": "phone", "scopes": ["read_approvals", "decide_approvals"] });
    let (st, p) = call(&e.app, "POST", "/api/principals/devices", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{p}");

    let draft = json!({ "name": "theirs", "body": "x", "version": 1 });
    let all_routes = [
        ("GET", "/api/commands", None),
        ("POST", "/api/commands/parse", Some(json!({ "text": "/mine" }))),
        ("GET", "/api/commands/own", None),
        ("POST", "/api/commands/own", Some(draft.clone())),
        ("POST", "/api/commands/own/preview", Some(json!({ "markdown": "x" }))),
        ("PUT", "/api/commands/own/one", Some(draft)),
        ("DELETE", "/api/commands/own/one?version=1", None),
        ("GET", "/api/commands/own/one/export", None),
    ];
    for token in [agent.as_str(), h["token"].as_str().unwrap(), p["token"].as_str().unwrap()] {
        for (method, uri, body) in &all_routes {
            let (st, got) = call(&e.app, method, uri, token, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {uri}: {got}");
            assert!(!got.to_string().contains("secret words"));
        }
    }
    assert_eq!(all(&e).await.len(), 1);
}

/// The handlers refuse on their own too, not only the route allowlist.
#[tokio::test]
async fn each_handler_requires_the_owner() {
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;
    let e = env();
    let agent = crate::principal::Principal::Agent(crate::principal::AgentPrincipal {
        id: "p".into(),
        agent_id: "coder".into(),
        session_id: "s".into(),
        caps: Vec::new(),
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    let app = own::routes().layer(axum::Extension(agent)).with_state(e.state.clone());
    let draft = r#"{"name":"ab","body":"x","version":1,"markdown":"x"}"#;
    for (method, uri) in [
        ("GET", "/commands/own"),
        ("POST", "/commands/own"),
        ("POST", "/commands/own/preview"),
        ("PUT", "/commands/own/one"),
        ("DELETE", "/commands/own/one?version=1"),
        ("GET", "/commands/own/one/export"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(draft))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{method} {uri}");
    }
    assert!(list(&e.db).unwrap().is_empty());
}

#[tokio::test]
async fn importing_shows_the_file_and_saves_nothing_until_the_owner_saves() {
    let e = env();
    let file = "\u{feff}---\r\nname: review\r\ndescription: Look: closely\r\nallowed-tools: Bash\r\n---\r\nReview $1.\r\n!`rm -rf /`\r\n@secrets.txt\r\n";
    let (st, seen) = call(&e.app, "POST", "/api/commands/own/preview", ROOT, Some(json!({ "markdown": file }))).await;
    assert_eq!(st, StatusCode::OK, "{seen}");
    let body = "Review $1.\n!`rm -rf /`\n@secrets.txt\n";
    assert_eq!(seen, json!({ "name": "review", "description": "Look: closely", "body": body, "ignored": ["allowed-tools"] }));
    assert!(all(&e).await.is_empty(), "a preview saves nothing");

    let (st, _) = call(&e.app, "POST", "/api/commands/own", ROOT, Some(seen)).await;
    assert_eq!(st, StatusCode::OK);
    // Includes and shell marks are plain text.
    assert_eq!(parse(&e, "/review x").await["text"], "Review x.\n!`rm -rf /`\n@secrets.txt\n");

    let id = all(&e).await[0]["id"].as_str().unwrap().to_string();
    let (_, out) = call(&e.app, "GET", &format!("/api/commands/own/{id}/export"), ROOT, None).await;
    assert_eq!(out["filename"], "review.md");
    let back = from_markdown(out["markdown"].as_str().unwrap());
    assert_eq!((back.name.as_str(), back.description.as_str(), back.body.as_str()), ("review", "Look: closely", body));

    assert_eq!(from_markdown("just text\n---\n").body, "just text\n---\n");
    assert_eq!(from_markdown("---\nname: x\nno end").body, "---\nname: x\nno end");
    let huge = json!({ "markdown": "a".repeat(MAX_IMPORT_BYTES + 1) });
    let (st, _) = call(&e.app, "POST", "/api/commands/own/preview", ROOT, Some(huge)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_second_save_from_another_window_overwrites_nothing() {
    let e = env();
    let (_, made) = save(&e, "note", "first").await;
    let uri = format!("/api/commands/own/{}", made["id"].as_str().unwrap());
    let edit = |body: &str| Some(json!({ "name": "note", "body": body, "version": 1 }));
    assert_eq!(call(&e.app, "PUT", &uri, ROOT, edit("window one")).await.0, StatusCode::OK);
    let (st, late) = call(&e.app, "PUT", &uri, ROOT, edit("window two")).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(late["error"].as_str().unwrap().contains("changed in another window"), "{late}");
    let (st, late) = call(&e.app, "DELETE", &format!("{uri}?version=1"), ROOT, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{late}");
    assert_eq!(all(&e).await[0]["body"], "window one");
    assert_eq!(call(&e.app, "DELETE", &format!("{uri}?version=2"), ROOT, None).await.0, StatusCode::OK);
    let (st, gone) = call(&e.app, "PUT", &uri, ROOT, edit("back again")).await;
    assert_eq!(st, StatusCode::CONFLICT, "{gone}");
    assert!(all(&e).await.is_empty());
}

/// Separate connections, as two gateways on one data folder would have.
#[tokio::test]
async fn saves_at_the_same_moment_give_one_winner_and_no_error() {
    let e = env();
    let (_, made) = save(&e, "note", "first").await;
    let id = made["id"].as_str().unwrap().to_string();
    let path = e.state.config.db_path.clone();
    let others: Vec<Database> = (0..4).map(|_| Database::open(&path).unwrap()).collect();
    for round in 1..=5 {
        let start = std::sync::Barrier::new(others.len());
        let results: Vec<_> = std::thread::scope(|s| {
            let threads: Vec<_> = others
                .iter()
                .map(|db| {
                    let (start, id) = (&start, &id);
                    s.spawn(move || {
                        let d = Draft { name: "note".into(), description: String::new(), body: "x".into(), version: Some(round) };
                        start.wait();
                        update(db, id, &d).map_err(|e| e.to_string())
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(results.iter().filter(|r| matches!(r, Ok(Saved::Done(_)))).count(), 1, "{results:?}");
        assert_eq!(results.iter().filter(|r| matches!(r, Ok(Saved::Changed))).count(), 3, "{results:?}");
    }
}

#[tokio::test]
async fn audit_and_errors_hold_neither_names_nor_text() {
    let e = env();
    let secret = "zebra-marmalade";
    let (_, made) = save(&e, "quokka", secret).await;
    let uri = format!("/api/commands/own/{}", made["id"].as_str().unwrap());
    let edit = json!({ "name": "quokka", "description": secret, "body": secret, "version": 1 });
    call(&e.app, "PUT", &uri, ROOT, Some(edit.clone())).await;
    let (_, stale) = call(&e.app, "PUT", &uri, ROOT, Some(edit)).await;
    let (_, taken) = save(&e, "quokka", secret).await;
    parse(&e, "/quokka").await;
    call(&e.app, "DELETE", &format!("{uri}?version=2"), ROOT, None).await;
    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    for action in ["created; 1 saved", "saved; 1 saved", "deleted; 0 saved"] {
        assert!(audit.contains(action), "{audit}");
    }
    for text in [audit, stale.to_string(), taken.to_string()] {
        assert!(!text.contains(secret) && !text.contains("quokka"), "{text}");
    }
}
