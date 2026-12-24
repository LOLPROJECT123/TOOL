//! The owner's own commands (#110): a saved text with a name. `/name words`
//! fills the words in and hands the text back for the message box. Nothing
//! here sends or runs anything.
//!
//! The text is chat content: it lives in the local database only, and never
//! reaches logs, the audit log or error messages. Every route is owner only.

use crate::api::AppState;
use crate::db::Database;
use crate::principal::OwnerOnly;
use crate::skill_packs::scan::is_hidden_char;
use anyhow::Result;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const MAX_COMMANDS: i64 = 100;
pub const MAX_BODY_BYTES: usize = 16 * 1024;
pub const MAX_DESCRIPTION_CHARS: usize = 200;
pub const MAX_FILLED_BYTES: usize = 256 * 1024;
/// An import file: the text plus room for its header lines.
pub const MAX_IMPORT_BYTES: usize = 64 * 1024;

const CHANGED: &str = "This command was changed in another window (or deleted there). Nothing was overwritten.";

pub fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS own_commands (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            description TEXT NOT NULL,
            body TEXT NOT NULL,
            version INTEGER NOT NULL
        );",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct Own {
    pub id: String,
    pub name: String,
    pub description: String,
    pub body: String,
    pub version: i64,
    /// A built-in command has this name, so this one cannot be used until renamed.
    pub name_taken: bool,
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Own> {
    let name: String = r.get(1)?;
    Ok(Own {
        id: r.get(0)?,
        name_taken: super::lookup(&name).is_some(),
        name,
        description: r.get(2)?,
        body: r.get(3)?,
        version: r.get(4)?,
    })
}

const COLUMNS: &str = "SELECT id, name, description, body, version FROM own_commands";

pub fn list(db: &Database) -> Result<Vec<Own>> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(&format!("{COLUMNS} ORDER BY name"))?;
        let rows = stmt.query_map([], row)?.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

fn by_id(db: &Database, id: &str) -> Result<Option<Own>> {
    db.with_conn(|c| Ok(c.query_row(&format!("{COLUMNS} WHERE id = ?1"), params![id], row).optional()?))
}

fn by_name(db: &Database, name: &str) -> Result<Option<Own>> {
    db.with_conn(|c| Ok(c.query_row(&format!("{COLUMNS} WHERE name = ?1"), params![name], row).optional()?))
}

// ---- checking ----

/// Lower-case ASCII only, so no name can look like another.
fn check_name(name: &str) -> std::result::Result<(), String> {
    let ok = (2..=32).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        return Err("A name is 2 to 32 characters: lower-case letters a to z, digits and hyphens, starting with a letter.".into());
    }
    if super::lookup(name).is_some() {
        return Err(format!("/{name} is a built-in command. Choose another name."));
    }
    Ok(())
}

/// Symbols and pictures that emoji are made of, skin tones included.
fn is_emoji(c: char) -> bool {
    matches!(c as u32, 0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2300..=0x23FF | 0x2B00..=0x2BFF | 0x2190..=0x21FF
        | 0x25A0..=0x25FF | 0x2934 | 0x2935 | 0x3030 | 0x303D | 0x3297 | 0x3299 | 0xA9 | 0xAE | 0x203C | 0x2049 | 0x2122 | 0x2139)
}

/// The two invisible characters ordinary emoji are written with: U+FE0F after
/// an emoji or inside a keycap, and U+200D between two emoji.
pub(crate) fn part_of_emoji(all: &[char], i: usize) -> bool {
    let back = |n: usize| i.checked_sub(n).map(|k| all[k]);
    let next = all.get(i + 1).copied();
    match all[i] {
        '\u{FE0F}' => {
            back(1).is_some_and(is_emoji)
                || (back(1).is_some_and(|c| c.is_ascii_digit() || c == '#' || c == '*') && next == Some('\u{20E3}'))
        }
        '\u{200D}' => {
            let before = if back(1) == Some('\u{FE0F}') { back(2) } else { back(1) };
            before.is_some_and(is_emoji) && next.is_some_and(is_emoji)
        }
        _ => false,
    }
}

