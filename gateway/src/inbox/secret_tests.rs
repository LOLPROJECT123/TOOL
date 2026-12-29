//! A key sent through a secret card: one key per provider, whatever else
//! happens at the same moment. Every key here is made up, and the key store is
//! a stand-in.

use super::*;
use crate::providers::keychain::KeychainBackend;
use crate::trace_log::capture::capture;
use anyhow::anyhow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Condvar;
use std::thread::JoinHandle;
use std::time::Duration;

/// A provider whose environment variable is not likely to be set here.
const PROVIDER: &str = "databricks";
const OTHER: &str = "minimax";
const FIRST: &str = "made-up-key-first-0001";
const SECOND: &str = "made-up-key-second-0002";
const SETTINGS: &str = "made-up-key-settings-0003";
const FROM_ENV: &str = "made-up-key-env-0004";
const ALL_KEYS: [&str; 4] = [FIRST, SECOND, SETTINGS, FROM_ENV];
/// How long a wait goes on before the test fails.
const LIMIT: Duration = Duration::from_secs(10);
/// How long something that has to wait is given to show that it does not.
const CHANCE: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Store {
    keys: Mutex<HashMap<String, String>>,
    fail_reads: AtomicBool,
    fail_writes: AtomicBool,
    /// A save ends without an answer.
    stop_writes: AtomicBool,
    /// Every read finds another key saved meanwhile.
    changing: Mutex<Option<SecretVault>>,
    /// The reads of `PROVIDER`.
    reads: Mutex<Reads>,
    reads_changed: Condvar,
}

#[derive(Default)]
struct Reads {
    /// How many have started. They are numbered from 1.
    started: usize,
    /// Each one waits until the test lets it go.
    holding: bool,
    let_go: HashSet<usize>,
}

impl Store {
    /// Holds the reads from here on, and numbers them from 1 again.
    fn hold_reads(&self) {
        *self.reads.lock().unwrap() = Reads { holding: true, ..Reads::default() };
    }

    fn let_go(&self, read: usize) {
        self.reads.lock().unwrap().let_go.insert(read);
        self.reads_changed.notify_all();
    }

    fn let_all_go(&self) {
        self.reads.lock().unwrap().holding = false;
        self.reads_changed.notify_all();
    }

    /// Whether this read starts within `wait`.
    fn read_starts(&self, read: usize, wait: Duration) -> bool {
        let reads = self.reads.lock().unwrap();
        let (reads, _) = self.reads_changed.wait_timeout_while(reads, wait, |r| r.started < read).unwrap();
        reads.started >= read
    }

    fn wait_for_read(&self, read: usize) {
        assert!(self.read_starts(read, LIMIT), "read {read} of the stand-in store did not start");
    }

    /// Counts a read, and keeps it while it is held.
    fn read_of_provider(&self) {
        let mut reads = self.reads.lock().unwrap();
        reads.started += 1;
        let read = reads.started;
        self.reads_changed.notify_all();
        let (reads, waited) =
            self.reads_changed.wait_timeout_while(reads, LIMIT, |r| r.holding && !r.let_go.contains(&read)).unwrap();
        drop(reads);
        assert!(!waited.timed_out(), "read {read} of the stand-in store was held and never let go");
    }
}

impl KeychainBackend for Store {
    fn label(&self) -> &'static str {
        "stand_in"
    }
    fn is_persistent(&self) -> bool {
        true
    }
    fn set_secret(&self, _service: &str, account: &str, secret: &str) -> Result<()> {
        assert!(!self.stop_writes.load(SeqCst), "made-up stop in the store");
        if self.fail_writes.load(SeqCst) {
            return Err(anyhow!("the store is full"));
        }
        self.keys.lock().unwrap().insert(account.to_string(), secret.to_string());
        Ok(())
    }
    fn get_secret(&self, _service: &str, account: &str) -> Result<Option<String>> {
        if self.fail_reads.load(SeqCst) {
            return Err(anyhow!("the store is locked"));
        }
        let found = self.keys.lock().unwrap().get(account).cloned();
        if account == PROVIDER {
            let vault = self.changing.lock().unwrap().clone();
            if let Some(vault) = vault {
                vault.set_key(OTHER, SECOND.into());
            }
            self.read_of_provider();
        }
        Ok(found)
    }
    fn delete_secret(&self, _service: &str, account: &str) -> Result<()> {
        self.keys.lock().unwrap().remove(account);
        Ok(())
    }
}

