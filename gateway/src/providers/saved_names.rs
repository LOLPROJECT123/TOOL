//! Which providers have a key saved, noted by name, so that this is known after
//! a restart without reading the key store. No key and no part of one is noted.

use super::keychain::KEY_NAMES;
use super::SecretVault;
use crate::db::Database;
use crate::detect::{ApiProviderStatus, SystemDiscoveryReport};
use anyhow::Result;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, RwLock, RwLockWriteGuard};

/// What came of looking for saved keys, by the names on TOOL's own list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Looked {
    pub found: Vec<&'static str>,
    pub not_found: Vec<&'static str>,
    pub not_checked: Vec<&'static str>,
}

/// The locks of the notes and of the look. `keys` is taken before `waiting`,
/// and `written` before `waiting`. `written` is never taken while `keys` is
/// held, so that a busy database holds up no read of a key in memory. A first
/// read of a key waits for its note.
#[derive(Default)]
pub(super) struct Noting {
    /// The last answer for each name that is not written yet. Held only to put
    /// one in or take them out.
    waiting: Mutex<HashMap<&'static str, bool>>,
    /// Held while notes are written: what each was written as. A name whose
    /// write failed is not here; its answer waits again, and is written with
    /// the next note of any name.
    written: Mutex<HashMap<&'static str, bool>>,
    /// The last look, held while one is at it.
    looking: Mutex<Looked>,
    /// Looks that have ended.
    looks: AtomicU64,
    /// Names whose key in memory the store did not keep when it was saved.
    /// Changed only while `keys` is held for writing.
    unkept: RwLock<HashSet<String>>,
}

/// Runs `f` with the table made.
fn with_table<T>(db: &Database, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    db.with_conn(|c| {
        c.execute_batch("CREATE TABLE IF NOT EXISTS saved_keys (provider TEXT PRIMARY KEY);")?;
        f(c)
    })
}

impl SecretVault {
    /// Notes the names of saved keys in `db`.
    pub fn noting_in(mut self, db: Database) -> Self {
        self.notes = Some(db);
        self
    }

    /// Where the names are noted: only for a store that keeps keys.
    fn notes(&self) -> Option<&Database> {
        self.notes.as_ref().filter(|_| self.backend.is_persistent())
    }

    /// Says whether the key in memory for `provider` is one the store did not
    /// keep. Called with `keys` held for writing.
    pub(super) fn set_unkept(&self, provider: &str, unkept: bool) {
        let mut names = self.noting.unkept.write().unwrap();
        if unkept {
            names.insert(provider.to_string());
        } else {
            names.remove(provider);
        }
    }

    /// Notes what the store has just answered: it keeps a key for `provider`,
    /// or it has none. Takes `keys`, held for writing, so that answers are
    /// queued in their order, and lets go of it before the database is written.
    /// A note that cannot be written is logged, and changes nothing about the
    /// key.
    pub(super) fn note(
        &self,
        keys: RwLockWriteGuard<'_, HashMap<String, String>>,
        provider: &str,
        saved: bool,
    ) {
        // Only TOOL's own names, never other text from a request.
        let Some(&name) = KEY_NAMES.iter().find(|&&known| known == provider) else {
            return;
        };
        {
            let mut none = self.none_there.write().unwrap();
            if saved {
                none.remove(name);
            } else {
                none.insert(name.to_string());
            }
        }
        let Some(db) = self.notes() else { return };
        self.noting.waiting.lock().unwrap().insert(name, saved);
        drop(keys);
        self.write_notes(db);
    }

    /// Writes what is waiting, where it differs from what was written.
    fn write_notes(&self, db: &Database) {
        let mut written = self
            .noting
            .written
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let due = std::mem::take(&mut *self.noting.waiting.lock().unwrap());
        for (name, saved) in due {
            if written.get(name) == Some(&saved) {
                continue;
            }
            let sql = if saved {
                "INSERT OR IGNORE INTO saved_keys (provider) VALUES (?1)"
            } else {
                "DELETE FROM saved_keys WHERE provider = ?1"
            };
            let done = with_table(db, |c| {
                c.execute(sql, params![name])?;
                Ok(())
            });
            match done {
                Ok(()) => {
                    written.insert(name, saved);
                }
                Err(e) => {
                    written.remove(name);
                    // Unless a newer answer is waiting already.
                    self.noting
                        .waiting
                        .lock()
                        .unwrap()
                        .entry(name)
                        .or_insert(saved);
                    tracing::warn!(provider = %name, error = %e, "Could not note whether a key is saved");
                }
            }
        }
    }