/// Says where the first hidden or direction-changing character is.
fn check_hidden(what: &str, text: &str, lines: bool) -> std::result::Result<(), String> {
    let all: Vec<char> = text.chars().collect();
    let (mut line, mut column) = (1, 0);
    for (i, &c) in all.iter().enumerate() {
        column += 1;
        if (is_hidden_char(c) && !part_of_emoji(&all, i)) || (!lines && matches!(c, '\n' | '\t')) {
            let code = c as u32;
            // A joiner inside a word of another script is ordinary writing.
            let in_writing = |n: Option<&char>| n.is_some_and(|c| !c.is_ascii() && !is_emoji(*c) && !is_hidden_char(*c));
            let before = i.checked_sub(1).and_then(|k| all.get(k));
            if matches!(c, '\u{200C}' | '\u{200D}') && (in_writing(before) || in_writing(all.get(i + 1))) {
                return Err(format!(
                    "The {what} has a joiner (U+{code:04X}) at line {line}, character {column}. Some writing, such as Persian or Hindi, needs it, and text that uses it can't be saved yet."
                ));
            }
            return Err(format!(
                "The {what} has a hidden, control or direction-changing character (U+{code:04X}) at line {line}, character {column}. Remove it to save."
            ));
        }
        if c == '\n' {
            line += 1;
            column = 0;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
pub struct Draft {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub body: String,
    /// The version being edited. Absent when creating.
    #[serde(default)]
    pub version: Option<i64>,
}

/// The draft as it would be saved, or why it cannot be.
fn checked(d: &Draft) -> std::result::Result<Draft, String> {
    let name = d.name.trim().to_string();
    check_name(&name)?;
    let description = d.description.trim().to_string();
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(format!("The description is too long ({MAX_DESCRIPTION_CHARS} characters at most)."));
    }
    check_hidden("description", &description, false)?;
    let body = d.body.replace("\r\n", "\n");
    if body.trim().is_empty() {
        return Err("Type the text of the command.".into());
    }
    if body.len() > MAX_BODY_BYTES {
        return Err("The text is too long (16 KB at most).".into());
    }
    check_hidden("text", &body, true)?;
    Ok(Draft { name, description, body, version: d.version })
}

// ---- saving ----

#[derive(Debug, PartialEq)]
pub enum Saved {
    Done(String),
    Full,
    NameUsed,
    Changed,
}

fn name_used(c: &Connection, name: &str, except: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT 1 FROM own_commands WHERE name = ?1 AND id <> ?2",
        params![name, except],
        |_| Ok(()),
    )
    .optional()?
    .is_some())
}

/// Immediate: each of these reads before it writes.
fn write<T>(db: &Database, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    db.with_conn(|c| {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    })
}

/// `d` must already be `checked`.
fn create(db: &Database, d: &Draft) -> Result<Saved> {
    write(db, |c| {
        let n: i64 = c.query_row("SELECT COUNT(*) FROM own_commands", [], |r| r.get(0))?;
        if n >= MAX_COMMANDS {
            return Ok(Saved::Full);
        }
        if name_used(c, &d.name, "")? {
            return Ok(Saved::NameUsed);
        }
        let id = uuid::Uuid::new_v4().to_string();
        c.execute(
            "INSERT INTO own_commands (id, name, description, body, version) VALUES (?1, ?2, ?3, ?4, 1)",
            params![id, d.name, d.description, d.body],
        )?;
        Ok(Saved::Done(id))
    })
}

fn current_version(c: &Connection, id: &str) -> Result<Option<i64>> {
    Ok(c.query_row("SELECT version FROM own_commands WHERE id = ?1", params![id], |r| r.get(0)).optional()?)
}

