use super::desk::{Decided, Outcome, Record, StepRecord};
use super::fake::{FakeClock, FakeDesk, FakeSign};
use super::gate::Gate;
use super::record_db::SqliteRecord;
use super::samples::{app, element, notepad, window};
use super::session::Session;
use super::state::{Limits, SignAnswer, State};
use super::types::{Dir, Kind, Refusal, Step, Target};
use super::watch::stand_in::FakeWatch;
use super::watch::Answered;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use uuid::Uuid;

fn step_record(session: Uuid, at_ms: u64) -> StepRecord {
    StepRecord {
        id: Uuid::new_v4(),
        session,
        at: UNIX_EPOCH + Duration::from_millis(at_ms),
        program: "notepad.exe".into(),
        step: "open",
        element: Some((Kind::Menu, "File".into())),
        text: None,
        decided: Decided::FreeStep,
    }
}

fn sqlite_rig(record: Arc<SqliteRecord>) -> (Arc<FakeClock>, Arc<FakeWatch>, FakeDesk, FakeSign, Session) {
    let clock = FakeClock::new();
    let watch = FakeWatch::new();
    let desk = FakeDesk::new(watch.clone());
    desk.change(|w| {
        w.windows = vec![window(1, notepad()), window(2, app(200, r"C:\Windows\calc.exe"))];
        w.front = Some(2);
        w.elements = vec![
            element(1, Kind::Button, "Save"),
            element(2, Kind::Menu, "File"),
            element(3, Kind::TextField, "File name"),
            element(4, Kind::PasswordField, "Secret"),
            element(8, Kind::Pane, "Document"),
        ];
        w.focus = Some(w.elements[2].clone());
    });
    let session = Session::new(clock.clone(), record);
    (clock, watch, desk, FakeSign::default(), session)
}

fn bring_on(
    clock: &FakeClock,
    watch: &FakeWatch,
    desk: &FakeDesk,
    sign: &FakeSign,
    session: &mut Session,
) {
    session.arm(vec![notepad()], Limits::default()).unwrap();
    session.draw(sign, watch);
    clock.advance(Duration::from_millis(1));
    let proof = FakeWatch::real(SignAnswer::Start, session.now());
    session.on_sign(Answered::Real(proof), desk, watch, sign).unwrap();
    watch.set(|w| w.quiet = Duration::from_secs(2));
    clock.advance(Duration::from_secs(2));
    session.tick(desk, watch, sign);
    assert_eq!(*session.state(), State::On);
    session.look(desk, super::state::Asker::Owner).unwrap();
}

#[test]
fn before_after_and_list_session_ordering() {
    let record = SqliteRecord::open_in_memory().unwrap();
    let session = Uuid::new_v4();
    let other_session = Uuid::new_v4();

    let mut late = step_record(session, 2_000);
    late.step = "press";
    late.decided = Decided::OwnerYes;
    late.element = Some((Kind::Button, "Save".into()));

    let mut early = step_record(session, 1_000);
    early.step = "type";
    early.text = Some("hello".into());
    early.element = Some((Kind::TextField, "File name".into()));

    let unrelated = step_record(other_session, 1_500);

    record.before(&late).unwrap();
    record.before(&early).unwrap();
    record.before(&unrelated).unwrap();

    record.after(early.id, Outcome::Done).unwrap();
    record.after(late.id, Outcome::Unconfirmed).unwrap();
    record.after(unrelated.id, Outcome::NotDone).unwrap();

    let rows = record.list_session(session).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, early.id.to_string());
    assert_eq!(rows[0].session_id, session.to_string());
    assert_eq!(rows[0].at_unix_ms, 1_000);
    assert_eq!(rows[0].program, "notepad.exe");
    assert_eq!(rows[0].step, "type");
    assert_eq!(rows[0].element_kind.as_deref(), Some("text_field"));
    assert_eq!(rows[0].element_name.as_deref(), Some("File name"));
    assert_eq!(rows[0].text.as_deref(), Some("hello"));
    assert_eq!(rows[0].decided, "free_step");
    assert_eq!(rows[0].outcome.as_deref(), Some("done"));

    assert_eq!(rows[1].id, late.id.to_string());
    assert_eq!(rows[1].at_unix_ms, 2_000);
    assert_eq!(rows[1].decided, "owner_yes");
    assert_eq!(rows[1].outcome.as_deref(), Some("unconfirmed"));

    let other_rows = record.list_session(other_session).unwrap();
    assert_eq!(other_rows.len(), 1);
    assert_eq!(other_rows[0].outcome.as_deref(), Some("not_done"));
}