    fn noted(&self) -> Vec<String> {
        let Some(db) = self.notes() else {
            return Vec::new();
        };
        with_table(db, |c| {
            let mut all = c.prepare("SELECT provider FROM saved_keys")?;
            let names = all.query_map([], |row| row.get::<_, String>(0))?;
            Ok(names.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "Could not read which keys are saved");
            Vec::new()
        })
    }

    /// The providers to list as having a key: one in memory, or one noted as
    /// saved. Reads nothing from the key store.
    pub fn listed_providers(&self) -> Vec<String> {
        let mut listed = self.configured_providers();
        let noted = self.noted();
        // A note that could not be taken away says nothing against the store.
        let none = self.none_there.read().unwrap();
        for name in noted {
            if !listed.contains(&name) && !none.contains(&name) {
                listed.push(name);
            }
        }
        listed
    }

    /// Says of a listed key whether it is saved or only in memory, and of a
    /// provider without one whether the key store has been looked in.
    pub fn mark_api_providers(&self, providers: &mut [ApiProviderStatus]) {
        let persistent = self.backend.is_persistent();
        let unkept = self.noting.unkept.read().unwrap();
        let none = self.none_there.read().unwrap();
        for p in providers {
            // "memory" only from what is known, never from a missing note.
            let in_memory = !persistent || unkept.contains(&p.provider);
            if p.auth_source == "keychain_store" && in_memory {
                p.auth_source = "memory".into();
            } else if !p.configured && persistent && !none.contains(&p.provider) {
                p.auth_source = "not_checked".into();
            }
        }
    }

    /// Reads each name on TOOL's own list from the key store and notes what it
    /// says. Where the system may ask the owner, this is called only when they
    /// ask for it. The first call without an answer ends the look. A look asked
    /// for while another is at it waits, and is answered by that one.
    pub fn look_for_saved_keys(&self) -> Looked {
        let ended = self.noting.looks.load(SeqCst);
        let mut last = self
            .noting
            .looking
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if self.noting.looks.load(SeqCst) == ended {
            *last = self.look();
            self.noting.looks.fetch_add(1, SeqCst);
        }
        last.clone()
    }

    fn look(&self) -> Looked {
        let mut looked = Looked::default();
        let mut answering = self.backend.is_persistent();
        for &name in KEY_NAMES {
            if answering {
                let _one_at_a_time = self.one_writer();
                match self.read_store(name) {
                    Ok(key) => {
                        let key = key.filter(|k| !k.trim().is_empty());
                        if let Some(k) = &key {
                            crate::sandbox::register_secret_value(k.trim());
                        }
                        let mut map = self.keys.write().unwrap();
                        let saved = key.is_some();
                        match key {
                            Some(k) => {
                                // A key in memory is the newer one.
                                if !map.contains_key(name) {
                                    self.changes.fetch_add(1, SeqCst);
                                    map.insert(name.to_string(), k.clone());
                                }
                                // Whether the store has the very key that is in
                                // memory.
                                let other =
                                    map.get(name).is_some_and(|held| held.trim() != k.trim());
                                self.set_unkept(name, other);
                                looked.found.push(name);
                            }
                            None => {
                                // A key still in memory is nowhere else.
                                self.set_unkept(name, map.contains_key(name));
                                looked.not_found.push(name);
                            }
                        }
                        self.note(map, name, saved);
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!(provider = %name, error = %e, "Stopped looking for saved keys");
                        answering = false;
                    }
                }
            }
            looked.not_checked.push(name);
        }
        looked
    }

    /// Once after start, where reading cannot make the system ask: looks for
    /// saved keys on a thread of its own, so that nothing waits for it.
    pub fn look_in_background(
        &self,
        discovery: Arc<RwLock<Option<SystemDiscoveryReport>>>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if !self.backend.is_persistent() || self.backend.may_ask() {
            return None;
        }
        let vault = self.clone();
        Some(tokio::task::spawn_blocking(move || {
            vault.look_for_saved_keys();
            *discovery.write().unwrap() = None;
        }))
    }
}

/// "Check for saved keys": the owner asks, so the system may ask them in turn.
/// The answer names providers and nothing of any key.
pub async fn check_saved_keys(
    _owner: crate::principal::OwnerOnly,
    State(state): State<crate::api::AppState>,
) -> Response {
    let (vault, discovery) = (state.vault.clone(), state.discovery.clone());
    let looked = tokio::task::spawn_blocking(move || {
        let looked = vault.look_for_saved_keys();
        *discovery.write().unwrap() = None;
        looked
    })
    .await;
    match looked {
        Ok(looked) => Json(looked).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "Could not check for saved keys." })),
        )
            .into_response(),
    }
}