/// `d` must already be `checked`.
pub(super) fn update(db: &Database, id: &str, d: &Draft) -> Result<Saved> {
    write(db, |c| {
        let now = current_version(c, id)?;
        if now.is_none() || now != d.version {
            return Ok(Saved::Changed);
        }
        if name_used(c, &d.name, id)? {
            return Ok(Saved::NameUsed);
        }
        c.execute(
            "UPDATE own_commands SET name = ?2, description = ?3, body = ?4, version = version + 1 WHERE id = ?1",
            params![id, d.name, d.description, d.body],
        )?;
        Ok(Saved::Done(id.to_string()))
    })
}

fn delete(db: &Database, id: &str, version: i64) -> Result<Saved> {
    write(db, |c| {
        if current_version(c, id)? != Some(version) {
            return Ok(Saved::Changed);
        }
        c.execute("DELETE FROM own_commands WHERE id = ?1", params![id])?;
        Ok(Saved::Done(id.to_string()))
    })
}

// ---- filling in ----

#[derive(Debug, PartialEq)]
pub struct Filled {
    /// For the message box. Text starting with `/` is written `//...`, which
    /// is read back as exactly the text itself and never as a command.
    pub text: String,
    /// Placeholders that had no word, such as `$2`.
    pub missing: Vec<String>,
    /// Typed words no placeholder used, added after the text.
    pub added: String,
}

enum Piece<'a> {
    Text(&'a str),
    All,
    Word(usize),
}

/// `$ARGUMENTS` and `$1` to `$9`. `$0`, `$10` and every other `$` stay as written.
fn pieces(template: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let (mut start, mut from) = (0, 0);
    while let Some(found) = template[from..].find('$') {
        let at = from + found;
        let rest = &template[at + 1..];
        let mut next = rest.chars();
        let (piece, len) = if rest.starts_with("ARGUMENTS") {
            (Piece::All, "$ARGUMENTS".len())
        } else {
            match (next.next(), next.next()) {
                (Some(d @ '1'..='9'), after) if !after.is_some_and(|c| c.is_ascii_digit()) => {
                    (Piece::Word(d as usize - '0' as usize), 2)
                }
                _ => {
                    from = at + 1;
                    continue;
                }
            }
        };
        out.push(Piece::Text(&template[start..at]));
        out.push(piece);
        start = at + len;
        from = start;
    }
    out.push(Piece::Text(&template[start..]));
    out
}

/// One pass over the saved text, so a typed `$1` stays as typed. Words are
/// split at spaces and line breaks; quotes do not group them. `None` when the
/// result would be over `MAX_FILLED_BYTES`; its size is worked out before
/// anything is built.
pub fn fill(template: &str, args: &str) -> Option<Filled> {
    let words: Vec<&str> = args.split_whitespace().collect();
    let pieces = pieces(template);
    let has_all = pieces.iter().any(|p| matches!(p, Piece::All));
    let mut used = [false; 9];
    let mut missing: Vec<String> = Vec::new();
    let mut parts: Vec<&str> = Vec::with_capacity(pieces.len());
    let mut note = |name: String| {
        if !missing.contains(&name) {
            missing.push(name);
        }
    };
    for piece in &pieces {
        match *piece {
            Piece::Text(t) => parts.push(t),
            Piece::All => {
                if args.is_empty() {
                    note("$ARGUMENTS".into());
                }
                parts.push(args);
            }
            Piece::Word(n) => {
                used[n - 1] = true;
                match words.get(n - 1) {
                    Some(w) => parts.push(w),
                    None => note(format!("${n}")),
                }
            }
        }
    }
    let added = if has_all {
        String::new()
    } else if used.iter().all(|u| !u) {
        args.to_string()
    } else {
        let left: Vec<&str> =
            words.iter().enumerate().filter(|(i, _)| !used.get(*i).copied().unwrap_or(false)).map(|(_, w)| *w).collect();
        left.join(" ")
    };
    let gap = if added.is_empty() { "" } else { "\n\n" };
    parts.push(gap);
    parts.push(&added);
    let slash_at = first_visible(&parts);
    let size = parts.iter().try_fold(usize::from(slash_at.is_some()), |n, p| n.checked_add(p.len()))?;
    if size > MAX_FILLED_BYTES {
        return None;
    }
    let mut text = String::with_capacity(size);
    for p in &parts {
        text.push_str(p);
    }
    if let Some(at) = slash_at {
        text.insert(at, '/');
    }
    Some(Filled { text, missing, added })
}

