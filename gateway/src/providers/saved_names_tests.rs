//! The names of saved keys: noted when the store answers, listed without
//! reading it, and looked for by itself only where reading cannot ask. Every
//! store here is a stand-in; the system's own is never touched.

use super::keychain::{KeychainBackend, KEY_NAMES};
use super::saved_names::Looked;
use super::SecretVault;
use crate::db::Database;
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(30);

/// A store that keeps keys, and fails what it is told to.
#[derive(Default)]
pub(crate) struct Store {
    keys: Mutex<HashMap<String, String>>,
    reads: Mutex<Vec<String>>,
    unreadable: Mutex<HashSet<&'static str>>,
    refuses_save: Mutex<bool>,
    refuses_removal: Mutex<bool>,
    cannot_ask: bool,
    /// The next read waits for this.
    slow: Mutex<Option<mpsc::Receiver<()>>>,
}

impl Store {
    pub(crate) fn holding(names: &[&str]) -> Arc<Self> {
        let store = Arc::new(Self::default());
        for name in names {
            store.put(name);
        }
        store
    }

    fn put(&self, name: &str) {
        self.keys
            .lock()
            .unwrap()
            .insert(name.into(), format!("zq-names-4481-of-{name}"));
    }

    fn reads(&self) -> Vec<String> {
        self.reads.lock().unwrap().clone()
    }
}

impl KeychainBackend for Store {
    fn label(&self) -> &'static str {
        "stand_in"
    }

    fn is_persistent(&self) -> bool {
        true
    }

    fn may_ask(&self) -> bool {
        !self.cannot_ask
    }

    fn set_secret(&self, _: &str, account: &str, secret: &str) -> Result<()> {
        if *self.refuses_save.lock().unwrap() {
            return Err(anyhow!("not saved"));
        }
        self.keys
            .lock()
            .unwrap()
            .insert(account.into(), secret.into());
        Ok(())
    }

    fn get_secret(&self, _: &str, account: &str) -> Result<Option<String>> {
        self.reads.lock().unwrap().push(account.into());
        let slow = self.slow.lock().unwrap().take();
        if let Some(let_go) = slow {
            let _ = let_go.recv_timeout(PATIENCE);
        }
        if self.unreadable.lock().unwrap().contains(account) {
            return Err(anyhow!("no answer"));
        }
        Ok(self.keys.lock().unwrap().get(account).cloned())
    }

    fn delete_secret(&self, _: &str, account: &str) -> Result<()> {
        if *self.refuses_removal.lock().unwrap() {
            return Err(anyhow!("not removed"));
        }
        self.keys.lock().unwrap().remove(account);
        Ok(())
    }
}

fn vault(store: &Arc<Store>, db: &Database) -> SecretVault {
    SecretVault::with_backend(store.clone()).noting_in(db.clone())
}

fn database() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("names.db")).unwrap();
    (dir, db)
}

/// What a gateway started later lists, and it reads nothing to say so.
fn listed_after_a_restart(store: &Arc<Store>, db: &Database) -> Vec<String> {
    let before = store.reads().len();
    let mut listed = vault(store, db).listed_providers();
    assert_eq!(store.reads().len(), before, "listing read the key store");
    listed.sort();
    listed
}

#[test]
fn a_kept_key_is_listed_after_a_restart_until_it_is_removed() {
    let (_dir, db) = database();
    let store = Arc::new(Store::default());
    let first = vault(&store, &db);
    assert!(first.save("deepseek", "zq-names-4481".into()).kept);
    assert_eq!(listed_after_a_restart(&store, &db), ["deepseek"]);

    *store.refuses_removal.lock().unwrap() = true;
    assert!(first.remove_key("deepseek").is_err());
    assert_eq!(
        listed_after_a_restart(&store, &db),
        ["deepseek"],
        "the key is still there"
    );

    *store.refuses_removal.lock().unwrap() = false;
    first.remove_key("deepseek").unwrap();
    assert!(listed_after_a_restart(&store, &db).is_empty());
}

#[test]
fn the_note_of_a_replaced_key_goes_with_it() {
    let (_dir, db) = database();
    let store = Arc::new(Store::default());
    let first = vault(&store, &db);
    first.save("openai", "zq-names-earlier".into());
    *store.refuses_save.lock().unwrap() = true;

    // The earlier key stays: so does its note.
    *store.refuses_removal.lock().unwrap() = true;
    assert!(!first.save("openai", "zq-names-new".into()).kept);
    assert_eq!(listed_after_a_restart(&store, &db), ["openai"]);

    *store.refuses_removal.lock().unwrap() = false;
    assert!(!first.save("openai", "zq-names-new".into()).kept);
    assert!(listed_after_a_restart(&store, &db).is_empty());
}

