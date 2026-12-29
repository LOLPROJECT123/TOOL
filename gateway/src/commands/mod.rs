//! Slash commands (#110): the one list of commands, and how composer text is
//! read.
//!
//! A command only calls a feature the web app already has, with the same
//! authority and confirmations as its button: nothing here runs anything.
//! `POST /api/commands/parse` says whether text is a message, a command or an
//! unknown command. Only a message is ever sent to a model.

#[cfg(test)]
mod tests;
#[cfg(test)]
mod own_tests;
pub mod own;

use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/commands", get(list_handler))
        .route("/commands/parse", post(parse_handler))
        .merge(own::routes())
}

/// What a command needs before it can do anything.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Needs {
    Nothing,
    Chat,
    RunningReply,
}

pub struct Command {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub group: &'static str,
    pub help: &'static str,
    /// Takes text after the name.
    pub takes_args: bool,
    needs: Needs,
}

const fn cmd(
    name: &'static str,
    aliases: &'static [&'static str],
    group: &'static str,
    help: &'static str,
    needs: Needs,
) -> Command {
    Command { name, aliases, group, help, takes_args: false, needs }
}

/// Every command that does something today. Never add one that does nothing.
pub const COMMANDS: &[Command] = &[
    cmd("help", &[], "Help", "Show the list of commands.", Needs::Nothing),
    cmd("new", &[], "Chat", "Start a new chat.", Needs::Nothing),
    cmd("sessions", &[], "Chat", "Show your chats and search them.", Needs::Nothing),
    cmd("compact", &["compress"], "Chat", "Tuck away earlier messages in this chat.", Needs::Chat),
    Command {
        name: "autocompact",
        aliases: &[],
        group: "Chat",
        help: "Say how automatic compaction is set for this chat, or set on, off or a percent.",
        takes_args: true,
        needs: Needs::Chat,
    },
    cmd("stop", &[], "Chat", "Stop the reply that is being written.", Needs::RunningReply),
    Command {
        name: "btw",
        aliases: &["side"],
        group: "Chat",
        help: "Ask a side question about this chat without changing it.",
        takes_args: true,
        needs: Needs::Chat,
    },
    Command {
        name: "branch",
        aliases: &["fork"],
        group: "Chat",
        help: "Copy this chat and go on in the copy.",
        takes_args: true,
        needs: Needs::Chat,
    },
    cmd("model", &[], "Settings", "Jump to the model picker.", Needs::Nothing),
    cmd("settings", &["config"], "Settings", "Open Settings.", Needs::Nothing),
    cmd("usage", &[], "Go to", "Open usage and cost figures, in either layout.", Needs::Nothing),
    cmd("approvals", &[], "Go to", "Open Terminal & Sandbox, where approvals are listed.", Needs::Nothing),
    cmd("skills", &[], "Go to", "Open where skills are managed: Terminal & Sandbox, or Plugins on the phone.", Needs::Nothing),
    cmd("memory", &[], "Go to", "Open the memory notes: in Terminal & Sandbox, or in Settings on the phone.", Needs::Nothing),
    cmd("agents", &[], "Go to", "Open the agents page.", Needs::Nothing),
    cmd("eval", &[], "Go to", "Open the Eval Arena.", Needs::Nothing),
    cmd("tasks", &[], "Go to", "Open your tasks, in the phone layout.", Needs::Nothing),
    cmd("context", &[], "Go to", "Open the Context page, in the full layout.", Needs::Nothing),
    cmd("voice", &[], "Go to", "Open voice, or its settings in the full layout.", Needs::Nothing),
    cmd("queue", &[], "Chat", "Show the messages waiting to be sent in this chat.", Needs::Nothing),
];

const SURFACE: &str = "Web app";

pub fn lookup(word: &str) -> Option<&'static Command> {
    let w = word.to_lowercase();
    COMMANDS.iter().find(|c| c.name == w || c.aliases.contains(&w.as_str()))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Context {
    pub has_chat: bool,
    pub reply_running: bool,
}

