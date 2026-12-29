//! The Linux Secret Service: the choice and what is passed on, on every
//! system; the calls on Unix, against a stand-in named `secret-tool` in the
//! test's own folder. No real key store is touched.

use super::*;

#[test]
fn the_program_is_taken_from_the_fixed_folders_only() {
    let at = |folder: &str| Path::new(folder).join("secret-tool");
    assert_eq!(find_secret_tool(|_| true), Some(at("/usr/local/bin")));
    assert_eq!(find_secret_tool(|p| p == at("/bin")), Some(at("/bin")));
    assert_eq!(find_secret_tool(|_| false), None);
}

/// A new provider goes on `KEY_NAMES` too, or its key is not kept.
#[test]
fn every_provider_the_app_offers_a_key_for_has_its_name_on_the_list() {
    // The pickers of the page, read from its source.
    let page = include_str!("../../../web/src/App.tsx");
    let pickers: Vec<Vec<&str>> = page
        .split("value={keyProvider}")
        .skip(1)
        .map(|rest| {
            let picker = rest.split("</select>").next().unwrap();
            let options = picker.split("<option value=\"").skip(1);
            options.map(|o| o.split('"').next().unwrap()).collect()
        })
        .collect();
    assert_eq!(pickers.len(), 2);
    assert!(pickers.iter().all(|p| p.len() >= 12), "{pickers:?}");

    let offered = pickers.concat().into_iter();
    let balances = crate::balances::Provider::ALL.map(|p| p.id());
    for name in offered
        .chain(balances)
        .chain(crate::spend::PAID_PROVIDERS.iter().copied())
        .chain(crate::inbox::ALLOWED_SECRET_PROVIDERS.iter().copied())
    {
        assert_eq!(name_to_pass(name).as_deref(), Some(name));
    }
}

#[test]
fn an_egress_rule_key_has_a_name_in_the_shape_the_rules_take() {
    let longest = format!("egress:{}", "a".repeat(64));
    for name in ["egress:github", "egress:a-b_c.9", "egress:-x", &longest] {
        assert_eq!(name_to_pass(name).as_deref(), Some(name));
    }
    let too_long = format!("egress:{}", "a".repeat(65));
    for name in [
        "made-up-provider",
        "-x",
        "--label",
        "",
        "OpenAI",
        "openai ",
        "egress:",
        "egress:A",
        "egress:a b",
        "egress:a/b",
        "egress:a\nb",
        &too_long,
    ] {
        assert_eq!(name_to_pass(name), None, "{name:?}");
    }
}

/// The rules' own check and the name that is passed on agree.
#[test]
fn every_name_an_egress_rule_takes_is_passed_on() {
    let both = |rule: &str| {
        let name = format!("egress:{rule}");
        let taken = crate::egress::cred_proxy::secret_name_ok(rule);
        let passed = name_to_pass(&name);
        assert_eq!(passed.as_deref(), taken.then_some(&*name), "{rule:?}");
    };
    for character in '\0'..=char::MAX {
        both(&character.to_string());
    }
    for length in [0, 1, 64, 65] {
        both(&"a".repeat(length));
    }
}

/// The line `security` would be given for `key`, or `None` where it is not.
fn mac_line(key: &str) -> Option<String> {
    format_macos_security_stdin_add("harness-byok", "openai", key).ok()
}

#[test]
fn the_line_for_the_macos_program_is_4000_bytes_at_most() {
    let around_the_key = mac_line("").unwrap().len();
    let line_of = |length: usize| mac_line(&"k".repeat(length - around_the_key));
    assert_eq!(line_of(3999).map(|l| l.len()), Some(3999));
    assert_eq!(line_of(4000).map(|l| l.len()), Some(4000));
    assert_eq!(line_of(4001), None);
    // An escaped character counts twice.
    let quotes = "\"".repeat((4000 - around_the_key) / 2 + 1);
    assert_eq!(mac_line(&quotes), None);
}