/// Where the first non-space character is, when it is a `/`.
fn first_visible(parts: &[&str]) -> Option<usize> {
    let mut before = 0;
    for p in parts {
        let rest = p.trim_start();
        if !rest.is_empty() {
            return rest.starts_with('/').then(|| before + p.len() - rest.len());
        }
        before += p.len();
    }
    None
}

/// The parser's answer for `/name words`, when `name` is one of the owner's
/// commands. The caller has already ruled out built-in commands.
pub fn parse(db: &Database, text: &str) -> Result<Option<serde_json::Value>> {
    let Some(rest) = text.trim().strip_prefix('/') else { return Ok(None) };
    let (word, args) = match rest.split_once(char::is_whitespace) {
        Some((w, a)) => (w, a.trim()),
        None => (rest, ""),
    };
    let Some(own) = by_name(db, &word.to_ascii_lowercase())? else { return Ok(None) };
    let refuse = |reason: &str| {
        json!({ "kind": "own", "name": own.name, "yours": true, "available": false, "reason": reason })
    };
    Ok(Some(match fill(&own.body, args) {
        None => refuse("With your words filled in, the text would be over 256 KB, so nothing was changed."),
        Some(f) if f.text.trim().is_empty() => {
            refuse("With nothing to fill in, this command is empty. Type words after its name.")
        }
        Some(f) => json!({
            "kind": "own", "name": own.name, "yours": true, "available": true, "reason": null,
            "text": f.text, "missing": f.missing, "added": f.added,
        }),
    }))
}

// ---- Markdown in and out ----

pub fn to_markdown(o: &Own) -> String {
    format!("---\nname: {}\ndescription: {}\n---\n{}", o.name, o.description, o.body)
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Imported {
    pub name: String,
    pub description: String,
    pub body: String,
    /// Header settings the file has that are not used.
    pub ignored: Vec<String>,
}

/// Every line reads as a setting (or continues one), and one of them is the
/// name or the description.
fn is_header(head: &str) -> bool {
    let key = |line: &str| {
        line.split_once(':').map(|(k, _)| k).filter(|k| {
            !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        }).map(str::to_string)
    };
    let mut named = false;
    for line in head.lines() {
        if line.trim().is_empty() || line.starts_with([' ', '\t', '-', '#']) {
            continue;
        }
        match key(line) {
            Some(k) => named |= k == "name" || k == "description",
            None => return false,
        }
    }
    named
}

pub fn from_markdown(file: &str) -> Imported {
    let text = file.strip_prefix('\u{feff}').unwrap_or(file).replace("\r\n", "\n");
    let mut out = Imported { name: String::new(), description: String::new(), body: String::new(), ignored: Vec::new() };
    let header = text.strip_prefix("---\n").and_then(|rest| {
        let mut at = 0;
        for line in rest.split_inclusive('\n') {
            if line.trim_end() == "---" {
                return Some((&rest[..at], &rest[at + line.len()..]));
            }
            at += line.len();
        }
        None
    });
    // A file may also just start with a `---` rule: then all of it is text.
    let header = header.filter(|(head, _)| is_header(head));
    let Some((head, body)) = header else {
        out.body = text;
        return out;
    };
    for line in head.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match line.split_once(':') {
            Some(("name", v)) => out.name = v.trim().to_string(),
            Some(("description", v)) => out.description = v.trim().to_string(),
            other => {
                let key = other.map_or("", |(k, _)| k);
                let plain = !key.is_empty()
                    && key.len() <= 40
                    && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
                let key = if plain { key.to_string() } else { "other lines".to_string() };
                if !out.ignored.contains(&key) && out.ignored.len() < 10 {
                    out.ignored.push(key);
                }
            }
        }
    }
    out.body = body.to_string();
    out
}