#[test]
fn a_key_that_was_not_kept_is_not_noted() {
    let (_dir, db) = database();
    let store = Arc::new(Store::default());
    *store.refuses_save.lock().unwrap() = true;
    vault(&store, &db).save("claude", "zq-names-4481".into());
    assert!(listed_after_a_restart(&store, &db).is_empty());

    // Only TOOL's own names are written down.
    *store.refuses_save.lock().unwrap() = false;
    vault(&store, &db).save("some other text", "zq-names-4481".into());
    assert!(listed_after_a_restart(&store, &db).is_empty());
}

#[test]
fn a_read_that_finds_none_drops_the_note_and_a_failed_read_does_not() {
    let (_dir, db) = database();
    let store = Store::holding(&["gemini"]);
    assert!(vault(&store, &db).stored_key("gemini").is_some());
    assert_eq!(
        listed_after_a_restart(&store, &db),
        ["gemini"],
        "a read that found one"
    );

    store.keys.lock().unwrap().clear();
    store.unreadable.lock().unwrap().insert("gemini");
    assert!(vault(&store, &db).stored_key("gemini").is_none());
    assert_eq!(
        listed_after_a_restart(&store, &db),
        ["gemini"],
        "a failed read"
    );

    store.unreadable.lock().unwrap().clear();
    assert!(vault(&store, &db).stored_key("gemini").is_none());
    assert!(listed_after_a_restart(&store, &db).is_empty());
}

#[test]
fn a_note_that_cannot_be_written_leaves_the_save_true() {
    let (_dir, db) = database();
    // Something else under the table's name: every note fails.
    db.with_conn(|c| Ok(c.execute_batch("CREATE VIEW saved_keys AS SELECT 1 AS other;")?))
        .unwrap();
    let store = Arc::new(Store::default());
    let first = vault(&store, &db);
    assert!(first.save("minimax", "zq-names-4481".into()).kept);
    assert_eq!(
        first.stored_key("minimax").as_deref(),
        Some("zq-names-4481")
    );
}

#[test]
fn a_note_that_failed_is_written_at_the_next_answer() {
    let (_dir, db) = database();
    db.with_conn(|c| Ok(c.execute_batch("CREATE VIEW saved_keys AS SELECT 1 AS other;")?))
        .unwrap();
    let store = Arc::new(Store::default());
    let first = vault(&store, &db);
    first.save("bedrock", "zq-names-4481".into());
    db.with_conn(|c| Ok(c.execute_batch("DROP VIEW saved_keys;")?))
        .unwrap();
    // The same answer again.
    first.look_for_saved_keys();
    assert_eq!(listed_after_a_restart(&store, &db), ["bedrock"]);
}

#[test]
fn a_note_that_failed_goes_through_with_another_names_note() {
    let (_dir, db) = database();
    db.with_conn(|c| Ok(c.execute_batch("CREATE VIEW saved_keys AS SELECT 1 AS other;")?))
        .unwrap();
    let store = Arc::new(Store::default());
    let first = vault(&store, &db);
    first.save("bedrock", "zq-names-4481".into());
    db.with_conn(|c| Ok(c.execute_batch("DROP VIEW saved_keys;")?))
        .unwrap();
    first.save("gemini", "zq-names-4481".into());
    assert_eq!(listed_after_a_restart(&store, &db), ["bedrock", "gemini"]);
}

#[test]
fn a_removed_key_whose_note_stayed_is_not_listed() {
    let (_dir, db) = database();
    let store = Arc::new(Store::default());
    let first = vault(&store, &db);
    first.save("claude", "zq-names-4481".into());
    db.with_conn(|c| {
        Ok(c.execute_batch(
            "CREATE TRIGGER stays BEFORE DELETE ON saved_keys BEGIN SELECT RAISE(ABORT, 'no'); END;",
        )?)
    })
    .unwrap();
    first.remove_key("claude").unwrap();
    assert!(first.listed_providers().is_empty());
}

#[test]
fn a_look_that_finds_no_key_or_another_leaves_the_one_in_memory_only_there() {
    let (_dir, db) = database();
    let store = Arc::new(Store::default());
    let first = vault(&store, &db);
    first.save("openai", "zq-names-4481".into());

    // The same key, with the line end some stores give back.
    let keys = &store.keys;
    keys.lock()
        .unwrap()
        .insert("openai".into(), "zq-names-4481\n".into());
    first.look_for_saved_keys();
    assert_eq!(source_of(&first, "openai"), "keychain_store");

    keys.lock()
        .unwrap()
        .insert("openai".into(), "zq-names-new".into());
    first.look_for_saved_keys();
    assert_eq!(source_of(&first, "openai"), "memory", "another key");

    keys.lock()
        .unwrap()
        .insert("openai".into(), "zq-names-4481".into());
    first.look_for_saved_keys();
    assert_eq!(source_of(&first, "openai"), "keychain_store");

    keys.lock().unwrap().clear();
    first.look_for_saved_keys();
    assert_eq!(source_of(&first, "openai"), "memory", "no key");
}