#[test]
fn the_macos_program_gets_only_a_key_it_gives_back_as_it_was() {
    for key in [
        "made\tup",
        "made-\u{e9}",
        "made-up\u{7f}",
        " made-up",
        "made-up ",
        "made\nup",
    ] {
        assert_eq!(mac_line(key), None, "{key:?}");
    }
    assert_eq!(
        mac_line(r#"a "quoted" \ key~"#).unwrap(),
        "add-generic-password -U -s \"harness-byok\" -a \"openai\" -w \"a \\\"quoted\\\" \\\\ key~\"\n"
    );
}

#[test]
fn only_a_silent_no_counts_as_an_answer() {
    assert!(answers_no_such_key(false, Some(1), b""));
    // A key under a name that cannot exist is no answer to go by.
    assert!(!answers_no_such_key(true, Some(0), b""));
    assert!(!answers_no_such_key(
        false,
        Some(1),
        b"secret-tool: made-up words"
    ));
    assert!(!answers_no_such_key(false, None, b""));
}

#[test]
fn only_local_socket_addresses_are_passed_on() {
    for good in [
        "unix:path=/run/user/1000/bus",
        "unix:abstract=/tmp/dbus-AbC123,guid=0123456789abcdef",
        "unix:guid=0123,path=/run/user/1000/bus",
        "unix:path=/run/user/1000/bus;unix:abstract=x",
    ] {
        assert!(local_bus_address(good), "{good}");
    }
    for bad in [
        "",
        "tcp:host=example.org,port=1",
        "nonce-tcp:host=localhost,port=1,noncefile=/tmp/n",
        "unixexec:path=/bin/sh",
        "autolaunch:",
        "unix:",
        "unix:path=",
        "unix:path=relative",
        "unix:abstract=",
        "unix:runtime=yes",
        "unix:tmpdir=/tmp",
        "unix:guid=0123",
        "unix:path=/a,abstract=b",
        "unix:path=/a,host=example.org",
        "unix:path=/a;tcp:host=example.org,port=1",
        "unix:path=/a;",
    ] {
        assert!(!local_bus_address(bad), "{bad}");
    }
}

#[test]
fn each_variable_is_passed_on_only_when_it_is_sound() {
    let bus = "unix:path=/run/user/7/bus";
    let mine = Some((true, 7));
    assert_eq!(
        session_variables(Some(bus), Some("/run/user/7"), mine, 7),
        [
            ("DBUS_SESSION_BUS_ADDRESS", bus.to_string()),
            ("XDG_RUNTIME_DIR", "/run/user/7".to_string())
        ]
    );
    assert!(session_variables(None, None, None, 7).is_empty());
    assert!(session_variables(Some("tcp:host=a,port=1"), None, None, 7).is_empty());
    // Not absolute, not there, not a folder, another user's.
    assert!(session_variables(None, Some("run/user/7"), mine, 7).is_empty());
    assert!(session_variables(None, Some("/run/user/7"), None, 7).is_empty());
    assert!(session_variables(None, Some("/run/user/7"), Some((false, 7)), 7).is_empty());
    assert!(session_variables(None, Some("/run/user/7"), Some((true, 0)), 7).is_empty());
}

/// The vault while its store is at work, on a store that waits to be told.
mod vault {
    use super::super::{KeychainBackend, MemoryFallbackKeychain, KEYCHAIN_SERVICE_NAME};
    use crate::providers::SecretVault;
    use anyhow::{anyhow, Result};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    /// Only so that a lock held where it should not be fails the test instead
    /// of hanging it.
    const PATIENCE: Duration = Duration::from_secs(30);

    #[derive(Default)]
    struct Store {
        inner: MemoryFallbackKeychain,
        /// The next call of this name says it has arrived and waits.
        held: Mutex<Option<(&'static str, Sender<()>, Receiver<()>)>>,
        refuses_removal: AtomicBool,
    }

    impl Store {
        /// Gives where the held call says it has arrived, and what lets it go.
        fn hold(&self, call: &'static str) -> (Receiver<()>, Sender<()>) {
            let (arrive, arrived) = channel();
            let (go, wait) = channel();
            *self.held.lock().unwrap() = Some((call, arrive, wait));
            (arrived, go)
        }

        fn pause(&self, call: &str) {
            let taken = {
                let mut held = self.held.lock().unwrap();
                match held.as_ref() {
                    Some((name, ..)) if *name == call => held.take(),
                    _ => None,
                }
            };
            if let Some((_, arrive, wait)) = taken {
                arrive.send(()).unwrap();
                // Longer than a test waits for anything else meanwhile.
                wait.recv_timeout(3 * PATIENCE).expect("never let go");
            }
        }

        fn put(&self, provider: &str, key: &str) {
            self.inner
                .set_secret(KEYCHAIN_SERVICE_NAME, provider, key)
                .unwrap();
        }
    }

    impl KeychainBackend for Store {
        fn label(&self) -> &'static str {
            "held"
        }
        fn is_persistent(&self) -> bool {
            true
        }
        fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
            self.pause("set");
            self.inner.set_secret(service, account, secret)
        }
        fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
            // Read first: what is given after the wait may be out of date.
            let read = self.inner.get_secret(service, account);
            self.pause("get");
            read
        }
        fn delete_secret(&self, service: &str, account: &str) -> Result<()> {
            self.pause("delete");
            if self.refuses_removal.load(SeqCst) {
                return Err(anyhow!("refused"));
            }
            self.inner.delete_secret(service, account)
        }
    }

    const ONE: &str = "openai_compat";
    const OTHER: &str = "made-up-provider";
    const OLD: &str = "zzmade-up-key-before";
    const NEW: &str = "zzmade-up-key-after";

    fn setup() -> (SecretVault, Arc<Store>) {
        let store = Arc::new(Store::default());
        (SecretVault::with_backend(store.clone()), store)
    }

    fn read_aside(vault: &SecretVault, provider: &'static str) -> Receiver<Option<String>> {
        let (send, receive) = channel();
        let vault = vault.clone();
        // Never the environment, which `get_key` would fall back on.
        thread::spawn(move || send.send(vault.stored_key(provider)));
        receive
    }

    fn write_aside(vault: &SecretVault, key: &'static str) -> thread::JoinHandle<bool> {
        let vault = vault.clone();
        thread::spawn(move || vault.set_key(ONE, key.into()))
    }

    /// Keeps what `security` would be given, and refuses what it would not.
    #[derive(Default)]
    struct AsForMacos(MemoryFallbackKeychain);

    impl KeychainBackend for AsForMacos {
        fn label(&self) -> &'static str {
            "as_for_macos"
        }
        fn is_persistent(&self) -> bool {
            true
        }
        fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
            super::super::format_macos_security_stdin_add(service, account, secret)?;
            self.0.set_secret(service, account, secret)
        }
        fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
            self.0.get_secret(service, account)
        }
        fn delete_secret(&self, service: &str, account: &str) -> Result<()> {
            self.0.delete_secret(service, account)
        }
    }

    #[test]
    fn a_pasted_space_or_line_end_is_taken_off_before_the_key_is_kept() {
        let store = Arc::new(MemoryFallbackKeychain::default());
        let vault = SecretVault::with_backend(store.clone());
        vault.set_key("openai", " sk-made-up \r\n".into());
        let asked = vault.set_key_if_absent("deepseek", "\tsk-made-up-2\n".into());
        assert_eq!(asked.unwrap(), Some(false));
        for (name, key) in [("openai", "sk-made-up"), ("deepseek", "sk-made-up-2")] {
            assert_eq!(vault.stored_key(name).as_deref(), Some(key));
            let kept = store.get_secret(KEYCHAIN_SERVICE_NAME, name).unwrap();
            assert_eq!(kept.as_deref(), Some(key));
        }
    }

    #[test]
    fn what_a_store_will_not_keep_is_judged_after_the_trimming() {
        let vault = SecretVault::with_backend(Arc::new(AsForMacos::default()));
        assert!(vault.set_key("openai", " sk-made-up \n".into()));
        assert!(!vault.set_key("openai", "sk-made\tup \n".into()));
        assert_eq!(vault.stored_key("openai").as_deref(), Some("sk-made\tup"));
    }

    /// A store that fails where it is told to and notes what it was asked.
    #[derive(Default)]
    struct Failing {
        inner: MemoryFallbackKeychain,
        refuses_save: AtomicBool,
        silent_on_save: AtomicBool,
        refuses_read: AtomicBool,
        refuses_removal: AtomicBool,
        forgets_at_restart: AtomicBool,
        asked: Mutex<Vec<&'static str>>,
    }

    impl Failing {
        fn note(&self, call: &'static str, fails: &AtomicBool) -> Result<()> {
            self.asked.lock().unwrap().push(call);
            match fails.load(SeqCst) {
                true => Err(anyhow!("made-up failure")),
                false => Ok(()),
            }
        }

        fn has(&self) -> Option<String> {
            self.inner.get_secret(KEYCHAIN_SERVICE_NAME, ONE).unwrap()
        }
    }

    impl KeychainBackend for Failing {
        fn label(&self) -> &'static str {
            "failing"
        }
        fn is_persistent(&self) -> bool {
            !self.forgets_at_restart.load(SeqCst)
        }
        fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
            let noted = self.note("set", &self.refuses_save);
            if self.silent_on_save.load(SeqCst) {
                return Err(super::super::SaveNotAnswered("made-up silence").into());
            }
            noted?;
            self.inner.set_secret(service, account, secret)
        }
        fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
            self.note("get", &self.refuses_read)?;
            self.inner.get_secret(service, account)
        }
        fn delete_secret(&self, service: &str, account: &str) -> Result<()> {
            self.note("delete", &self.refuses_removal)?;
            self.inner.delete_secret(service, account)
        }
    }

    /// A vault on a store with `earlier` saved, which refuses the next save.
    fn refusing(earlier: Option<&str>) -> (SecretVault, Arc<Failing>) {
        let store = Arc::new(Failing::default());
        if let Some(key) = earlier {
            store
                .inner
                .set_secret(KEYCHAIN_SERVICE_NAME, ONE, key)
                .unwrap();
        }
        store.refuses_save.store(true, SeqCst);
        (SecretVault::with_backend(store.clone()), store)
    }

    fn asked(store: &Failing) -> Vec<&'static str> {
        std::mem::take(&mut *store.asked.lock().unwrap())
    }

    #[test]
    fn a_key_that_is_replaced_by_one_the_store_will_not_take_is_removed() {
        let (vault, store) = refusing(Some(OLD));
        let saved = vault.save(ONE, NEW.into());
        assert!(!saved.kept);
        assert_eq!(saved.earlier, Some(crate::providers::EARLIER_KEY_REMOVED));
        assert_eq!(store.has(), None);
        assert_eq!(asked(&store), ["set", "get", "delete"]);
        assert_eq!(vault.stored_key(ONE).as_deref(), Some(NEW));

        // With none saved there is none to remove.
        let (vault, store) = refusing(None);
        assert_eq!(vault.save(ONE, NEW.into()).earlier, None);
        assert_eq!(asked(&store), ["set", "get"]);

        // The same key again is there already, so it is kept.
        let (vault, store) = refusing(Some(NEW));
        let saved = vault.save(ONE, NEW.into());
        assert!(saved.kept);
        assert_eq!(saved.earlier, None);
        assert_eq!(store.has().as_deref(), Some(NEW));
        assert_eq!(asked(&store), ["set", "get"]);
    }

    #[test]
    fn a_store_that_forgets_at_a_restart_is_not_asked_about_an_earlier_key() {
        let (vault, store) = refusing(Some(OLD));
        store.forgets_at_restart.store(true, SeqCst);
        let saved = vault.save(ONE, NEW.into());
        assert!(!saved.kept);
        assert_eq!(saved.earlier, None);
        assert_eq!(asked(&store), ["set"]);
        assert_eq!(store.has().as_deref(), Some(OLD));
    }

    #[test]
    fn an_earlier_key_that_may_still_be_there_is_told() {
        let (vault, store) = refusing(Some(OLD));
        store.refuses_removal.store(true, SeqCst);
        let saved = vault.save(ONE, NEW.into());
        assert_eq!(saved.earlier, Some(crate::providers::EARLIER_KEY_STAYS));
        assert_eq!(store.has().as_deref(), Some(OLD));
        assert_eq!(vault.stored_key(ONE).as_deref(), Some(NEW));
        // The removal is checked with a read before anything is said.
        assert_eq!(asked(&store), ["set", "get", "delete", "get"]);

        let unchecked = Some(crate::providers::EARLIER_KEY_UNCHECKED);
        let (vault, store) = refusing(Some(OLD));
        store.refuses_read.store(true, SeqCst);
        assert_eq!(vault.save(ONE, NEW.into()).earlier, unchecked);
        assert_eq!(asked(&store), ["set", "get"]);

        // A store that did not answer is not asked again.
        let (vault, store) = refusing(Some(OLD));
        store.silent_on_save.store(true, SeqCst);
        assert_eq!(vault.save(ONE, NEW.into()).earlier, unchecked);
        assert_eq!(asked(&store), ["set"]);
    }

    fn one_worker() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .build()
            .unwrap()
    }

    /// Whether the runtime's one worker gets to something else.
    fn answers(runtime: &tokio::runtime::Runtime) -> bool {
        let (answer, answered) = channel();
        runtime.spawn(async move { answer.send(()) });
        answered.recv_timeout(PATIENCE).is_ok()
    }

    #[test]
    fn other_work_goes_on_while_the_store_is_at_a_call() {
        for (call, removing) in [("get", false), ("set", false), ("delete", true)] {
            let (vault, store) = setup();
            if call != "set" {
                store.put(ONE, OLD);
            }
            let runtime = one_worker();
            let (arrived, go) = store.hold(call);
            let held = runtime.spawn(async move {
                match call {
                    "get" => assert_eq!(vault.stored_key(ONE).as_deref(), Some(OLD)),
                    _ if removing => vault.remove_key(ONE).unwrap(),
                    _ => assert!(vault.set_key(ONE, NEW.into())),
                }
            });
            arrived.recv_timeout(PATIENCE).unwrap();
            let other = answers(&runtime);
            go.send(()).unwrap();
            runtime.block_on(held).unwrap();
            assert!(other, "{call} held up other work");
        }
    }

    #[test]
    fn other_work_goes_on_while_a_second_save_waits_for_the_first() {
        let (vault, store) = setup();
        let runtime = one_worker();
        let (arrived, go) = store.hold("set");
        let one = vault.clone();
        let first = runtime.spawn(async move { one.set_key(ONE, OLD.into()) });
        arrived.recv_timeout(PATIENCE).unwrap();
        let (started, has_started) = channel();
        let two = vault.clone();
        // Nothing is awaited between the word and the save.
        let second = runtime.spawn(async move {
            started.send(()).unwrap();
            two.set_key(ONE, NEW.into())
        });
        let reached = has_started.recv_timeout(PATIENCE).is_ok();
        let other = reached && answers(&runtime);
        go.send(()).unwrap();
        assert!(runtime.block_on(first).unwrap());
        assert!(runtime.block_on(second).unwrap());
        assert!(other, "the waiting save held up other work");
        assert_eq!(vault.stored_key(ONE).as_deref(), Some(NEW));
    }

    #[test]
    fn the_store_is_used_as_before_off_a_runtime_of_many_threads() {
        let each_call = || {
            let (vault, store) = setup();
            assert!(vault.set_key(ONE, NEW.into()));
            vault.remove_key(ONE).unwrap();
            store.put(ONE, OLD);
            assert_eq!(vault.stored_key(ONE).as_deref(), Some(OLD));
        };
        // No runtime.
        each_call();
        let one_thread = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        one_thread.block_on(async { each_call() });
        // A thread for blocking work, of either kind of runtime.
        one_thread
            .block_on(one_thread.spawn_blocking(each_call))
            .unwrap();
        let many = one_worker();
        many.block_on(many.spawn_blocking(each_call)).unwrap();
        many.block_on(async { each_call() });
    }

    #[test]
    fn a_save_that_replaces_nothing_asks_the_store_as_before() {
        let (vault, store) = refusing(Some(OLD));
        store.refuses_save.store(false, SeqCst);
        let saved = vault.save(ONE, NEW.into());
        assert!(saved.kept);
        assert_eq!(saved.earlier, None);
        assert_eq!(asked(&store), ["set"]);

        // Where a key is saved only if none is there.
        let (vault, store) = refusing(None);
        assert_eq!(
            vault.set_key_if_absent(ONE, NEW.into()).unwrap(),
            Some(false)
        );
        assert_eq!(asked(&store), ["get", "set"]);
    }

    #[test]
    fn another_key_is_read_while_a_save_or_a_removal_waits_in_the_store() {
        for (call, key) in [("set", NEW), ("delete", "")] {
            let (vault, store) = setup();
            vault.set_key(OTHER, OLD.into());
            let (arrived, go) = store.hold(call);
            let writer = write_aside(&vault, key);
            arrived.recv_timeout(PATIENCE).unwrap();
            let read = read_aside(&vault, OTHER).recv_timeout(PATIENCE);
            go.send(()).unwrap();
            writer.join().unwrap();
            assert_eq!(
                read.expect("held up by the store").as_deref(),
                Some(OLD),
                "{call}"
            );
        }
    }

    /// The read has the old key in hand while the key is changed.
    #[test]
    fn a_read_that_a_change_overtakes_does_not_bring_the_old_key_back() {
        for (key, expected) in [("", None), (NEW, Some(NEW))] {
            let (vault, store) = setup();
            store.put(ONE, OLD);
            let (arrived, go) = store.hold("get");
            let read = read_aside(&vault, ONE);
            arrived.recv_timeout(PATIENCE).unwrap();
            vault.set_key(ONE, key.into());
            go.send(()).unwrap();
            assert_eq!(read.recv_timeout(PATIENCE).unwrap().as_deref(), expected);
            assert_eq!(vault.stored_key(ONE).as_deref(), expected);
        }
    }

    /// The read is done while the store is still at work on the change.
    #[test]
    fn a_key_read_while_a_change_waits_is_replaced_or_forgotten_by_it() {
        for (call, key, expected) in [("delete", "", None), ("set", NEW, Some(NEW))] {
            let (vault, store) = setup();
            store.put(ONE, OLD);
            let (arrived, go) = store.hold(call);
            let writer = write_aside(&vault, key);
            arrived.recv_timeout(PATIENCE).unwrap();
            let read = read_aside(&vault, ONE).recv_timeout(PATIENCE);
            go.send(()).unwrap();
            writer.join().unwrap();
            assert_eq!(
                read.expect("held up by the store").as_deref(),
                Some(OLD),
                "{call}"
            );
            assert_eq!(vault.stored_key(ONE).as_deref(), expected, "{call}");
        }
    }

    #[test]
    fn a_refused_removal_is_told_to_one_who_asks_and_keeps_the_key() {
        let (vault, store) = setup();
        vault.set_key(ONE, OLD.into());
        store.refuses_removal.store(true, SeqCst);
        let why = vault.remove_key(ONE).unwrap_err().to_string();
        assert_eq!(
            why,
            "The key could not be removed from this computer's key store. It is still saved there."
        );
        assert_eq!(vault.configured_providers(), [ONE]);
        // Setting an empty key forgets it here, as before.
        assert!(!vault.set_key(ONE, String::new()));
        assert!(vault.configured_providers().is_empty());

        // Where the store has none, there was nothing to refuse.
        vault.remove_key(OTHER).unwrap();
        store.refuses_removal.store(false, SeqCst);
        vault.remove_key(ONE).unwrap();
        assert_eq!(vault.stored_key(ONE), None);
    }
}