#[test]
fn gate_blocks_act_when_before_fails() {
    let record = Arc::new(SqliteRecord::open_in_memory().unwrap());
    let (clock, watch, desk, sign, mut session) = sqlite_rig(record.clone());
    bring_on(&clock, &watch, &desk, &sign, &mut session);

    // Break the backing table so `Record::before` fails.
    record.with_conn(|c| c.execute_batch("DROP TABLE hands_steps;").unwrap());

    let look = session.newest_look().unwrap();
    let el = look.elements.iter().find(|e| e.name == "Document").unwrap().short.clone();
    let scroll = Step::Scroll { target: Target::Seen { look: look.number, el }, dir: Dir::Down };

    assert_eq!(Gate.step(&mut session, &desk, &*watch, &scroll).map(|_| ()), Err(Refusal::NotRecorded));
    assert!(desk.acts().is_empty());
}

#[test]
fn gate_ends_session_with_record_incomplete_when_after_fails() {
    let record = Arc::new(SqliteRecord::open_in_memory().unwrap());
    let (clock, watch, desk, sign, mut session) = sqlite_rig(record.clone());
    bring_on(&clock, &watch, &desk, &sign, &mut session);

    // Pre-finalize any newly inserted row using a trigger so `after` matches 0 rows.
    record.with_conn(|c| {
        c.execute_batch(
            "CREATE TRIGGER pre_finalize AFTER INSERT ON hands_steps
             BEGIN
                 UPDATE hands_steps SET outcome = 'done' WHERE id = NEW.id;
             END;",
        )
        .unwrap();
    });

    let look = session.newest_look().unwrap();
    let el = look.elements.iter().find(|e| e.name == "Document").unwrap().short.clone();
    let scroll = Step::Scroll { target: Target::Seen { look: look.number, el }, dir: Dir::Down };

    let res = Gate.step(&mut session, &desk, &*watch, &scroll);
    assert!(res.is_ok());
    assert_eq!(*session.state(), State::Off);
    assert_eq!(session.notice(), Some(&Refusal::RecordIncomplete));
}

#[test]
fn redacts_secrets_in_program_element_name_and_text() {
    let record = SqliteRecord::open_in_memory().unwrap();
    let session = Uuid::new_v4();
    let secret = "sk-proj-1234567890abcdefghijklmnopqrstuvwxyz1234";

    let mut row = step_record(session, 5_000);
    row.program = format!("app {secret}.exe");
    row.element = Some((Kind::TextField, format!("Key {secret}")));
    row.text = Some(format!("token={secret}"));
    record.before(&row).unwrap();

    let rows = record.list_session(session).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].program.contains(secret), "program leaked secret");
    assert!(
        !rows[0].element_name.as_deref().unwrap().contains(secret),
        "element_name leaked secret"
    );
    assert!(!rows[0].text.as_deref().unwrap().contains(secret), "text leaked secret");
}

#[test]
fn truncates_element_name_at_80_chars_safely_with_utf8() {
    let record = SqliteRecord::open_in_memory().unwrap();
    let session = Uuid::new_v4();
    let long = "é".repeat(120);

    let mut row = step_record(session, 100);
    row.element = Some((Kind::Button, long));
    record.before(&row).unwrap();

    let rows = record.list_session(session).unwrap();
    let stored = rows[0].element_name.as_deref().unwrap();
    assert_eq!(stored.chars().count(), 80);
    assert_eq!(stored, "é".repeat(80));
}

#[test]
fn password_field_is_refused_and_never_stored() {
    let record = SqliteRecord::open_in_memory().unwrap();
    let session = Uuid::new_v4();

    let mut row = step_record(session, 100);
    row.element = Some((Kind::PasswordField, "Password".into()));
    row.text = Some("hunter2".into());

    assert_eq!(record.before(&row), Err(()));
    assert!(record.list_session(session).unwrap().is_empty());
}