// ---- routes ----

type Reply = std::result::Result<Response, Response>;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/commands/own", get(list_handler).post(create_handler))
        .route("/commands/own/preview", post(preview_handler))
        .route("/commands/own/{id}", put(update_handler).delete(delete_handler))
        .route("/commands/own/{id}/export", get(export_handler))
}

fn fail(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn internal<E>(_: E) -> Response {
    // Database errors are not echoed: they could quote a value.
    fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not read or write your commands.")
}

/// Audit says what happened, never a name or any text.
fn audit(db: &Database, action: &str) {
    let count = list(db).map(|v| v.len()).unwrap_or(0);
    let what = format!("{action}; {count} saved");
    let _ = db.record_audit("", "owner", "own_commands", &what, "none", None, None, "ok", "");
}

fn answer(db: &Database, saved: Saved, action: &str) -> Reply {
    match saved {
        Saved::Done(id) => {
            audit(db, action);
            Ok(Json(json!({ "ok": true, "id": id })).into_response())
        }
        Saved::Full => Err(fail(StatusCode::CONFLICT, "You already have 100 commands, the most there can be. Delete one first.")),
        Saved::NameUsed => Err(fail(StatusCode::CONFLICT, "You already have a command with that name.")),
        Saved::Changed => Err(fail(StatusCode::CONFLICT, CHANGED)),
    }
}

async fn list_handler(_o: OwnerOnly, State(state): State<AppState>) -> Reply {
    Ok(Json(json!({ "commands": list(&state.db).map_err(internal)?, "limit": MAX_COMMANDS })).into_response())
}

async fn create_handler(_o: OwnerOnly, State(state): State<AppState>, Json(d): Json<Draft>) -> Reply {
    let d = checked(&d).map_err(|m| fail(StatusCode::BAD_REQUEST, &m))?;
    let saved = create(&state.db, &d).map_err(internal)?;
    answer(&state.db, saved, "created")
}

async fn update_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(d): Json<Draft>,
) -> Reply {
    let d = checked(&d).map_err(|m| fail(StatusCode::BAD_REQUEST, &m))?;
    let saved = update(&state.db, &id, &d).map_err(internal)?;
    answer(&state.db, saved, "saved")
}

#[derive(Deserialize)]
struct Version {
    version: i64,
}

async fn delete_handler(
    _o: OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Version>,
) -> Reply {
    let saved = delete(&state.db, &id, q.version).map_err(internal)?;
    answer(&state.db, saved, "deleted")
}

async fn export_handler(_o: OwnerOnly, State(state): State<AppState>, Path(id): Path<String>) -> Reply {
    let own = by_id(&state.db, &id)
        .map_err(internal)?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "That command no longer exists."))?;
    Ok(Json(json!({ "filename": format!("{}.md", own.name), "markdown": to_markdown(&own) })).into_response())
}

#[derive(Deserialize)]
struct Preview {
    markdown: String,
}

/// Reads a file the owner picked and shows what it holds. Saves nothing.
async fn preview_handler(_o: OwnerOnly, Json(req): Json<Preview>) -> Reply {
    if req.markdown.len() > MAX_IMPORT_BYTES {
        return Err(fail(StatusCode::BAD_REQUEST, "That file is too large for a command (16 KB of text at most)."));
    }
    Ok(Json(from_markdown(&req.markdown)).into_response())
}