#[cfg(unix)]
mod calls {
    use super::super::secret_service::LinuxSecretService;
    use super::super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    const NAME: &str = "harness-byok";
    const SECRET: &str = "sk-made-up-0123456789";
    /// Does what the files beside it say and writes down what it was given. A
    /// file named for the first argument, as `clear.code`, goes before the one
    /// for every call.
    const SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
verb=$1
of() { if [ -f "$dir/$verb.$1" ]; then echo "$dir/$verb.$1"; else echo "$dir/$1"; fi; }
echo $$ > "$dir/pid"
printf '%s\n' "$@" > "$dir/args"
echo "$verb" >> "$dir/calls"
env > "$dir/env"
if [ -f "$(of deaf)" ]; then exit 0; fi
cat > "$dir/stdin"
f=$(of err); if [ -f "$f" ]; then cat "$f" >&2; fi
f=$(of out); if [ -f "$f" ]; then cat "$f"; fi
if [ -f "$(of sleep)" ]; then exec sleep 60; fi
f=$(of code); if [ -f "$f" ]; then exit "$(cat "$f")"; fi
exit 0
"#;

    struct Stand {
        service: LinuxSecretService,
        dir: TempDir,
    }

    impl Stand {
        fn new() -> Stand {
            let dir = tempfile::tempdir().unwrap();
            let program = dir.path().join("secret-tool");
            // Written by another process: a file this one wrote can be "busy".
            let mut writer = Command::new("sh")
                .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
                .arg(&program)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            std::io::Write::write_all(&mut writer.stdin.take().unwrap(), SCRIPT.as_bytes())
                .unwrap();
            assert!(writer.wait().unwrap().success());
            let variables = vec![("XDG_RUNTIME_DIR", "/run/user/made-up".to_string())];
            let service = LinuxSecretService {
                program,
                variables,
                limit: Duration::from_secs(30),
            };
            Stand { service, dir }
        }

