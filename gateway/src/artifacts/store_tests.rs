use super::*;

fn temp_db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("test.db")).unwrap();
    (dir, db)
}

fn rows(db: &Database) -> (i64, i64) {
    db.with_conn(|c| {
        Ok(c.query_row("SELECT (SELECT COUNT(*) FROM artifacts), (SELECT COUNT(*) FROM artifact_versions)", [], |r| Ok((r.get(0)?, r.get(1)?)))?)
    })
    .unwrap()
}

fn new(title: &str, content: &str) -> NewDocument {
    NewDocument { kind: Kind::Doc, title: title.into(), content: content.into(), note: String::new() }
}

fn next(base: i64, content: &str) -> NewVersion {
    NewVersion { base_version: base, content: content.into(), note: String::new(), title: None }
}

fn refused<T>(done: Result<T, Refusal>, part: &str) {
    match done {
        Err(Refusal::Bad(why)) => assert!(why.contains(part), "{why}"),
        _ => panic!("not refused: {part}"),
    }
}

#[test]
fn versions_keep_who_and_when_and_go_with_the_document() {
    let (_dir, db) = temp_db();
    let first = create(&db, new("Plan", "one"), "owner").ok().unwrap();
    let change = NewVersion { title: Some(" Plan B ".into()), ..next(1, "two") };
    let saved = save(&db, &first.id, change, "owner:1234").ok().unwrap();
    assert_eq!((saved.version, saved.title.as_str()), (2, "Plan B"));
    assert_eq!((saved.created_by.as_str(), saved.updated_by.as_str()), ("owner", "owner:1234"));
    for at in [&saved.created_at, &saved.updated_at] {
        chrono::DateTime::parse_from_rfc3339(at).unwrap();
    }

    // The newest text, and every version without its text.
    let (_, content, versions) = read(&db, &first.id).ok().unwrap();
    assert_eq!(content, "two");
    let kept: Vec<_> = versions.iter().map(|v| (v.version, v.made_by.as_str())).collect();
    assert_eq!(kept, [(1, "owner"), (2, "owner:1234")]);
    for version in &versions {
        chrono::DateTime::parse_from_rfc3339(&version.made_at).unwrap();
    }
    let old = read_version(&db, &first.id, 1).ok().unwrap();
    assert_eq!((old.content.as_str(), old.info.version, old.info.made_by.as_str()), ("one", 1, "owner"));
    assert!(matches!(read_version(&db, &first.id, 3), Err(Refusal::NoVersion)));
    assert!(matches!(read_version(&db, "none", 1), Err(Refusal::NotFound)));
    assert_eq!(list(&db).ok().unwrap().len(), 1);

    assert!(delete(&db, &first.id, 2).is_ok());
    assert_eq!(rows(&db), (0, 0));
    assert!(matches!(read(&db, &first.id), Err(Refusal::NotFound)));
    assert!(matches!(delete(&db, &first.id, 2), Err(Refusal::NotFound)));
}

#[test]
fn a_version_made_from_an_older_one_changes_nothing() {
    let (_dir, db) = temp_db();
    let first = create(&db, new("t", "one"), "owner").ok().unwrap();
    let saved = save(&db, &first.id, next(1, "two"), "owner").ok().unwrap();
    for base in [0, 1, 3] {
        let late = NewVersion { title: Some("late".into()), ..next(base, "late") };
        assert!(matches!(save(&db, &first.id, late, "owner"), Err(Refusal::Stale)), "{base}");
        assert!(matches!(delete(&db, &first.id, base), Err(Refusal::StaleDelete)), "{base}");
    }
    assert_eq!(rows(&db), (1, 2));
    let (found, content, _) = read(&db, &first.id).ok().unwrap();
    assert_eq!((found.title.as_str(), content.as_str(), found.updated_at), ("t", "two", saved.updated_at));
}

#[test]
fn of_two_saves_from_the_same_version_one_succeeds() {
    let (dir, db) = temp_db();
    let others = Database::open(&dir.path().join("test.db")).unwrap();
    for round in 0..20 {
        let id = create(&db, new("t", "one"), "owner").ok().unwrap().id;
        let start = std::sync::Barrier::new(2);
        let done = std::thread::scope(|scope| {
            let both = [&db, &others].map(|db| {
                let (start, id) = (&start, &id);
                scope.spawn(move || {
                    start.wait();
                    save(db, id, next(1, "two"), "owner")
                })
            });
            both.map(|one| one.join().unwrap())
        });
        let saved = done.iter().filter(|d| d.is_ok()).count();
        let stale = done.iter().filter(|d| matches!(d, Err(Refusal::Stale))).count();
        assert_eq!((saved, stale), (1, 1), "round {round}");
    }
}

