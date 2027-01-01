//! Picture folders the owner adds to Discover (#138).
//!
//! A source is a folder inside the workspace. Nothing is fetched or sent, and
//! no file in it is opened for reading, changed or deleted: only names and
//! sizes are listed. Links are not followed, neither on the way to the folder
//! nor inside it. The licence note is the owner's own words and is not checked.

use super::redact_delimited_secrets;
use crate::api::AppState;
use crate::db::Database;
use crate::principal::OwnerOnly;
use crate::sandbox::project_files::{self, Child, Held, Order, Search};
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::ffi::OsStr;
use std::ops::ControlFlow;
use std::path::{Component, Path};
use uuid::Uuid;

const MAX_SOURCES: usize = 20;
/// Pictures listed for one source.
const MAX_PICTURES: usize = 200;
/// Names looked at in one source, pictures or not.
const MAX_NAMES: usize = 5000;
const MAX_NAME_CHARS: usize = 80;
const MAX_LICENCE_CHARS: usize = 300;
/// Pictures are told by the end of their name.
const PICTURE_ENDINGS: [&str; 10] = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "avif", "heic", "tiff"];

#[derive(Debug, Serialize)]
struct Picture {
    /// The path below the source's folder.
    name: String,
    size: u64,
}

#[derive(Debug, Serialize)]
struct Source {
    id: String,
    name: String,
    /// Below the workspace, with `/`; `.` is the workspace itself.
    folder: String,
    licence: String,
    pictures: Vec<Picture>,
    /// The folder holds more than was read.
    more: bool,
    /// Why nothing of the folder was read.
    problem: Option<String>,
    /// Folders in it that could not be opened, or not listed to their end.
    unread_folders: usize,
}

#[derive(Debug, Deserialize)]
pub(super) struct AddReq {
    name: String,
    folder: String,
    #[serde(default)]
    licence: String,
}

fn ensure_schema(db: &Database) -> anyhow::Result<()> {
    db.with_conn(|c| {
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS image_sources (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                folder TEXT NOT NULL,
                licence TEXT NOT NULL,
                created_at TEXT NOT NULL
            );",
        )?;
        Ok(())
    })
}

fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// A typed line: trimmed, without control characters, with secrets taken out.
fn typed(raw: &str, most: usize, what: &str) -> Result<String, String> {
    let line = printable(raw.trim());
    if line.chars().count() > most {
        return Err(format!("The {what} must be {most} characters or fewer."));
    }
    Ok(redact_delimited_secrets(&line))
}

/// A typed folder as names below the workspace, joined with `/`.
fn folder_in_workspace(raw: &str) -> Result<String, String> {
    const ONLY: &str = "Give a folder inside the workspace, such as pictures or art/free. Addresses and other places are not used.";
    let raw = raw.trim();
    if raw.is_empty() || raw.contains("://") || raw.chars().any(char::is_control) || raw.len() > 512 {
        return Err(ONLY.into());
    }
    let mut names = Vec::new();
    for part in Path::new(raw).components() {
        match part {
            Component::Normal(name) => names.push(name.to_str().ok_or(ONLY)?),
            Component::CurDir => {}
            _ => return Err(ONLY.into()),
        }
    }
    Ok(if names.is_empty() { ".".into() } else { names.join("/") })
}

/// The folder, reached from the workspace one name at a time, no link followed.
fn open_source(workspace: &Path, folder: &str) -> Result<Held, String> {
    let unread = |why: &str| format!("TOOL could not read this folder: {why}.");
    let mut held = project_files::open_folder(workspace, ".").map_err(|_| unread("the workspace could not be opened"))?;
    for name in folder.split('/').filter(|n| *n != ".") {
        held = match held.child(OsStr::new(name)) {
            Ok(Child::Folder(inner)) => inner,
            Ok(Child::Link) => return Err(unread("it is reached through a link, and links are not followed")),
            Ok(_) => return Err(unread("it is not a folder")),
            Err(_) => return Err(unread("it is not there or may not be opened")),
        };
    }
    Ok(held)
}

#[derive(Default)]
struct Found {
    pictures: Vec<Picture>,
    names: usize,
    more: bool,
    unread_folders: usize,
}

impl Search for Found {
    fn listed(&mut self, _name: &OsStr) -> ControlFlow<(), bool> {
        if self.names >= MAX_NAMES {
            self.more = true;
            return ControlFlow::Break(());
        }
        self.names += 1;
        ControlFlow::Continue(true)
    }

    fn folder(&mut self, _rel: &Path) -> bool {
        true
    }