#[test]
fn duplicate_id_missing_id_and_double_finalize_are_refused() {
    let record = SqliteRecord::open_in_memory().unwrap();
    let session = Uuid::new_v4();
    let row = step_record(session, 100);

    record.before(&row).unwrap();
    assert_eq!(record.before(&row), Err(()));

    assert_eq!(record.after(Uuid::new_v4(), Outcome::Done), Err(()));

    record.after(row.id, Outcome::Done).unwrap();
    assert_eq!(record.after(row.id, Outcome::NotDone), Err(()));

    let rows = record.list_session(session).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome.as_deref(), Some("done"));
}

#[test]
fn schema_has_no_window_title_look_or_password_columns() {
    let record = SqliteRecord::open_in_memory().unwrap();
    let cols: Vec<String> = record.with_conn(|c| {
        let mut stmt = c.prepare("PRAGMA table_info('hands_steps')").unwrap();
        stmt.query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    });
    assert_eq!(
        cols,
        vec![
            "id",
            "session_id",
            "at_unix_ms",
            "program",
            "step",
            "element_kind",
            "element_name",
            "text",
            "decided",
            "outcome",
        ]
    );
    for col in &cols {
        let low = col.to_lowercase();
        assert!(!low.contains("title"), "unexpected title column: {col}");
        assert!(!low.contains("look"), "unexpected look column: {col}");
        assert!(!low.contains("password"), "unexpected password column: {col}");
    }
}

#[test]
fn migration_is_idempotent_and_preserves_existing_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("hands.db");
    let session = Uuid::new_v4();
    let row = step_record(session, 42);

    {
        let record = SqliteRecord::open(&db_path).unwrap();
        record.before(&row).unwrap();
        record.after(row.id, Outcome::Done).unwrap();
    }

    let reopened = SqliteRecord::open(&db_path).unwrap();
    let rows = reopened.list_session(session).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, row.id.to_string());
    assert_eq!(rows[0].outcome.as_deref(), Some("done"));
}

#[test]
fn gate_redacts_secret_crossing_80_char_boundary_before_truncation() {
    let record = Arc::new(SqliteRecord::open_in_memory().unwrap());
    let (clock, watch, desk, sign, mut session) = sqlite_rig(record.clone());
    let secret = "sk-proj-1234567890abcdefghijklmnopqrstuvwxyz1234";
    // Prefix of 72 chars + space places `sk-proj-` across chars 73..81 (crossing 80).
    let pane_name = format!("{} {secret}", "p".repeat(72));
    desk.change(|w| {
        let mut pane = element(10, Kind::Pane, &pane_name);
        pane.can.scroll = true;
        w.elements.push(pane);
    });
    bring_on(&clock, &watch, &desk, &sign, &mut session);

    let look = session.newest_look().unwrap();
    let el = look.elements.iter().find(|e| e.name == pane_name).unwrap().short.clone();
    let scroll = Step::Scroll { target: Target::Seen { look: look.number, el }, dir: Dir::Down };

    Gate.step(&mut session, &desk, &*watch, &scroll).unwrap();
    let rows = record.list_session(session.id()).unwrap();
    let stored = rows
        .iter()
        .find(|r| r.step == "scroll")
        .and_then(|r| r.element_name.as_deref())
        .expect("scroll step recorded with element_name");
    assert!(!stored.contains("sk-proj"), "secret leaked across truncation boundary: {stored}");
    assert!(!stored.contains("1234567890"), "secret body leaked: {stored}");
    assert!(!stored.ends_with("[REDACTED_"), "clipped redaction marker left behind: {stored}");
    assert!(stored.chars().count() <= 80);
}

#[test]
fn pre_epoch_timestamp_is_refused() {
    let record = SqliteRecord::open_in_memory().unwrap();
    let session = Uuid::new_v4();
    let mut row = step_record(session, 0);
    row.at = UNIX_EPOCH - Duration::from_millis(1);
    assert_eq!(record.before(&row), Err(()));
    assert!(record.list_session(session).unwrap().is_empty());
}