#[test]
fn all_documents_together_stay_under_a_size() {
    let (_dir, db) = temp_db();
    let size = |db: &Database| -> i64 { db.with_conn(|c| Ok(c.query_row("SELECT COALESCE(SUM(bytes), 0) FROM artifacts", [], |r| r.get(0))?)).unwrap() };
    let first = create(&db, new("t", "éé"), "owner").ok().unwrap();
    let noted = NewVersion { note: "n".into(), ..next(1, "abc") };
    assert!(save(&db, &first.id, noted, "owner").is_ok());
    // Two letters of two bytes, then three of one and a note of one.
    assert_eq!(size(&db), 8);

    // As if the rest of the room were taken but for three bytes.
    let nearly = MAX_TOTAL_BYTES - 3;
    db.with_conn(|c| Ok(c.execute("UPDATE artifacts SET bytes = ?1", [nearly]).map(drop)?)).unwrap();
    refused(save(&db, &first.id, next(2, "four"), "owner"), "200 MB");
    refused(create(&db, new("t", "four"), "owner"), "200 MB");
    assert_eq!((rows(&db), size(&db)), ((1, 2), nearly));
    assert!(save(&db, &first.id, next(2, "abc"), "owner").is_ok());
    assert_eq!(size(&db), MAX_TOTAL_BYTES);

    // Deleting gives the room back.
    assert!(delete(&db, &first.id, 3).is_ok());
    assert!(create(&db, new("t", "four"), "owner").is_ok());
}

#[test]
fn what_looks_like_a_key_is_not_stored() {
    let (_dir, db) = temp_db();
    let first = create(&db, new("t", "one"), "owner").ok().unwrap();
    let text = format!("use sk-{} here", "a1B2c3D4".repeat(6));
    refused(create(&db, new(&text, "x"), "owner"), LOOKS_SECRET);
    refused(create(&db, new("x", &text), "owner"), LOOKS_SECRET);
    refused(create(&db, NewDocument { note: text.clone(), ..new("x", "x") }, "owner"), LOOKS_SECRET);
    refused(save(&db, &first.id, next(1, &text), "owner"), LOOKS_SECRET);
    refused(save(&db, &first.id, NewVersion { title: Some(text.clone()), ..next(1, "x") }, "owner"), LOOKS_SECRET);
    refused(save(&db, &first.id, NewVersion { note: text, ..next(1, "x") }, "owner"), LOOKS_SECRET);
    assert_eq!(rows(&db), (1, 1));
}

#[test]
fn bounds_refuse_and_drop_nothing() {
    let (_dir, db) = temp_db();
    refused(create(&db, new(" ", "x"), "owner"), "title is needed");
    refused(create(&db, new(&"t".repeat(MAX_TITLE + 1), "x"), "owner"), "title can be");
    refused(create(&db, new("t", &"x".repeat(MAX_TEXT + 1)), "owner"), "text can be");
    refused(create(&db, NewDocument { note: "n".repeat(MAX_NOTE + 1), ..new("t", "x") }, "owner"), "note can be");
    assert_eq!(rows(&db), (0, 0));

    let first = create(&db, new("t", "x"), "owner").ok().unwrap();
    for base in 1..MAX_VERSIONS {
        assert!(save(&db, &first.id, next(base, "x"), "owner").is_ok(), "{base}");
    }
    refused(save(&db, &first.id, next(MAX_VERSIONS, "x"), "owner"), "versions");
    assert_eq!(rows(&db), (1, MAX_VERSIONS));

    for _ in 1..MAX_DOCUMENTS {
        assert!(create(&db, new("t", "x"), "owner").is_ok());
    }
    refused(create(&db, new("t", "x"), "owner"), "documents");
    assert_eq!(rows(&db).0, MAX_DOCUMENTS);
}

#[test]
fn a_failed_read_is_an_error_not_an_empty_list() {
    let (_dir, db) = temp_db();
    let first = create(&db, new("t", "x"), "owner").ok().unwrap();
    db.with_conn(|c| Ok(c.execute_batch("UPDATE artifacts SET title = x'ff'")?)).unwrap();
    assert!(matches!(list(&db), Err(Refusal::Failed(_))));
    assert!(matches!(read(&db, &first.id), Err(Refusal::Failed(_))));
    db.with_conn(|c| Ok(c.execute_batch("UPDATE artifact_versions SET content = x'ff'")?)).unwrap();
    assert!(matches!(read_version(&db, &first.id, 1), Err(Refusal::Failed(_))));
}

#[test]
fn reading_does_not_wait_for_a_writer() {
    let (dir, db) = temp_db();
    let first = create(&db, new("t", "x"), "owner").ok().unwrap();
    let other = Connection::open(dir.path().join("test.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE; DELETE FROM artifacts;").unwrap();
    assert_eq!(list(&db).ok().expect("list").len(), 1);
    assert_eq!(read(&db, &first.id).ok().expect("read").1, "x");
    assert!(read_version(&db, &first.id, 1).is_ok());
}

#[test]
fn an_existing_database_gets_the_tables_and_keeps_its_rows() {
    let (dir, db) = temp_db();
    let chat = db.create_session("kept", "local_only", "qwen3", "ollama", "Auto", "Simple", "native").unwrap();
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE artifacts; DROP TABLE artifact_versions;")?)).unwrap();
    drop(db);

    let path = dir.path().join("test.db");
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let open = || {
            start.wait();
            Database::open(&path).map(drop)
        };
        for one in [scope.spawn(open), scope.spawn(open)] {
            one.join().unwrap().unwrap();
        }
    });
    let db = Database::open(&path).unwrap();
    assert_eq!(rows(&db), (0, 0));
    let title: String = db.with_conn(|c| Ok(c.query_row("SELECT title FROM sessions WHERE id = ?1", [&chat.id], |r| r.get(0))?)).unwrap();
    assert_eq!(title, "kept");
}