        fn says(&self, file: &str, text: &str) {
            std::fs::write(self.dir.path().join(file), text).unwrap();
        }

        fn got(&self, file: &str) -> String {
            std::fs::read_to_string(self.dir.path().join(file)).unwrap()
        }

        /// Whether the last program started is no longer there.
        fn child_is_gone(&self) -> bool {
            let pid = self.got("pid").trim().parse().unwrap();
            // SAFETY: signal 0 sends nothing; it only asks.
            unsafe { libc::kill(pid, 0) != 0 }
        }

        /// The macOS store, on this stand-in.
        fn mac(&self, limit: Duration) -> MacosKeychain {
            let program = self.service.program.to_str().unwrap().to_string();
            MacosKeychain {
                program: Box::leak(program.into_boxed_str()),
                limit,
            }
        }
    }

    #[test]
    fn the_look_at_start_takes_a_silent_no_and_writes_nothing() {
        let stand = Stand::new();
        stand.says("code", "1");
        assert!(stand.service.answers(Duration::from_secs(30)));
        let args = stand.got("args");
        assert!(
            args.starts_with("lookup\nservice\nharness-byok-probe\naccount\n"),
            "{args}"
        );
        assert_eq!(stand.got("stdin"), "");

        stand.says("err", "secret-tool: made-up words");
        assert!(!stand.service.answers(Duration::from_secs(30)));
    }