fn unavailable(c: &Command, ctx: Context) -> Option<String> {
    let no_chat = || Some("Open or start a chat first.".to_string());
    match c.needs {
        Needs::Nothing => None,
        Needs::Chat | Needs::RunningReply if !ctx.has_chat => no_chat(),
        Needs::RunningReply if !ctx.reply_running => Some("Nothing is running in this chat.".into()),
        Needs::Chat | Needs::RunningReply => None,
    }
}

#[derive(Debug, PartialEq)]
pub enum Class {
    /// A normal message: send this text.
    Text(String),
    Command { word: String, args: String },
    Unknown(String),
}

/// Read composer text. `//x` is the literal message `/x` (only that one slash is
/// taken away, so the rest arrives exactly as written); a first word holding
/// a path or a file name (`/usr/bin`, `/etc.conf`) is part of a message.
pub fn classify(text: &str) -> Class {
    let t = text.trim();
    let Some(rest) = t.strip_prefix('/') else {
        return Class::Text(text.to_string());
    };
    if rest.starts_with('/') {
        return Class::Text(text.replacen('/', "", 1));
    }
    let (word, args) = match rest.split_once(char::is_whitespace) {
        Some((w, a)) => (w, a.trim()),
        None => (rest, ""),
    };
    let stem = word.trim_end_matches(['.', ',', '!', '?', ':', ';']);
    if word.contains(['/', '\\']) || stem.contains('.') {
        return Class::Text(text.to_string());
    }
    if word.is_empty() && args.is_empty() {
        return Class::Unknown(String::new());
    }
    // `$` marks a skill entry, which is chosen from the list, never typed to a model.
    if !word.chars().next().is_some_and(|c| c.is_alphabetic() || c == '$') {
        return Class::Text(text.to_string());
    }
    match lookup(word) {
        Some(c) => Class::Command { word: c.name.to_string(), args: args.to_string() },
        None => Class::Unknown(word.chars().take(64).collect()),
    }
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitute = prev + usize::from(ca != *cb);
            prev = row[j + 1];
            row[j + 1] = substitute.min(row[j] + 1).min(row[j + 1] + 1);
        }
    }
    row[b.len()]
}

/// Up to three command names close to `word`.
pub fn near(word: &str) -> Vec<&'static str> {
    let w = word.to_lowercase();
    if w.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<(usize, &'static str)> = COMMANDS
        .iter()
        .filter_map(|c| {
            std::iter::once(c.name)
                .chain(c.aliases.iter().copied())
                .map(|n| if n.starts_with(&w) { 0 } else { distance(&w, n) })
                .min()
                .filter(|d| *d <= 2)
                .map(|d| (d, c.name))
        })
        .collect();
    out.sort();
    out.into_iter().take(3).map(|(_, n)| n).collect()
}

fn context(state: &AppState, session_id: Option<&str>) -> Context {
    let id = session_id.filter(|s| !s.is_empty());
    let has_chat = id.is_some_and(|s| matches!(state.db.get_session(s), Ok(Some(_))));
    let reply_running = has_chat && id.is_some_and(|s| state.agents.runs.is_working(s));
    Context { has_chat, reply_running }
}

#[derive(Debug, Serialize)]
struct SkillEntry {
    name: String,
    help: String,
    on: bool,
    available: bool,
    reason: Option<String>,
}