    /// Never asked for: `reads` wants no file's content.
    fn file(&mut self, _rel: &Path, _file: std::fs::File) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }

    fn reads(&self, _rel: &Path) -> bool {
        false
    }

    fn unopened(&mut self, rel: &Path, size: u64) -> ControlFlow<()> {
        let picture = rel
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|e| PICTURE_ENDINGS.iter().any(|known| e.eq_ignore_ascii_case(known)));
        if !picture {
            return ControlFlow::Continue(());
        }
        if self.pictures.len() >= MAX_PICTURES {
            self.more = true;
            return ControlFlow::Break(());
        }
        let name = printable(&rel.to_string_lossy().replace('\\', "/"));
        self.pictures.push(Picture { name, size });
        ControlFlow::Continue(())
    }

    // One name over what is left, so that a cut is seen by `listed`.
    fn room(&self) -> usize {
        MAX_NAMES - self.names + 1
    }

    fn unlisted(&mut self, _rel: &Path) {
        self.unread_folders += 1;
    }
}

/// What is in the source's folder now.
fn look(workspace: &Path, source: &mut Source) {
    let mut found = Found::default();
    let walked = open_source(workspace, &source.folder).and_then(|top| {
        project_files::walk_folder(top, Order::WhereListed, &mut found)
            .map_err(|_| "TOOL could not read this folder: it could not be listed.".to_string())
    });
    match walked {
        Ok(()) => {
            found.pictures.sort_by(|a, b| a.name.cmp(&b.name));
            source.pictures = found.pictures;
            source.more = found.more;
            source.unread_folders = found.unread_folders;
        }
        Err(why) => source.problem = Some(why),
    }
}

fn saved(db: &Database) -> anyhow::Result<Vec<Source>> {
    ensure_schema(db)?;
    db.with_conn(|c| {
        let mut stmt = c.prepare("SELECT id, name, folder, licence FROM image_sources ORDER BY created_at, id")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Source {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    folder: r.get(2)?,
                    licence: r.get(3)?,
                    pictures: Vec::new(),
                    more: false,
                    problem: None,
                    unread_folders: 0,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

fn fail(status: StatusCode, why: impl Into<String>) -> Response {
    (status, Json(json!({ "error": why.into() }))).into_response()
}

pub(super) async fn list(_o: OwnerOnly, State(state): State<AppState>) -> Response {
    let workspace = state.config.data_dir.join("workspace");
    let db = state.db.clone();
    let answer = tokio::task::spawn_blocking(move || {
        saved(&db).map(|mut sources| {
            sources.iter_mut().for_each(|s| look(&workspace, s));
            json!({ "sources": sources, "workspace": workspace.display().to_string() })
        })
    })
    .await;
    match answer {
        Ok(Ok(body)) => Json(body).into_response(),
        _ => fail(StatusCode::INTERNAL_SERVER_ERROR, "Your picture folders could not be read."),
    }
}

pub(super) async fn add(_o: OwnerOnly, State(state): State<AppState>, Json(req): Json<AddReq>) -> Response {
    let checked = typed(&req.name, MAX_NAME_CHARS, "name").and_then(|name| {
        if name.is_empty() {
            return Err("Give the source a name.".into());
        }
        Ok((name, folder_in_workspace(&req.folder)?, typed(&req.licence, MAX_LICENCE_CHARS, "licence note")?))
    });
    let (name, folder, licence) = match checked {
        Ok(v) => v,
        Err(why) => return fail(StatusCode::BAD_REQUEST, why),
    };
    if let Err(why) = open_source(&state.config.data_dir.join("workspace"), &folder) {
        return fail(StatusCode::CONFLICT, why);
    }
    let id = Uuid::new_v4().to_string();
    // The count and the new row are one statement, so the limit holds.
    let added = ensure_schema(&state.db).and_then(|()| {
        state.db.with_conn(|c| {
            Ok(c.execute(
                "INSERT INTO image_sources (id, name, folder, licence, created_at)
                 SELECT ?1, ?2, ?3, ?4, ?5 WHERE (SELECT COUNT(*) FROM image_sources) < ?6",
                params![id, name, folder, licence, Utc::now().to_rfc3339(), MAX_SOURCES as i64],
            )?)
        })
    });
    match added {
        Ok(0) => fail(StatusCode::CONFLICT, format!("There are {MAX_SOURCES} picture folders already. Remove one first.")),
        Ok(_) => (StatusCode::CREATED, Json(json!({ "id": id }))).into_response(),
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "The picture folder could not be saved."),
    }
}

/// Forgets the source. No file is touched.
pub(super) async fn remove(_o: OwnerOnly, State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let removed = ensure_schema(&state.db)
        .and_then(|()| state.db.with_conn(|c| Ok(c.execute("DELETE FROM image_sources WHERE id = ?1", [&id])?)));
    match removed {
        Ok(0) => fail(StatusCode::NOT_FOUND, "That picture folder is not in the list."),
        Ok(_) => Json(json!({ "removed": true })).into_response(),
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "The picture folder could not be removed."),
    }
}

#[cfg(test)]
#[path = "sources_tests.rs"]
mod tests;
