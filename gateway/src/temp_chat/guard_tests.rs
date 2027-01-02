use super::guard::{look_for_saved_text, TableHit, MAX_SEARCHED, MIN_SEARCHED_CHARS, SEARCHED_CHARS};
use rusqlite::Connection;

fn db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE notes (id TEXT, body TEXT, extra BLOB); CREATE TABLE other (title TEXT, n INTEGER);").unwrap();
    conn
}

fn said(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|t| t.to_string()).collect()
}

fn hit(table: &str, rows: i64) -> TableHit {
    TableHit { table: table.into(), rows }
}

#[test]
fn words_are_found_in_any_table_as_typed_inside_json_and_shortened() {
    let conn = db();
    let plain = "the private words of this chat";
    let quoted = "a \"quoted\" line\nand the next one";
    let long = format!("{} and a tail that a title would cut off", "x".repeat(SEARCHED_CHARS));
    conn.execute("INSERT INTO notes (id, extra) VALUES ('1', ?1)", [plain.as_bytes()]).unwrap();
    let json = serde_json::json!({ "text": quoted }).to_string();
    conn.execute("INSERT INTO notes (id, body) VALUES ('2', ?1)", [json]).unwrap();
    conn.execute("INSERT INTO other (title, n) VALUES (?1, 3)", [&long[..SEARCHED_CHARS]]).unwrap();

    let report = look_for_saved_text(&conn, &said(&[plain, quoted, &long])).unwrap();
    assert_eq!(report.found, vec![hit("notes", 2), hit("other", 1)]);
    assert_eq!(report.checked_tables, vec!["notes", "other"]);
    assert_eq!((report.searched, report.not_searched), (3, 0));
    let out = serde_json::to_string(&report).unwrap();
    assert!(!out.contains("private words") && !out.contains("quoted"), "{out}");
}

#[test]
fn a_clean_database_has_no_hit() {
    let conn = db();
    conn.execute("INSERT INTO other (title, n) VALUES ('an ordinary saved chat', 1)", []).unwrap();
    let report = look_for_saved_text(&conn, &said(&["the private words of this chat"])).unwrap();
    assert!(report.found.is_empty() && report.unread_tables.is_empty());
    assert_eq!(report.checked_tables, vec!["notes", "other"]);
}

#[test]
fn with_nothing_long_enough_to_look_for_no_table_counts_as_looked_at() {
    let conn = db();
    let short = "y".repeat(MIN_SEARCHED_CHARS - 1);
    let report = look_for_saved_text(&conn, &said(&["", "  ", "hi", &short])).unwrap();
    assert!(report.checked_tables.is_empty(), "{report:?}");
    assert_eq!((report.searched, report.not_searched), (0, 2));
}

#[test]
fn only_the_newest_messages_are_looked_for_and_the_rest_are_counted() {
    let conn = db();
    let messages: Vec<String> = (0..MAX_SEARCHED + 2).map(|i| format!("message number {i:04} of the chat")).collect();
    conn.execute("INSERT INTO other (title, n) VALUES (?1, 1)", [&messages[0]]).unwrap();
    let report = look_for_saved_text(&conn, &messages).unwrap();
    assert!(report.found.is_empty(), "{report:?}");
    assert_eq!((report.searched, report.not_searched), (MAX_SEARCHED, 2));
}

#[test]
fn a_table_that_cannot_be_read_is_named() {
    let conn = db();
    conn.execute_batch(
        "PRAGMA writable_schema = ON;
         INSERT INTO sqlite_master (type, name, tbl_name, rootpage, sql)
             VALUES ('table', 'ghost', 'ghost', 0, 'CREATE VIRTUAL TABLE ghost USING no_such_module(x)');
         PRAGMA writable_schema = RESET;",
    )
    .unwrap();
    let report = look_for_saved_text(&conn, &said(&["the private words of this chat"])).unwrap();
    assert_eq!(report.unread_tables, vec!["ghost"]);
    assert_eq!(report.checked_tables, vec!["notes", "other"]);
}
