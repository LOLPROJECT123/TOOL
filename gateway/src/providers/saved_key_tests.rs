//! A key saved in Settings is marked in what a model is really sent. Every
//! server here is a stand-in on this computer, and every key is made up.
use super::keychain::{KeychainBackend, MemoryFallbackKeychain, KEYCHAIN_SERVICE_NAME};
use super::known_value_tests::{chat_ok, marked_bodies, msg, request, says_the_value, stand_in, MARK};
use super::replay::ReplayHistory;
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

fn vault() -> SecretVault {
    SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()))
}

async fn send(vault: &SecretVault, req: &GenerationRequest) -> bool {
    let permit = crate::spend::Permit::unmetered_for_test(req);
    generate_completion_with_replay(req, &permit, &ReplayHistory::default(), vault, true, 0.0).await.is_ok()
}

/// A request to a local engine that holds `value` is sent marked.
async fn is_sent_marked(vault: &SecretVault, value: &str) {
    let (base, seen) = stand_in(vec![chat_ok()]).await;
    let req = request("ollama", "m", Some(format!("{base}/v1")), says_the_value(value));
    assert!(send(vault, &req).await, "not sent");
    marked_bodies(&seen, value, 1);
}

#[tokio::test]
async fn a_saved_key_is_marked_also_after_a_change_and_a_removal() {
    let vault = vault();
    let first = ["zzmade-up-", "first-saved-key"].concat();
    let second = ["zzmade-up-", "second-saved-key"].concat();
    vault.set_key("openai_compat", first.clone());
    is_sent_marked(&vault, &first).await;
    vault.set_key("openai_compat", second.clone());
    is_sent_marked(&vault, &second).await;
    is_sent_marked(&vault, &first).await;
    vault.set_key("openai_compat", String::new());
    is_sent_marked(&vault, &first).await;
    is_sent_marked(&vault, &second).await;
}

#[tokio::test]
async fn a_space_at_the_end_does_not_keep_a_key_from_being_marked() {
    let vault = vault();
    let key = ["zzmade-up-", "key-with-a-space"].concat();
    // A line end, as a pasted key may have: no text that says the key has one.
    vault.set_key("openai_compat", format!("{key}\n"));
    is_sent_marked(&vault, &key).await;
}

/// A store that counts how often it is read.
#[derive(Default)]
struct Counting {
    inner: MemoryFallbackKeychain,
    reads: AtomicUsize,
}

impl KeychainBackend for Counting {
    fn label(&self) -> &'static str {
        self.inner.label()
    }
    fn is_persistent(&self) -> bool {
        self.inner.is_persistent()
    }
    fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
        self.inner.set_secret(service, account, secret)
    }
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.get_secret(service, account)
    }
    fn delete_secret(&self, service: &str, account: &str) -> Result<()> {
        self.inner.delete_secret(service, account)
    }
}

/// As after a restart: the key is in the store and nowhere else.
#[tokio::test]
async fn a_stored_key_is_marked_in_the_first_request_that_uses_it() {
    let store = Arc::new(Counting::default());
    let key = ["zzmade-up-", "key-only-in-the-store"].concat();
    store.set_secret(KEYCHAIN_SERVICE_NAME, "openai_compat", &key).unwrap();
    let vault = SecretVault::with_backend(store.clone());
    assert_eq!(store.reads.load(Ordering::SeqCst), 0, "building the vault read the store");
    let (base, seen) = stand_in(vec![chat_ok()]).await;
    let req = request("openai_compat", "m", Some(format!("{base}/v1")), says_the_value(&key));
    assert!(send(&vault, &req).await, "not sent");
    marked_bodies(&seen, &key, 1);
}

#[tokio::test]
async fn a_short_key_and_a_common_word_are_not_marked() {
    let vault = vault();
    let short = ["zq7", "shrt"].concat();
    vault.set_key("openai_compat", short.clone());
    vault.set_key("openrouter", "lm-studio".into());
    let (base, seen) = stand_in(vec![chat_ok()]).await;
    let text = format!("{short} and lm-studio");
    let req = request("ollama", "m", Some(format!("{base}/v1")), vec![msg("user", &text)]);
    assert!(send(&vault, &req).await, "not sent");
    let seen = seen.lock().unwrap();
    assert!(seen.len() == 1 && seen[0].contains(&text) && !seen[0].contains(MARK), "not sent as written");
    assert!(crate::sandbox::why_not_hidden(&short).is_some_and(|why| why.contains("too short")));
    assert!(crate::sandbox::why_not_hidden("LM-Studio").is_some_and(|why| why.contains("common word")));
    assert!(crate::sandbox::why_not_hidden("zq8made4").is_none());
}