#[test]
fn an_answer_already_noted_is_not_written_again() {
    let (_dir, db) = database();
    let store = Arc::new(Store::default());
    let first = vault(&store, &db);
    first.save("databricks", "zq-names-4481".into());
    // Taken away by hand: a write of the same answer would put it back.
    db.with_conn(|c| Ok(c.execute_batch("DELETE FROM saved_keys;")?))
        .unwrap();
    first.look_for_saved_keys();
    assert!(listed_after_a_restart(&store, &db).is_empty());
}

#[test]
fn a_key_read_answers_while_the_database_is_held() {
    let (_dir, db) = database();
    let store = Store::holding(&["gemini"]);
    let first = vault(&store, &db);

    let (held, is_held) = mpsc::channel();
    let (let_go, hold) = mpsc::channel::<()>();
    let holder = {
        let db = db.clone();
        thread::spawn(move || {
            db.with_conn(|_| {
                held.send(()).unwrap();
                let _ = hold.recv_timeout(PATIENCE * 2);
                Ok(())
            })
        })
    };
    is_held.recv_timeout(PATIENCE).unwrap();

    // A read of the keys in memory, which a lock on them would hold up.
    let answers = |name: &'static str| {
        let vault = first.clone();
        let (seen, saw) = mpsc::channel();
        thread::spawn(move || {
            let until = Instant::now() + PATIENCE;
            while !vault.configured_providers().iter().any(|p| p == name) && Instant::now() < until
            {
                thread::sleep(Duration::from_millis(10));
            }
            let _ = seen.send(());
        });
        saw.recv_timeout(Duration::from_secs(10)).is_ok()
    };
    let saving = {
        let vault = first.clone();
        thread::spawn(move || vault.save("claude", "zq-names-held".into()).kept)
    };
    let during_a_save = answers("claude");
    let reading = {
        let vault = first.clone();
        thread::spawn(move || vault.stored_key("gemini").is_some())
    };
    let during_a_first_read = during_a_save && answers("gemini");

    let_go.send(()).unwrap();
    holder.join().unwrap().unwrap();
    assert!(saving.join().unwrap() && reading.join().unwrap());
    assert!(during_a_save, "a key read waited for the database");
    assert!(during_a_first_read, "a second note held up the keys");
    assert_eq!(listed_after_a_restart(&store, &db), ["claude", "gemini"]);
}

#[test]
fn two_looks_at_once_ask_each_name_once() {
    let (_dir, db) = database();
    let store = Store::holding(&["claude"]);
    let (let_go, slow) = mpsc::channel();
    *store.slow.lock().unwrap() = Some(slow);
    let first = vault(&store, &db);
    let look = |vault: SecretVault| thread::spawn(move || vault.look_for_saved_keys());

    let one = look(first.clone());
    let until = Instant::now() + PATIENCE;
    while store.reads().is_empty() && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
    let two = look(first);
    // Time for the second to reach the first's lock.
    thread::sleep(Duration::from_secs(1));
    let_go.send(()).unwrap();
    assert_eq!(one.join().unwrap(), two.join().unwrap());
    assert_eq!(store.reads(), KEY_NAMES);
}

#[test]
fn a_look_stops_at_the_first_call_without_an_answer() {
    let (_dir, db) = database();
    let store = Store::holding(&[KEY_NAMES[0], KEY_NAMES[3]]);
    store.unreadable.lock().unwrap().insert(KEY_NAMES[2]);
    let looked = vault(&store, &db).look_for_saved_keys();
    assert_eq!(
        looked,
        Looked {
            found: vec![KEY_NAMES[0]],
            not_found: vec![KEY_NAMES[1]],
            not_checked: KEY_NAMES[2..].to_vec(),
        }
    );
    assert_eq!(store.reads(), KEY_NAMES[..3], "nothing is asked after it");
    assert_eq!(listed_after_a_restart(&store, &db), [KEY_NAMES[0]]);
    let answer = serde_json::to_string(&looked).unwrap();
    assert!(!answer.contains("zq-names-4481"), "{answer}");
}

