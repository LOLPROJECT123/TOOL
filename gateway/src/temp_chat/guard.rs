//! Looks for the words of a temporary chat in TOOL's database (#137).
//!
//! A temporary chat has no id to look for, so the start of its newest messages
//! is looked for in every column of every table. Returns table names and
//! counts only: nothing it is given or reads is stored, logged or returned.

use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde::Serialize;

/// A shorter message can be in other text by chance.
pub const MIN_SEARCHED_CHARS: usize = 16;
/// How much of the start of a message is looked for, so that a shortened copy
/// of it is found too.
pub const SEARCHED_CHARS: usize = 48;
/// The newest messages are looked for, so that the scan stays short.
pub const MAX_SEARCHED: usize = 20;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct TableHit {
    pub table: String,
    pub rows: i64,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct SavedTextReport {
    /// Tables read to the end. Empty when there was nothing to look for.
    pub checked_tables: Vec<String>,
    pub unread_tables: Vec<String>,
    pub found: Vec<TableHit>,
    pub searched: usize,
    /// Messages too short to look for, or older than the newest ones.
    pub not_searched: usize,
}

/// What to look for, as typed and as it reads inside stored JSON; then how many
/// messages that covers and how many it leaves out.
fn needles(messages: &[String]) -> (Vec<String>, usize, usize) {
    let (mut out, mut searched, mut left_out) = (Vec::new(), 0, 0);
    for text in messages.iter().rev().map(|m| m.trim()).filter(|m| !m.is_empty()) {
        if searched == MAX_SEARCHED || text.chars().count() < MIN_SEARCHED_CHARS {
            left_out += 1;
            continue;
        }
        searched += 1;
        let start: String = text.chars().take(SEARCHED_CHARS).collect();
        let quoted = serde_json::Value::String(start.clone()).to_string();
        let escaped = &quoted[1..quoted.len() - 1];
        if escaped != start {
            out.push(escaped.to_string());
        }
        out.push(start);
    }
    (out, searched, left_out)
}

fn rows_holding(conn: &Connection, table: &str, needles: &[String]) -> rusqlite::Result<i64> {
    let mut stmt = conn.prepare(&format!("SELECT * FROM \"{}\"", table.replace('"', "\"\"")))?;
    let columns = stmt.column_count();
    let mut rows = stmt.query([])?;
    let mut found = 0;
    while let Some(row) = rows.next()? {
        for column in 0..columns {
            let (ValueRef::Text(bytes) | ValueRef::Blob(bytes)) = row.get_ref(column)? else { continue };
            let text = String::from_utf8_lossy(bytes);
            if needles.iter().any(|n| text.contains(n.as_str())) {
                found += 1;
                break;
            }
        }
    }
    Ok(found)
}

pub fn look_for_saved_text(conn: &Connection, messages: &[String]) -> rusqlite::Result<SavedTextReport> {
    let (needles, searched, not_searched) = needles(messages);
    let mut report = SavedTextReport { searched, not_searched, ..Default::default() };
    if needles.is_empty() {
        return Ok(report);
    }
    let tables = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND substr(name, 1, 7) <> 'sqlite_' ORDER BY name")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for table in tables {
        match rows_holding(conn, &table, &needles) {
            Ok(rows) => {
                if rows > 0 {
                    report.found.push(TableHit { table: table.clone(), rows });
                }
                report.checked_tables.push(table);
            }
            Err(_) => report.unread_tables.push(table),
        }
    }
    Ok(report)
}