#[tokio::test]
async fn local_only_reads_no_key() {
    let store = Arc::new(Counting::default());
    let vault = SecretVault::with_backend(store.clone());
    let mut req = request("claude", "claude-saved-local", None, vec![msg("user", "hello")]);
    req.privacy_class = "local_only".into();
    assert!(!send(&vault, &req).await, "Local Only did not refuse");
    let (base, _seen) = stand_in(vec![chat_ok()]).await;
    let mut req = request("ollama", "m", Some(format!("{base}/v1")), vec![msg("user", "hello")]);
    req.privacy_class = "local_only".into();
    assert!(send(&vault, &req).await, "not sent");
    assert_eq!(store.reads.load(Ordering::SeqCst), 0, "the store was read");
}

#[tokio::test]
async fn the_canary_is_refused_before_a_missing_key_is_told() {
    let vault = vault();
    let (base, seen) = stand_in(Vec::new()).await;
    let text = crate::egress::WORKSPACE_CANARY_TOKEN.to_string();
    let req = request("openai_compat", "m", Some(format!("{base}/v1")), vec![msg("user", &text)]);
    let permit = crate::spend::Permit::unmetered_for_test(&req);
    let error = generate_completion_with_replay(&req, &permit, &ReplayHistory::default(), &vault, true, 0.0)
        .await
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(vault.get_key("openai_compat").is_none(), "there is a key");
    assert!(error.contains("canary"), "the canary was not refused");
    assert!(seen.lock().unwrap().is_empty(), "something was sent");
}

/// The first request after a start was priced before the key was read, so a
/// short key that stands in it makes it longer than what was reserved.
#[tokio::test]
async fn a_short_stored_key_is_refused_once_and_then_sent_marked() {
    let store = Arc::new(MemoryFallbackKeychain::default());
    let key = ["zq8", "made5"].concat();
    store.set_secret(KEYCHAIN_SERVICE_NAME, "openai", &key).unwrap();
    let vault = SecretVault::with_backend(store);
    let (base, seen) = stand_in(vec![chat_ok()]).await;
    set_test_base_url("gpt-saved-first", Some(base));
    let req = request("openai", "gpt-saved-first", None, says_the_value(&key));
    let history = ReplayHistory::default();
    for attempt in 0..2 {
        let bound = input_token_bound(&req, &history);
        let permit = crate::spend::Permit::unmetered_for_test(&req).with_input_bound_for_test(bound);
        let sent = generate_completion_with_replay(&req, &permit, &history, &vault, true, 0.0).await.is_ok();
        assert_eq!(sent, attempt == 1, "attempt {attempt}");
        assert_eq!(seen.lock().unwrap().len(), attempt, "attempt {attempt}");
    }
    marked_bodies(&seen, &key, 1);
}

/// A store that keeps keys for good, and notes whether a key was already
/// marked when it was handed over.
#[derive(Default)]
struct Lasting {
    inner: MemoryFallbackKeychain,
    known_first: AtomicBool,
}

impl KeychainBackend for Lasting {
    fn label(&self) -> &'static str {
        "lasting"
    }
    fn is_persistent(&self) -> bool {
        true
    }
    fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<()> {
        let marked = !crate::sandbox::redact_persisted(secret).contains(secret);
        self.known_first.store(marked, Ordering::SeqCst);
        self.inner.set_secret(service, account, secret)
    }
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>> {
        self.inner.get_secret(service, account)
    }
    fn delete_secret(&self, service: &str, account: &str) -> Result<()> {
        self.inner.delete_secret(service, account)
    }
}

#[test]
fn a_key_is_known_before_it_is_stored_and_the_answer_says_where_it_went() {
    let store = Arc::new(Lasting::default());
    let lasting = SecretVault::with_backend(store.clone());
    assert!(lasting.set_key("openai", ["zzmade-up-", "key-for-the-lasting-store"].concat()), "not kept");
    assert!(store.known_first.load(Ordering::SeqCst), "stored before it was known");
    assert!(!vault().set_key("openai", ["zzmade-up-", "key-for-memory-only"].concat()), "memory is said to last");
}