type Answer = std::result::Result<(InboxCard, bool), String>;

#[derive(Clone)]
struct Env {
    db: Database,
    inbox: InboxState,
    vault: SecretVault,
    store: Arc<Store>,
    session: String,
    /// What was logged while the submits ran.
    logs: Arc<Mutex<String>>,
    _dir: Arc<tempfile::TempDir>,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret.db");
        let db = Database::open(&path).unwrap();
        let session = db
            .create_session("Keys", "local_only", "local-echo", "local_builtin", "Auto", "Simple", "native")
            .unwrap()
            .id;
        let inbox = InboxState::open(&path, "server-binding-key-keys").unwrap();
        let store = Arc::new(Store::default());
        let vault = SecretVault::with_backend(store.clone());
        Self { _dir: Arc::new(dir), db, inbox, vault, store, session, logs: Arc::default() }
    }

    /// Made while there is no key yet and the store answers at once.
    fn card(&self) -> InboxCard {
        self.inbox
            .create_card(
                &self.session,
                InboxCardKind::SecretRequest,
                "Key",
                "A key is needed",
                Some(PROVIDER.to_string()),
                15,
                &self.vault,
            )
            .unwrap()
    }

    fn submit(&self, card: &InboxCard, key: &str) -> Answer {
        // Each submit may run on a thread of its own.
        let log = capture();
        let answer = self
            .inbox
            .submit_secret(&card.id, &card.payload_hash, key, &self.vault, &self.db)
            // The words the route answers with.
            .map_err(|e| e.to_string());
        self.logs.lock().unwrap().push_str(&log.text());
        answer
    }

    /// Submits on a thread of its own.
    fn send(&self, card: &InboxCard, key: &'static str) -> JoinHandle<Answer> {
        let (e, card) = (self.clone(), card.clone());
        std::thread::spawn(move || e.submit(&card, key))
    }

    /// Starts a submit and returns once its read of the store is held.
    fn submit_held(&self, card: &InboxCard, key: &'static str) -> JoinHandle<Answer> {
        self.store.hold_reads();
        let sent = self.send(card, key);
        self.store.wait_for_read(1);
        sent
    }

    /// `b` is sent while `a`, past its look for a key, has not saved yet.
    fn submit_both(&self, a: (&InboxCard, &'static str), b: (&InboxCard, &'static str)) -> Vec<(&'static str, Answer)> {
        let first = self.submit_held(a.0, a.1);
        let second = self.send(b.0, b.1);
        // Time for the second to read the store too, which it must not do yet.
        self.store.read_starts(2, CHANCE);
        self.store.let_all_go();
        vec![(a.1, first.join().unwrap()), (b.1, second.join().unwrap())]
    }

    fn stored(&self) -> Option<String> {
        self.store.keys.lock().unwrap().get(PROVIDER).cloned()
    }

    fn status(&self, card: &InboxCard) -> String {
        self.inbox.load_card(&card.id).unwrap().unwrap().status
    }

    fn sql(&self, sql: &str) {
        self.db.with_conn(|c| Ok(c.execute_batch(sql)?)).unwrap();
    }

    /// No key is in an answer, the log, a card, a chat event or the audit log.
    fn no_key_is_written(&self, answers: &[&Answer]) {
        let cards: Vec<String> = self
            .db
            .with_conn(|c| {
                let mut all = c.prepare(
                    "SELECT quote(id) || quote(session_id) || quote(kind) || quote(title) || quote(summary)
                         || quote(provider) || quote(payload_hash) || quote(status) || quote(answer)
                     FROM inbox_cards",
                )?;
                let rows = all.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
                Ok(rows)
            })
            .unwrap();
        let written = [
            format!("{answers:?}"),
            self.logs.lock().unwrap().clone(),
            cards.join("\n"),
            serde_json::to_string(&self.db.list_events_since(&self.session, 0).unwrap()).unwrap(),
            serde_json::to_string(&self.db.list_audit_log().unwrap()).unwrap(),
        ]
        .join("\n");
        for key in ALL_KEYS {
            assert!(!written.contains(key), "{key} is in: {written}");
        }
    }
}