    #[test]
    fn a_program_that_answers_otherwise_or_not_at_all_is_not_taken() {
        let stand = Stand::new();
        // Ends well, with a key that cannot be there.
        assert!(!stand.service.answers(Duration::from_secs(30)));
        stand.says("sleep", "");
        let start = Instant::now();
        assert!(!stand.service.answers(Duration::from_secs(2)));
        assert!(stand.child_is_gone());
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{:?}",
            start.elapsed()
        );

        let mut missing = Stand::new();
        missing.service.program = missing.dir.path().join("not-there");
        assert!(!missing.service.answers(Duration::from_secs(5)));
    }

    #[test]
    fn a_key_is_saved_over_stdin_and_never_as_an_argument() {
        let stand = Stand::new();
        stand.service.set_secret(NAME, "openai", SECRET).unwrap();
        assert_eq!(stand.got("stdin"), SECRET);
        assert_eq!(
            stand.got("args"),
            "store\n--label\nharness-byok (openai)\nservice\nharness-byok\naccount\nopenai\n"
        );

        stand.says("code", "1");
        stand.says("err", SECRET);
        let why = stand
            .service
            .set_secret(NAME, "openai", SECRET)
            .unwrap_err()
            .to_string();
        assert_eq!(why, "The Secret Service did not save the key.");
    }

    #[test]
    fn for_a_name_tool_does_not_save_under_nothing_is_started() {
        let stand = Stand::new();
        for (service, account) in [
            (NAME, "made-up-provider"),
            (NAME, "-x"),
            (NAME, "--label"),
            (NAME, "egress:a b"),
            ("-x", "openai"),
        ] {
            let store = &stand.service;
            assert!(store.set_secret(service, account, SECRET).is_err());
            assert_eq!(store.get_secret(service, account).unwrap(), None);
            assert!(store.delete_secret(service, account).is_ok());
        }
        assert!(!stand.dir.path().join("calls").exists(), "it was run");

        stand
            .service
            .set_secret(NAME, "egress:github", SECRET)
            .unwrap();
        assert!(stand.got("args").ends_with("account\negress:github\n"));
    }

    #[test]
    fn the_macos_program_gets_only_names_tool_saves_under() {
        let stand = Stand::new();
        let store = stand.mac(Duration::from_secs(30));
        for (service, account) in [(NAME, "made-up-provider"), (NAME, "-x"), ("-x", "openai")] {
            assert!(store.set_secret(service, account, SECRET).is_err());
            assert_eq!(store.get_secret(service, account).unwrap(), None);
            assert!(store.delete_secret(service, account).is_ok());
        }
        assert!(!stand.dir.path().join("calls").exists(), "it was run");

        store.set_secret(NAME, "egress:github", SECRET).unwrap();
        assert_eq!(stand.got("args"), "-i\n");
        assert_eq!(
            stand.got("stdin"),
            format_macos_security_stdin_add(NAME, "egress:github", SECRET).unwrap()
        );
        stand.says("out", SECRET);
        let read = store.get_secret(NAME, "openai").unwrap();
        assert_eq!(read.as_deref(), Some(SECRET));
        assert_eq!(
            stand.got("args"),
            "find-generic-password\n-s\nharness-byok\n-a\nopenai\n-w\n"
        );
        store.delete_secret(NAME, "openai").unwrap();
        assert_eq!(
            stand.got("args"),
            "delete-generic-password\n-s\nharness-byok\n-a\nopenai\n"
        );
    }

    #[test]
    fn a_removal_the_macos_program_did_not_do_is_an_error() {
        let stand = Stand::new();
        let store = stand.mac(Duration::from_secs(30));
        let ends_with = |code: &str| {
            stand.says("delete-generic-password.code", code);
            store
                .delete_secret(NAME, "openai")
                .map_err(|e| e.to_string())
        };
        assert_eq!(ends_with("0"), Ok(()));
        // There was no such item.
        assert_eq!(ends_with("44"), Ok(()));
        let refused = Err("The macOS keychain did not remove the key.".to_string());
        assert_eq!(ends_with("1"), refused);
        let not_there = MacosKeychain {
            program: "/made-up/not-there",
            limit: Duration::from_secs(30),
        };
        assert!(not_there.delete_secret(NAME, "openai").is_err());

        // The vault says so where the key can still be read.
        stand.says("find-generic-password.out", SECRET);
        let vault = crate::providers::SecretVault::with_backend(std::sync::Arc::new(store));
        let why = vault.remove_key("openai").unwrap_err().to_string();
        assert_eq!(why, crate::providers::KEY_NOT_REMOVED);
        vault.remove_key("made-up-provider").unwrap();
    }

    /// A program that stays, as with a password dialog left open. Without a
    /// limit on each call these would wait the 60 seconds it stays.
    #[test]
    fn every_call_to_the_macos_program_ends_at_its_limit() {
        let stand = Stand::new();
        stand.says("sleep", "");
        stand.says("out", SECRET);
        let store = stand.mac(Duration::from_secs(5));
        let start = Instant::now();

        let save = store.set_secret(NAME, "openai", SECRET).unwrap_err();
        assert!(save.is::<SaveNotAnswered>(), "{save}");
        assert!(!save.to_string().contains(SECRET));
        assert!(stand.child_is_gone());

        // Not "no key", although the program said one before it stayed.
        let read = store.get_secret(NAME, "openai").unwrap_err().to_string();
        assert_eq!(read, "The macOS keychain could not be read.");
        assert!(stand.child_is_gone());

        let removal = store.delete_secret(NAME, "openai").unwrap_err().to_string();
        assert_eq!(removal, "The macOS keychain did not remove the key.");
        assert!(stand.child_is_gone());
        assert!(
            start.elapsed() < Duration::from_secs(50),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn a_removal_that_took_too_long_is_said_to_be_done_only_where_a_read_shows_it() {
        let stand = Stand::new();
        stand.says("delete-generic-password.sleep", "");
        let store = std::sync::Arc::new(stand.mac(Duration::from_secs(5)));
        let vault = crate::providers::SecretVault::with_backend(store);

        stand.says("find-generic-password.out", SECRET);
        let why = vault.remove_key("openai").unwrap_err().to_string();
        assert_eq!(why, crate::providers::KEY_NOT_REMOVED);

        std::fs::remove_file(stand.dir.path().join("find-generic-password.out")).unwrap();
        stand.says("find-generic-password.code", "44");
        vault.remove_key("openai").unwrap();
    }

    /// The program would keep the first 8192 bytes and report success.
    #[test]
    fn a_key_too_long_for_the_program_is_not_given_to_it() {
        let stand = Stand::new();
        let longest = "k".repeat(8192);
        stand.service.set_secret(NAME, "openai", &longest).unwrap();
        assert_eq!(stand.got("stdin"), longest);

        std::fs::remove_file(stand.dir.path().join("args")).unwrap();
        let why = stand
            .service
            .set_secret(NAME, "openai", &"k".repeat(8193))
            .unwrap_err()
            .to_string();
        assert_eq!(why, "The Secret Service cannot keep a key this long.");
        assert!(!stand.dir.path().join("args").exists(), "it was run");
    }

    #[test]
    fn a_read_tells_a_key_from_none_and_from_a_failure() {
        let stand = Stand::new();
        stand.says("out", SECRET);
        assert_eq!(
            stand.service.get_secret(NAME, "openai").unwrap().as_deref(),
            Some(SECRET)
        );
        std::fs::remove_file(stand.dir.path().join("out")).unwrap();
        stand.says("code", "1");
        assert_eq!(stand.service.get_secret(NAME, "openai").unwrap(), None);
        stand.says("err", "secret-tool: made-up words");
        let why = stand
            .service
            .get_secret(NAME, "openai")
            .unwrap_err()
            .to_string();
        assert_eq!(why, "The Secret Service could not be read.");
    }

    /// What a removal says, and which calls it made.
    fn removal(stand: &Stand) -> (Result<(), String>, String) {
        let _ = std::fs::remove_file(stand.dir.path().join("calls"));
        let said = stand.service.delete_secret(NAME, "openai");
        (said.map_err(|why| why.to_string()), stand.got("calls"))
    }

    const NOT_REMOVED: &str = "The Secret Service did not remove the key.";

    #[test]
    fn a_key_that_is_there_is_cleared() {
        let stand = Stand::new();
        stand.says("lookup.out", SECRET);
        assert_eq!(removal(&stand), (Ok(()), "lookup\nclear\n".to_string()));
        assert_eq!(
            stand.got("args"),
            "clear\nservice\nharness-byok\naccount\nopenai\n"
        );
        assert_eq!(stand.got("stdin"), "");
    }

    #[test]
    fn where_there_is_no_key_nothing_is_cleared() {
        let stand = Stand::new();
        stand.says("lookup.code", "1");
        assert_eq!(removal(&stand), (Ok(()), "lookup\n".to_string()));
    }

    #[test]
    fn a_key_that_clear_did_not_remove_is_an_error() {
        let stand = Stand::new();
        stand.says("lookup.out", SECRET);
        // Without a word too: the key was just read.
        stand.says("clear.code", "1");
        let failed = (Err(NOT_REMOVED.to_string()), "lookup\nclear\n".to_string());
        assert_eq!(removal(&stand), failed);
        stand.says("clear.err", "secret-tool: made-up words");
        assert_eq!(removal(&stand), failed);
    }

    #[test]
    fn a_removal_whose_look_failed_is_an_error_and_clears_nothing() {
        let mut stand = Stand::new();
        stand.says("lookup.code", "1");
        stand.says("lookup.err", "secret-tool: made-up words");
        let failed = (Err(NOT_REMOVED.to_string()), "lookup\n".to_string());
        assert_eq!(removal(&stand), failed);
        // Out of time.
        stand.says("lookup.sleep", "");
        stand.service.limit = Duration::from_secs(2);
        assert_eq!(removal(&stand), failed);
    }

    #[test]
    fn nothing_counts_that_ended_without_taking_the_input() {
        let stand = Stand::new();
        stand.says("deaf", "");
        // More than any pipe holds, so that it cannot be written unread.
        let input = vec![b'k'; 4 * 1024 * 1024];
        let ran = stand
            .service
            .run(&["store"], Some(&input), Duration::from_secs(30));
        assert!(ran.is_none());
    }

    #[test]
    fn every_call_ends_at_its_limit() {
        let mut stand = Stand::new();
        stand.says("sleep", "");
        stand.service.limit = Duration::from_secs(2);
        let start = Instant::now();
        let late = stand
            .service
            .set_secret(NAME, "openai", SECRET)
            .unwrap_err();
        assert!(late.is::<SaveNotAnswered>(), "{late}");
        assert!(stand.child_is_gone());
        assert!(stand.service.get_secret(NAME, "openai").is_err());
        assert!(stand.child_is_gone());
        assert!(stand.service.delete_secret(NAME, "openai").is_err());
        assert!(stand.child_is_gone());
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn the_program_gets_the_path_and_the_session_variables_only() {
        let stand = Stand::new();
        stand.service.delete_secret(NAME, "openai").unwrap();
        let env = stand.got("env");
        // The shell sets these itself; the rest is what it was given.
        let own = ["PWD=", "OLDPWD=", "SHLVL=", "_="];
        let mut given: Vec<&str> = env
            .lines()
            .filter(|line| !own.iter().any(|name| line.starts_with(name)))
            .collect();
        given.sort_unstable();
        assert_eq!(
            given,
            [
                "PATH=/usr/local/bin:/usr/bin:/bin",
                "XDG_RUNTIME_DIR=/run/user/made-up"
            ]
        );
    }
}
