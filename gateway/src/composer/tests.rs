//! Improve prompt: token preservation and local-only tests (#71).

use super::*;

fn round_trip(s: &str) -> Masked {
    let m = mask(s).unwrap();
    assert_eq!(unmask(&m.text, &m).unwrap(), s, "mask/unmask must be lossless");
    m
}

#[test]
fn protected_parts_are_masked() {
    let s = "Ask @alice to run /deploy on https://example.com/x?y=1 with [Repo: tool] and `cargo test`.\n```rust\nfn main() {}\n```\nFile: src/main.rs\nfn a() {}\n\nthanks";
    let m = round_trip(s);
    for part in ["@alice", "/deploy", "https://example.com/x?y=1", "[Repo: tool]", "`cargo test`", "```rust\nfn main() {}\n```", "File: src/main.rs\nfn a() {}"] {
        assert!(m.parts.iter().any(|p| p == part), "{:?} not protected in {:?}", part, m.parts);
        assert!(!m.text.contains(part), "{:?} leaked into the model text", part);
    }
    assert!(m.text.contains("Ask ") && m.text.ends_with("thanks"));
}

#[test]
fn ordinary_text_is_not_masked() {
    let m = round_trip("Compare 3/4 and and/or, email a@b, say hi.");
    assert!(m.parts.is_empty(), "{:?}", m.parts);
    // A trailing full stop is not part of a mention.
    let m = round_trip("Thanks @bob.");
    assert_eq!(m.parts, vec!["@bob".to_string()]);
}

#[test]
fn reply_must_keep_every_token_exactly_once() {
    let m = mask("Fix @alice's bug in `foo()`").unwrap();
    assert_eq!(m.parts.len(), 2);
    let (t0, t1) = (token(0), token(1));
    // Reordered and reworded is fine.
    let ok = unmask(&format!("In {}, please fix the bug {} reported.", t1, t0), &m).unwrap();
    assert_eq!(ok, "In `foo()`, please fix the bug @alice reported.");
    // Missing.
    assert!(unmask(&format!("Fix the bug in {}", t1), &m).unwrap_err().contains("dropped"));
    // Duplicated.
    assert!(unmask(&format!("{} {} {}", t0, t0, t1), &m).unwrap_err().contains("repeated"));
    // Invented.
    assert!(unmask(&format!("{} {} {}", t0, t1, token(2)), &m).unwrap_err().contains("added"));
    assert!(unmask(&format!("{} {} \u{27E6}X\u{27E7}", t0, t1), &m).unwrap_err().contains("added"));
    // Cut off.
    assert!(unmask(&format!("{} \u{27E6}T1", t0), &m).unwrap_err().contains("cut off"));
    assert!(unmask(&format!("{} T1\u{27E7}", t0), &m).unwrap_err().contains("cut off"));
}

#[test]
fn text_with_token_brackets_is_refused() {
    assert!(mask("look: \u{27E6}T0\u{27E7}").is_err());
}

#[test]
fn request_is_always_local_only() {
    let m = mask("hello @x").unwrap();
    let r = build_request("ollama", "qwen3", "http://127.0.0.1:11434", &m, None);
    assert_eq!(r.privacy_class, crate::privacy::LOCAL_ONLY);
    assert_eq!(r.endpoint.as_deref(), Some("http://127.0.0.1:11434"));
    assert_eq!(r.messages.len(), 2, "no context unless asked for");
    assert!(!r.messages.iter().any(|x| x.content.contains("@x")), "protected text never sent");
    let r = build_request("ollama", "qwen3", "http://127.0.0.1:11434", &m, Some("user: hi"));
    assert_eq!(r.messages.len(), 3);
    assert_eq!(r.privacy_class, crate::privacy::LOCAL_ONLY);
}

#[test]
fn improve_slot_must_be_a_local_engine_on_a_local_address() {
    use crate::spend::slots::local_only_target;
    assert!(local_only_target("ollama", Some("http://127.0.0.1:11434")).is_ok());
    assert!(local_only_target("llamacpp", Some("http://192.168.1.20:8080")).is_err(), "another computer");
    assert!(local_only_target("ollama", Some("http://localhost:11434")).is_ok());
    assert!(local_only_target("ollama", None).is_ok(), "default local port");
    assert!(local_only_target("local_builtin", None).is_err(), "the built-in echo stub is not a model");
    for paid in ["claude", "openai", "openrouter", "gemini"] {
        assert!(local_only_target(paid, None).is_err(), "{}", paid);
    }
    assert!(local_only_target("ollama", Some("https://api.example.com")).is_err(), "public host");
    assert!(local_only_target("openai_compat", Some("https://api.example.com/v1")).is_err());
}