/// Exactly one is saved, and it is the one that was told so.
fn one_was_saved(e: &Env, answers: &[(&'static str, Answer)]) {
    let saved: Vec<_> = answers.iter().filter(|(_, a)| a.is_ok()).map(|(key, _)| *key).collect();
    assert_eq!(saved.len(), 1, "{answers:?}");
    assert_eq!(e.stored().as_deref(), Some(saved[0]));
    assert_eq!(e.vault.get_key(PROVIDER).as_deref(), Some(saved[0]));
    e.no_key_is_written(&answers.iter().map(|(_, a)| a).collect::<Vec<_>>());
}

#[test]
fn two_submits_on_one_card_save_one_key() {
    let e = Env::new();
    let card = e.card();
    let answers = e.submit_both((&card, FIRST), (&card, SECOND));
    one_was_saved(&e, &answers);
    assert_eq!(e.status(&card), "resolved");
}

#[test]
fn two_cards_of_one_provider_save_one_key() {
    let e = Env::new();
    let (one, two) = (e.card(), e.card());
    let answers = e.submit_both((&one, FIRST), (&two, SECOND));
    one_was_saved(&e, &answers);
    let mut statuses = [e.status(&one), e.status(&two)];
    statuses.sort();
    assert_eq!(statuses, ["open", "resolved"]);
}

#[test]
fn a_key_that_is_there_is_not_replaced() {
    for in_memory_only in [false, true] {
        let e = Env::new();
        let (one, two) = (e.card(), e.card());
        e.store.fail_writes.store(in_memory_only, SeqCst);
        let first = e.submit(&one, FIRST);
        assert_eq!(first.as_ref().unwrap().1, !in_memory_only, "{first:?}");
        let second = e.submit(&two, SECOND);
        assert!(second.as_ref().unwrap_err().contains("already has a configured key"), "{second:?}");
        assert_eq!(e.vault.get_key(PROVIDER).as_deref(), Some(FIRST));
        assert_eq!(e.status(&two), "open");
        e.no_key_is_written(&[&first, &second]);
    }
    // Saved in the store by an earlier start of the gateway.
    let e = Env::new();
    let card = e.card();
    e.store.keys.lock().unwrap().insert(PROVIDER.into(), SETTINGS.into());
    let refused = e.submit(&card, FIRST);
    assert!(refused.as_ref().unwrap_err().contains("already has a configured key"), "{refused:?}");
    assert_eq!(e.stored().as_deref(), Some(SETTINGS));
    assert_eq!(e.status(&card), "open");
    e.no_key_is_written(&[&refused]);
}

/// Sets the variable in a process of its own, so no other test sees it.
#[test]
fn a_key_in_the_environment_is_there_already() {
    const NAME: &str = "inbox::secret_tests::a_key_in_the_environment_is_there_already";
    const VAR: &str = "DATABRICKS_TOKEN";
    if std::env::var_os("HARNESS_TEST_ONE_KEY").is_some() {
        let e = Env::new();
        let card = e.card();
        std::env::set_var(VAR, FROM_ENV);
        let refused = e.submit(&card, FIRST);
        assert!(refused.as_ref().unwrap_err().contains("already has a configured key"), "{refused:?}");
        assert_eq!(e.stored(), None);
        assert_eq!(e.status(&card), "open");
        e.no_key_is_written(&[&refused]);
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME])
        .env("HARNESS_TEST_ONE_KEY", "1")
        .env_remove(VAR)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

#[test]
fn a_store_that_cannot_be_read_saves_nothing() {
    let e = Env::new();
    let card = e.card();
    e.store.fail_reads.store(true, SeqCst);
    let refused = e.submit(&card, FIRST);
    assert_eq!(
        refused.as_ref().unwrap_err(),
        "Could not check for an existing key. Nothing was saved. You can save it in Settings."
    );
    assert_eq!(e.stored(), None);
    assert!(e.vault.configured_providers().is_empty());
    assert_eq!(e.status(&card), "open");

    e.store.fail_reads.store(false, SeqCst);
    let saved = e.submit(&card, FIRST);
    assert_eq!(saved.as_ref().unwrap().0.status, "resolved", "{saved:?}");
    e.no_key_is_written(&[&refused, &saved]);
}

/// What the refusal points to: a save from Settings does not read the store.
#[test]
fn settings_saves_while_the_store_cannot_be_read() {
    let e = Env::new();
    e.store.fail_reads.store(true, SeqCst);
    assert!(e.vault.set_key(PROVIDER, SETTINGS.into()));
    assert_eq!(e.stored().as_deref(), Some(SETTINGS));
    assert_eq!(e.vault.get_key(PROVIDER).as_deref(), Some(SETTINGS));
}

/// A slow first read of a saved key does not put back a key that was removed
/// or replaced while it ran.
#[test]
fn a_slow_read_does_not_bring_back_a_key_that_was_changed() {
    for changed_to in ["", SECOND] {
        let e = Env::new();
        e.store.keys.lock().unwrap().insert(PROVIDER.into(), FIRST.into());
        e.store.hold_reads();
        let vault = e.vault.clone();
        let read = std::thread::spawn(move || vault.stored_key(PROVIDER));
        e.store.wait_for_read(1);
        e.vault.set_key(PROVIDER, changed_to.into());
        e.store.let_all_go();
        let now = (!changed_to.is_empty()).then(|| changed_to.to_string());
        assert_eq!(read.join().unwrap(), now);
        assert_eq!(e.vault.stored_key(PROVIDER), now);
    }
}

/// A read beside a save sees what was saved, also when the store did not take
/// it.
#[test]
fn a_read_beside_a_save_finds_the_key_in_memory() {
    let e = Env::new();
    let card = e.card();
    e.store.fail_writes.store(true, SeqCst);
    let sent = e.submit_held(&card, FIRST);
    // This read starts before the save and ends after it.
    let vault = e.vault.clone();
    let read = std::thread::spawn(move || vault.stored_key(PROVIDER));
    e.store.wait_for_read(2);
    e.store.let_go(1);
    let saved = sent.join().unwrap();
    e.store.let_all_go();
    assert_eq!(read.join().unwrap().as_deref(), Some(FIRST));
    assert!(saved.is_ok(), "{saved:?}");
}

#[test]
fn a_card_that_cannot_be_closed_still_says_the_key_is_saved() {
    let e = Env::new();
    let card = e.card();
    e.sql("CREATE TRIGGER no_close BEFORE UPDATE ON inbox_cards BEGIN SELECT RAISE(ABORT, 'no room'); END");
    let saved = e.submit(&card, FIRST);
    let (after, kept) = saved.as_ref().unwrap();
    assert!(*kept && after.status == "open" && after.bucket == InboxBucket::NeedsYou, "{saved:?}");
    assert_eq!(e.stored().as_deref(), Some(FIRST));
    let log = e.logs.lock().unwrap().clone();
    assert!(log.contains(&card.id) && log.contains(PROVIDER) && log.contains("no room"), "{log}");

    // The same state as after a stop between the save and the closing.
    let again = e.submit(&card, SECOND);
    assert!(again.as_ref().unwrap_err().contains("already has a configured key"), "{again:?}");
    assert_eq!(e.stored().as_deref(), Some(FIRST));
    e.no_key_is_written(&[&saved, &again]);
}

#[test]
fn a_card_that_expired_in_between_stays_expired() {
    let e = Env::new();
    let card = e.card();
    let sent = e.submit_held(&card, FIRST);
    e.sql("UPDATE inbox_cards SET status = 'expired'");
    e.store.let_all_go();
    let saved = sent.join().unwrap();
    let (after, kept) = saved.as_ref().unwrap();
    assert!(*kept && after.status == "expired", "{saved:?}");
    assert_eq!(e.status(&card), "expired");
    assert_eq!(e.stored().as_deref(), Some(FIRST));
    e.no_key_is_written(&[&saved]);
}

/// A save from Settings waits for the card's save, and so is the one that stays.
#[test]
fn a_save_from_settings_at_the_same_moment_is_not_overwritten() {
    let e = Env::new();
    let card = e.card();
    let sent = e.submit_held(&card, FIRST);
    let (vault, (done, returned)) = (e.vault.clone(), channel());
    let settings = std::thread::spawn(move || {
        vault.set_key(PROVIDER, SETTINGS.into());
        done.send(())
    });
    let early = returned.recv_timeout(CHANCE);
    e.store.let_all_go();
    let saved = sent.join().unwrap();
    settings.join().unwrap().unwrap();
    assert_eq!(early, Err(RecvTimeoutError::Timeout), "the save from Settings did not wait");
    assert!(saved.is_ok(), "{saved:?}");
    assert_eq!(e.stored().as_deref(), Some(SETTINGS));
    assert_eq!(e.vault.get_key(PROVIDER).as_deref(), Some(SETTINGS));
    e.no_key_is_written(&[&saved]);
}

#[test]
fn an_audit_log_that_cannot_be_written_does_not_undo_the_save() {
    let e = Env::new();
    let card = e.card();
    e.sql("CREATE TRIGGER no_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'no room'); END");
    let saved = e.submit(&card, FIRST);
    assert_eq!(saved.as_ref().unwrap().0.status, "resolved", "{saved:?}");
    assert_eq!(e.stored().as_deref(), Some(FIRST));
    let log = e.logs.lock().unwrap().clone();
    assert!(log.contains(&card.id) && log.contains("no room"), "{log}");
    e.no_key_is_written(&[&saved]);
}

#[test]
fn a_save_that_does_not_finish_is_not_told_as_saved() {
    let e = Env::new();
    let card = e.card();
    e.store.stop_writes.store(true, SeqCst);
    let lost = e.submit(&card, FIRST);
    assert_eq!(
        lost.as_ref().unwrap_err(),
        "Could not confirm that the key was saved. You can send it again: a key that is already saved is not replaced."
    );
    assert_eq!(e.status(&card), "open");

    // The card can be used again.
    e.store.stop_writes.store(false, SeqCst);
    let saved = e.submit(&card, FIRST);
    assert_eq!(saved.as_ref().unwrap().0.status, "resolved", "{saved:?}");
    e.no_key_is_written(&[&lost, &saved]);
}

/// A store that takes long over one provider's key holds up no other.
#[test]
fn a_slow_read_holds_up_no_other_provider() {
    let e = Env::new();
    e.store.keys.lock().unwrap().insert(OTHER.into(), SECOND.into());
    e.store.hold_reads();
    let vault = e.vault.clone();
    let slow = std::thread::spawn(move || vault.get_key(PROVIDER));
    e.store.wait_for_read(1);
    let (vault, (answer, answered)) = (e.vault.clone(), channel());
    std::thread::spawn(move || answer.send(vault.get_key(OTHER)));
    let other = answered.recv_timeout(Duration::from_secs(5));
    e.store.let_all_go();
    slow.join().unwrap();
    assert_eq!(other.expect("the other key came back").as_deref(), Some(SECOND));
}

/// Where keys change during every read, what was read may have been removed:
/// it is neither used nor kept, and the reading ends.
#[test]
fn a_read_that_is_overtaken_every_time_gives_no_key() {
    let e = Env::new();
    e.store.keys.lock().unwrap().insert(PROVIDER.into(), FIRST.into());
    *e.store.changing.lock().unwrap() = Some(e.vault.clone());
    let (vault, (answer, answered)) = (e.vault.clone(), channel());
    std::thread::spawn(move || answer.send(vault.stored_key(PROVIDER)));
    assert_eq!(answered.recv_timeout(Duration::from_secs(5)), Ok(None));
    assert_eq!(e.store.reads.lock().unwrap().started, 3);
    assert!(!e.vault.configured_providers().contains(&PROVIDER.to_string()));
}
