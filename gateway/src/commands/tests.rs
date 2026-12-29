use super::*;
use crate::btw::tests::{call, env, ROOT};
use axum::http::StatusCode;
use serde_json::Value;

fn command(word: &str, args: &str) -> Class {
    Class::Command { word: word.into(), args: args.into() }
}

#[test]
fn reads_commands_messages_and_unknowns() {
    assert_eq!(classify("/help"), command("help", ""));
    assert_eq!(classify("  /COMPRESS "), command("compact", ""));
    assert_eq!(classify("/config"), command("settings", ""));
    assert_eq!(classify("/autocompact"), command("autocompact", ""));
    assert_eq!(classify("/autocompact 50%"), command("autocompact", "50%"));
    assert_eq!(classify("/side what is it doing?"), command("btw", "what is it doing?"));
    assert_eq!(classify("/btw\nline"), command("btw", "line"));
    for unknown in ["/nope", "/ask why", "/message", "/memories", "/stop.", "/", "/$", "/$review"] {
        assert!(matches!(classify(unknown), Class::Unknown(_)), "{unknown}");
    }
}

#[test]
fn double_slash_and_paths_are_ordinary_messages() {
    assert_eq!(classify("//stop"), Class::Text("/stop".into()));
    assert_eq!(classify("//usr is odd"), Class::Text("/usr is odd".into()));
    for text in ["look in /usr/bin please", "/usr/bin is missing", "/etc.conf is wrong", "/* a comment */", "hi"] {
        assert_eq!(classify(text), Class::Text(text.into()), "{text}");
    }
}

#[test]
fn near_matches_and_no_name_is_used_twice() {
    assert_eq!(near("aprovals"), vec!["approvals"]);
    assert!(near("sett").contains(&"settings"));
    for name in ["tasks", "context", "voice"] {
        let found = lookup(name).unwrap_or_else(|| panic!("/{name} is missing"));
        assert!(!found.takes_args, "/{name}");
        assert_eq!(found.group, "Go to", "/{name}");
    }
    assert!(near("zzzzzzzz").is_empty());
    let mut names: Vec<&str> =
        COMMANDS.iter().flat_map(|c| std::iter::once(c.name).chain(c.aliases.iter().copied())).collect();
    let n = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), n);
    assert!(lookup("ask").is_none() && lookup("memories").is_none());
}

fn entry<'a>(list: &'a Value, name: &str) -> &'a Value {
    list["commands"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap()
}

#[tokio::test]
async fn each_command_says_whether_it_is_available_and_why() {
    let e = env();
    let (st, list) = call(&e.app, "GET", "/api/commands", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(list["commands"].as_array().unwrap().len(), COMMANDS.len());
    for c in list["commands"].as_array().unwrap() {
        let needs_chat = ["compact", "autocompact", "stop", "btw", "branch"].contains(&c["name"].as_str().unwrap());
        assert_eq!(c["available"], !needs_chat, "{c}");
        assert_eq!(c["reason"].as_str(), needs_chat.then_some("Open or start a chat first."), "{c}");
    }

    let sid = e.db.create_session("c", "local_only", "m", "ollama", "Auto", "Standard", "native").unwrap().id;
    let uri = format!("/api/commands?session_id={}", sid);
    let (_, idle) = call(&e.app, "GET", &uri, ROOT, None).await;
    assert_eq!(entry(&idle, "btw")["available"], true);
    assert_eq!(entry(&idle, "compact")["available"], true);
    assert_eq!(entry(&idle, "stop")["reason"], "Nothing is running in this chat.");

    e.state.agents.runs.begin(&sid).ok().unwrap();
    let (_, busy) = call(&e.app, "GET", &uri, ROOT, None).await;
    assert_eq!(entry(&busy, "stop")["available"], true);
}

#[tokio::test]
async fn parse_never_turns_a_command_into_a_message() {
    let e = env();
    let parse = |text: &str| {
        let app = e.app.clone();
        let body = json!({ "text": text });
        async move { call(&app, "POST", "/api/commands/parse", ROOT, Some(body)).await.1 }
    };
    let unknown = parse("/aprovals now").await;
    assert_eq!(unknown["kind"], "unknown");
    assert!(unknown["text"].is_null(), "there is nothing to send");
    assert_eq!(unknown["near"], json!(["approvals"]));
    assert!(unknown["message"].as_str().unwrap().starts_with("Unknown command /aprovals."));
    let extra = parse("/new please").await;
    assert_eq!((extra["kind"].as_str(), extra["available"].as_bool()), (Some("command"), Some(false)), "{extra}");
    assert_eq!(parse("//new").await, json!({ "kind": "text", "text": "/new" }));
    assert!(e.db.list_sessions().unwrap().is_empty(), "parsing runs nothing");
}
