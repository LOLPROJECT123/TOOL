//! A note the owner keeps about a provider account (#48): their own words and
//! an optional end date. TOOL looks nothing up and claims nothing about what
//! an account includes. Stays in the local database; never traced.

use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{NaiveDate, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::json;

const NOTE_CHARS: usize = 200;

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS account_notes (
            provider TEXT PRIMARY KEY,
            note TEXT NOT NULL,
            ends_on TEXT,
            updated_at TEXT NOT NULL,
            updated_by TEXT NOT NULL
        );",
    )
}

#[derive(Debug, Serialize)]
pub struct AccountNote {
    pub provider: String,
    pub note: String,
    /// YYYY-MM-DD, or nothing.
    pub ends_on: Option<String>,
    /// Whole days from today (UTC) to `ends_on`; below 0 it has ended.
    pub days_left: Option<i64>,
}

fn days_left(ends_on: &str, today: NaiveDate) -> Option<i64> {
    NaiveDate::parse_from_str(ends_on, "%Y-%m-%d").ok().map(|d| (d - today).num_days())
}

fn list_at(conn: &Connection, today: NaiveDate) -> rusqlite::Result<Vec<AccountNote>> {
    let mut stmt = conn.prepare("SELECT provider, note, ends_on FROM account_notes ORDER BY provider")?;
    let rows = stmt.query_map([], |r| {
        let ends_on: Option<String> = r.get(2)?;
        Ok(AccountNote {
            provider: r.get(0)?,
            note: r.get(1)?,
            days_left: ends_on.as_deref().and_then(|d| days_left(d, today)),
            ends_on,
        })
    })?;
    rows.collect()
}

fn fail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub async fn list(_owner: OwnerOnly, State(state): State<AppState>) -> Response {
    match state.db.with_conn(|c| Ok(list_at(c, Utc::now().date_naive())?)) {
        Ok(notes) => Json(json!({ "notes": notes, "providers": super::PAID_PROVIDERS })).into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "account notes: could not read");
            fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the account notes.")
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteReq {
    note: String,
    ends_on: Option<String>,
}

/// Save one provider's note. An empty note with no date removes it.
pub async fn put(
    OwnerOnly(owner): OwnerOnly,
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Json(req): Json<NoteReq>,
) -> Response {
    if !super::PAID_PROVIDERS.contains(&provider.as_str()) {
        return fail(StatusCode::BAD_REQUEST, "Choose one of the paid providers.");
    }
    let note: String = req.note.trim().chars().filter(|c| !c.is_control()).collect();
    if note.chars().count() > NOTE_CHARS {
        return fail(StatusCode::BAD_REQUEST, "Keep the note to 200 characters.");
    }
    let ends_on = req.ends_on.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if ends_on.is_some_and(|d| d.len() != 10 || days_left(d, Utc::now().date_naive()).is_none()) {
        return fail(StatusCode::BAD_REQUEST, "Give the end date as YYYY-MM-DD.");
    }
    // The audit row names the provider, never the note.
    if let Err(e) = state.db.record_audit("", &owner.label(), "account_note", &provider, "none", None, None, "ok", "") {
        tracing::warn!(error = %e, "account notes: the change was not audited");
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not record the change, so nothing was changed.");
    }
    let saved = state.db.with_conn(|c| {
        if note.is_empty() && ends_on.is_none() {
            c.execute("DELETE FROM account_notes WHERE provider = ?1", params![provider])?;
        } else {
            c.execute(
                "INSERT OR REPLACE INTO account_notes (provider, note, ends_on, updated_at, updated_by)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![provider, note, ends_on, Utc::now().to_rfc3339(), owner.label()],
            )?;
        }
        Ok(())
    });
    match saved {
        Ok(()) => list(OwnerOnly(owner), State(state)).await,
        Err(e) => {
            tracing::warn!(error = %e, "account notes: not saved");
            fail(StatusCode::INTERNAL_SERVER_ERROR, "Could not save the note.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_left_counts_to_the_end_date_and_goes_below_zero_after_it() {
        let c = Connection::open_in_memory().unwrap();
        migrate(&c).unwrap();
        c.execute("INSERT INTO account_notes VALUES ('claude','personal','2026-03-10','t','o')", []).unwrap();
        c.execute("INSERT INTO account_notes VALUES ('gemini','no date',NULL,'t','o')", []).unwrap();
        let day = |d| NaiveDate::from_ymd_opt(2026, 3, d).unwrap();
        for (today, want) in [(day(1), 9), (day(10), 0), (day(11), -1)] {
            let notes = list_at(&c, today).unwrap();
            assert_eq!((notes[0].days_left, notes[1].days_left), (Some(want), None));
        }
    }
}