/// Approved skills, as `$name` entries. Choosing one only turns on the
/// existing per-chat switch.
fn skill_entries(state: &AppState, session_id: Option<&str>, ctx: Context) -> Vec<SkillEntry> {
    let Ok(all) = crate::skill_packs::store::list(&state.db) else { return Vec::new() };
    let on: Vec<String> = match session_id.filter(|_| ctx.has_chat) {
        Some(s) => crate::skill_packs::store::session_skills(&state.db, s)
            .map(|v| v.into_iter().filter(|k| k.on).map(|k| k.name).collect())
            .unwrap_or_default(),
        None => Vec::new(),
    };
    all.iter()
        .filter_map(|s| {
            let name = s["name"].as_str()?.to_string();
            let active = s["active_version_id"].as_str()?;
            let help = s["versions"]
                .as_array()
                .and_then(|v| v.iter().find(|x| x["id"] == active))
                .and_then(|v| v["description"].as_str())
                .unwrap_or("")
                .chars()
                .take(160)
                .collect();
            Some(SkillEntry {
                on: on.contains(&name),
                name,
                help,
                available: ctx.has_chat,
                reason: (!ctx.has_chat).then(|| "Open or start a chat first.".into()),
            })
        })
        .collect()
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    session_id: Option<String>,
}

async fn list_handler(_o: OwnerOnly, State(state): State<AppState>, Query(q): Query<ListQuery>) -> impl IntoResponse {
    let ctx = context(&state, q.session_id.as_deref());
    let commands: Vec<_> = COMMANDS
        .iter()
        .map(|c| {
            let reason = unavailable(c, ctx);
            json!({
                "name": c.name, "aliases": c.aliases, "group": c.group, "help": c.help,
                "where": SURFACE, "takes_args": c.takes_args,
                "available": reason.is_none(), "reason": reason,
            })
        })
        .collect();
    // The owner's own commands, without those a built-in name now covers.
    let (own, own_error) = match own::list(&state.db) {
        Ok(all) => {
            let shown: Vec<_> = all
                .into_iter()
                .filter(|o| !o.name_taken)
                .map(|o| json!({ "name": o.name, "help": o.description, "yours": true }))
                .collect();
            (shown, None)
        }
        Err(_) => (Vec::new(), Some("Your own commands could not be read.")),
    };
    Json(json!({
        "commands": commands, "skills": skill_entries(&state, q.session_id.as_deref(), ctx),
        "own": own, "own_error": own_error,
    }))
}

#[derive(Debug, Deserialize)]
struct ParseReq {
    text: String,
    session_id: Option<String>,
}

async fn parse_handler(_o: OwnerOnly, State(state): State<AppState>, Json(req): Json<ParseReq>) -> impl IntoResponse {
    let v = match classify(&req.text) {
        Class::Text(text) => json!({ "kind": "text", "text": text }),
        Class::Command { word, args } => {
            let Some(c) = lookup(&word) else {
                return Json(json!({ "kind": "unknown", "name": word, "near": [], "message": "Unknown command." })).into_response();
            };
            let reason = if !args.is_empty() && !c.takes_args {
                Some(format!("/{} takes no text after it. To send this as a message, start it with //.", c.name))
            } else {
                unavailable(c, context(&state, req.session_id.as_deref()))
            };
            json!({ "kind": "command", "name": c.name, "args": args, "available": reason.is_none(), "reason": reason })
        }
        // Built-in names are matched first, so an own command cannot take one.
        Class::Unknown(word) => {
            match own::parse(&state.db, &req.text) {
                Ok(Some(v)) => return Json(v).into_response(),
                Ok(None) => {}
                Err(_) => {
                    let error = json!({ "error": "Could not read your commands." });
                    return (StatusCode::INTERNAL_SERVER_ERROR, Json(error)).into_response();
                }
            }
            let near = near(&word);
            let hint = if near.is_empty() {
                "Type /help to see the commands.".to_string()
            } else {
                format!("Did you mean {}?", near.iter().map(|n| format!("/{}", n)).collect::<Vec<_>>().join(", "))
            };
            json!({
                "kind": "unknown", "name": word, "near": near,
                "message": format!("Unknown command /{}. {} To send this as a message, start it with //.", word, hint),
            })
        }
    };
    Json(v).into_response()
}