#[test]
fn a_look_keeps_the_newer_key_in_memory() {
    let (_dir, db) = database();
    let store = Store::holding(&["qwen"]);
    let first = vault(&store, &db);
    *store.refuses_save.lock().unwrap() = true;
    *store.refuses_removal.lock().unwrap() = true;
    first.save("qwen", "zq-names-newer".into());
    first.look_for_saved_keys();
    assert_eq!(first.stored_key("qwen").as_deref(), Some("zq-names-newer"));
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_read_by_itself_where_reading_can_ask() {
    let (_dir, db) = database();
    let asks = Store::holding(&["claude"]);
    assert!(asks.may_ask());
    assert!(vault(&asks, &db)
        .look_in_background(Arc::default())
        .is_none());
    assert!(asks.reads().is_empty());

    let silent = Arc::new(Store {
        cannot_ask: true,
        ..Store::default()
    });
    silent.put("claude");
    let looking = vault(&silent, &db).look_in_background(Arc::default());
    looking
        .expect("a store that cannot ask is looked in")
        .await
        .unwrap();
    assert_eq!(silent.reads(), KEY_NAMES);
    assert_eq!(listed_after_a_restart(&silent, &db), ["claude"]);
}

#[test]
fn a_provider_is_marked_saved_in_memory_or_not_checked() {
    let (_dir, db) = database();
    let store = Store::holding(&["deepseek"]);
    let first = vault(&store, &db);
    let status = |name: &str, source: &str| crate::detect::ApiProviderStatus {
        provider: name.into(),
        display_name: name.into(),
        configured: source != "not_configured",
        auth_source: source.into(),
        residency_label: Default::default(),
    };
    let marked = |vault: &SecretVault, name: &str, source: &str| {
        let mut one = [status(name, source)];
        vault.mark_api_providers(&mut one);
        one[0].auth_source.clone()
    };
    assert_eq!(marked(&first, "openai", "not_configured"), "not_checked");
    assert!(first.stored_key("openai").is_none());
    assert_eq!(marked(&first, "openai", "not_configured"), "not_configured");
    assert!(first.stored_key("deepseek").is_some());
    assert_eq!(
        marked(&first, "deepseek", "keychain_store"),
        "keychain_store"
    );
    *store.refuses_save.lock().unwrap() = true;
    first.save("claude", "zq-names-4481".into());
    assert_eq!(marked(&first, "claude", "keychain_store"), "memory");
    assert_eq!(marked(&first, "claude", "env_var"), "env_var");
}

/// What `mark_api_providers` makes of a listed key for `name`.
fn source_of(vault: &SecretVault, name: &str) -> String {
    let mut one = [crate::detect::ApiProviderStatus {
        provider: name.into(),
        display_name: name.into(),
        configured: true,
        auth_source: "keychain_store".into(),
        residency_label: Default::default(),
    }];
    vault.mark_api_providers(&mut one);
    one[0].auth_source.clone()
}

#[test]
fn a_kept_key_is_never_called_memory_only_for_want_of_a_note() {
    let (_dir, db) = database();
    // Something else under the table's name: no note is read or written.
    db.with_conn(|c| Ok(c.execute_batch("CREATE VIEW saved_keys AS SELECT 1 AS other;")?))
        .unwrap();
    let store = Arc::new(Store::default());
    let first = vault(&store, &db);
    assert!(first.save("openrouter", "zq-names-4481".into()).kept);
    assert_eq!(source_of(&first, "openrouter"), "keychain_store");
}

#[test]
fn a_key_that_was_not_kept_is_memory_only_until_the_store_has_it() {
    let (_dir, db) = database();
    let store = Arc::new(Store::default());
    let first = vault(&store, &db);
    first.save("opencode", "zq-names-earlier".into());
    *store.refuses_save.lock().unwrap() = true;
    *store.refuses_removal.lock().unwrap() = true;
    first.save("opencode", "zq-names-new".into());
    // The earlier key is still noted.
    assert_eq!(listed_after_a_restart(&store, &db), ["opencode"]);
    assert_eq!(source_of(&first, "opencode"), "memory");

    // A look finds another key in the store: still memory only.
    first.look_for_saved_keys();
    assert_eq!(source_of(&first, "opencode"), "memory");

    // A save that did not answer had in fact gone through.
    store
        .keys
        .lock()
        .unwrap()
        .insert("opencode".into(), "zq-names-new".into());
    first.look_for_saved_keys();
    assert_eq!(source_of(&first, "opencode"), "keychain_store");

    first.save("opencode", "zq-names-newer".into());
    *store.refuses_save.lock().unwrap() = false;
    first.save("opencode", "zq-names-newer".into());
    assert_eq!(
        source_of(&first, "opencode"),
        "keychain_store",
        "a kept save"
    );

    let in_memory =
        SecretVault::with_backend(Arc::new(super::keychain::MemoryFallbackKeychain::default()));
    assert_eq!(
        source_of(&in_memory, "openai"),
        "memory",
        "a store that keeps nothing"
    );
}
