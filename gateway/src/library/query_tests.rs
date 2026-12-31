use super::*;

fn sample_item(kind: &str, rel_path: Option<&str>, title: &str, snippet: &str, bytes: Option<u64>) -> SearchableItem {
    SearchableItem {
        kind: kind.to_string(),
        rel_path: rel_path.map(str::to_string),
        title: title.to_string(),
        subtitle: rel_path.unwrap_or("meta").to_string(),
        snippet: snippet.to_string(),
        bytes,
    }
}

#[test]
fn parses_structured_filters_and_free_terms() {
    let q = parse_library_query("KIND:Files ext:.RS ext:md min_bytes:10 max_bytes:1024 Design Notes").unwrap();
    assert_eq!(q.kind, LibraryKindFilter::Files);
    assert_eq!(q.extensions, vec!["rs", "md"]);
    assert_eq!(q.min_bytes, Some(10));
    assert_eq!(q.max_bytes, Some(1024));
    assert_eq!(q.terms, vec!["design", "notes"]);
}

#[test]
fn parses_empty_query_as_all() {
    let q = parse_library_query("   ").unwrap();
    assert_eq!(q.kind, LibraryKindFilter::All);
    assert!(q.extensions.is_empty());
    assert_eq!(q.min_bytes, None);
    assert_eq!(q.max_bytes, None);
    assert!(q.terms.is_empty());
}

#[test]
fn rejects_unknown_and_conflicting_kind() {
    assert_eq!(
        parse_library_query("kind:audio"),
        Err(QueryError::UnknownKind("audio".into()))
    );
    assert_eq!(
        parse_library_query("kind:files kind:images"),
        Err(QueryError::ConflictingKind)
    );
    // Repeating the same kind is allowed.
    let q = parse_library_query("kind:chats KIND:chats").unwrap();
    assert_eq!(q.kind, LibraryKindFilter::Chats);
}

#[test]
fn rejects_invalid_and_inverted_byte_bounds() {
    assert_eq!(
        parse_library_query("min_bytes:abc"),
        Err(QueryError::InvalidByteBound("min_bytes"))
    );
    assert_eq!(
        parse_library_query("max_bytes:-5"),
        Err(QueryError::InvalidByteBound("max_bytes"))
    );
    assert_eq!(
        parse_library_query("min_bytes:500 max_bytes:100"),
        Err(QueryError::ByteRangeInverted)
    );
    // Tightening duplicate bounds works.
    let q = parse_library_query("min_bytes:10 min_bytes:50 max_bytes:200 max_bytes:100").unwrap();
    assert_eq!(q.min_bytes, Some(50));
    assert_eq!(q.max_bytes, Some(100));
}

#[test]
fn rejects_invalid_and_too_many_extensions() {
    assert_eq!(
        parse_library_query("ext:."),
        Err(QueryError::InvalidExtension(".".into()))
    );
    assert_eq!(
        parse_library_query("ext:rs!"),
        Err(QueryError::InvalidExtension("rs!".into()))
    );
    assert_eq!(
        parse_library_query("ext:abcdefghijklmnopq"),
        Err(QueryError::InvalidExtension("abcdefghijklmnopq".into()))
    );
    let too_many = (0..=MAX_EXT_FILTERS)
        .map(|i| format!("ext:e{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(parse_library_query(&too_many), Err(QueryError::TooManyExtensions));
    // Duplicates do not exceed the cap.
    let deduped = "ext:rs ext:.RS ext:rs ext:md";
    let q = parse_library_query(deduped).unwrap();
    assert_eq!(q.extensions, vec!["rs", "md"]);
}

#[test]
fn rejects_oversized_query_and_too_many_terms() {
    let oversized = "a".repeat(MAX_QUERY_BYTES + 1);
    assert_eq!(parse_library_query(&oversized), Err(QueryError::TooLong));

    let too_many_terms = (0..=MAX_TERMS)
        .map(|i| format!("t{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(parse_library_query(&too_many_terms), Err(QueryError::TooManyTerms));
}

#[test]
fn rejects_control_and_hidden_unicode_characters() {
    assert_eq!(parse_library_query("hello\nworld"), Err(QueryError::InvalidCharacters));
    assert_eq!(parse_library_query("hello\tworld"), Err(QueryError::InvalidCharacters));
    assert_eq!(parse_library_query("hello\0world"), Err(QueryError::InvalidCharacters));
    // Zero-width space U+200B and bidi override U+202E
    assert_eq!(parse_library_query("hello\u{200B}world"), Err(QueryError::InvalidCharacters));
    assert_eq!(parse_library_query("hello\u{202E}world"), Err(QueryError::InvalidCharacters));
}

#[test]
fn excludes_traversal_and_git_paths() {
    assert!(!is_safe_rel_path("../secret.txt"));
    assert!(!is_safe_rel_path("a\\..\\b.txt"));
    assert!(!is_safe_rel_path(".git/config"));
    assert!(!is_safe_rel_path("repo\\.GIT\\HEAD"));
    assert!(!is_safe_rel_path("bad\u{200B}path.rs"));
    assert!(!is_safe_rel_path("bad\npath.rs"));
    assert!(is_safe_rel_path("src/library/query.rs"));

    let q = parse_library_query("config").unwrap();
    let git_item = sample_item("files", Some(".git/config"), "config", "core", Some(100));
    let dotdot_item = sample_item("files", Some("a/../config"), "config", "core", Some(100));
    let ok_item = sample_item("files", Some("app/config.toml"), "config.toml", "core", Some(100));
    assert!(!matches_item(&q, &git_item));
    assert!(!matches_item(&q, &dotdot_item));
    assert!(matches_item(&q, &ok_item));
}

#[test]
fn redacts_secrets_and_prevents_searching_by_secret_token() {
    let secret = "sk-proj-abcdefghijklmnop12345";
    let raw = format!("api notes with key={secret} inside");
    let item = sample_item("files", Some("notes/api.md"), "api.md", &raw, Some(64));

    let q_secret = parse_library_query("sk-proj-abcdef").unwrap();
    assert!(!matches_item(&q_secret, &item));

    let q_safe = parse_library_query("api notes").unwrap();
    assert!(matches_item(&q_safe, &item));

    let cleaned = sanitize_snippet(&raw);
    assert!(!cleaned.contains(secret));
    assert!(cleaned.contains("[REDACTED_SECRET]"));
}

#[test]
fn extension_filter_is_case_insensitive_and_ignores_dotfiles() {
    let q = parse_library_query("ext:RS").unwrap();
    let rs_upper = sample_item("files", Some("src/LIB.RS"), "LIB.RS", "", Some(20));
    let dotfile = sample_item("files", Some(".gitignore"), ".gitignore", "", Some(20));
    let dot_rs = sample_item("files", Some(".rs"), ".rs", "", Some(20));
    let title_fallback = sample_item("images", None, "diagram.Rs", "", Some(20));
    let wrong_ext = sample_item("files", Some("src/lib.ts"), "lib.ts", "", Some(20));

    assert!(matches_item(&q, &rs_upper));
    assert!(!matches_item(&q, &dotfile));
    assert!(!matches_item(&q, &dot_rs));
    assert!(matches_item(&q, &title_fallback));
    assert!(!matches_item(&q, &wrong_ext));
}

#[test]
fn byte_range_requires_bytes_when_filter_present() {
    let q = parse_library_query("min_bytes:10 max_bytes:100").unwrap();
    assert!(!matches_item(&q, &sample_item("chats", None, "chat", "hi", None)));
    assert!(!matches_item(&q, &sample_item("files", Some("a.md"), "a.md", "", Some(9))));
    assert!(matches_item(&q, &sample_item("files", Some("a.md"), "a.md", "", Some(10))));
    assert!(matches_item(&q, &sample_item("files", Some("a.md"), "a.md", "", Some(100))));
    assert!(!matches_item(&q, &sample_item("files", Some("a.md"), "a.md", "", Some(101))));
}

#[test]
fn sanitize_snippet_replaces_controls_strips_hidden_and_truncates_utf8_safely() {
    let raw = format!("line1\r\nline2\t{}\u{200B}\u{202E}ok", "é".repeat(MAX_SNIPPET_CHARS + 20));
    let cleaned = sanitize_snippet(&raw);
    assert_eq!(cleaned.chars().count(), MAX_SNIPPET_CHARS);
    assert!(!cleaned.contains('\r'));
    assert!(!cleaned.contains('\n'));
    assert!(!cleaned.contains('\t'));
    assert!(!cleaned.contains('\u{200B}'));
    assert!(!cleaned.contains('\u{202E}'));
    assert!(cleaned.starts_with("line1  line2 é"));
}

#[test]
fn hidden_split_secret_is_redacted_and_unsearchable() {
    let split = "token=sk-proj-\u{E0001}abcdefghijklmnop12345 end";
    let cleaned = sanitize_snippet(split);
    assert!(!cleaned.contains("abcdefghijklmnop12345"));
    assert!(cleaned.contains("[REDACTED_SECRET]"));

    let item = sample_item("files", Some("notes/tok.md"), "tok.md", split, Some(48));
    let q_secret = parse_library_query("abcdefghijklmnop12345").unwrap();
    assert!(!matches_item(&q_secret, &item));

    let q_oracle = parse_library_query("redacted_secret").unwrap();
    assert!(!matches_item(&q_oracle, &item));
}

#[test]
fn jwt_extension_oracle_and_all_dot_stems_are_rejected() {
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc123def";
    let item = sample_item("chats", None, jwt, "session note", None);
    let q_jwt_ext = parse_library_query("ext:abc123def").unwrap();
    assert!(!matches_item(&q_jwt_ext, &item));

    assert_eq!(extract_extension("..rs"), None);
    let dotdot_rs = sample_item("files", Some("notes/..rs"), "..rs", "", Some(10));
    let q_rs = parse_library_query("ext:rs").unwrap();
    assert!(!matches_item(&q_rs, &dotdot_rs));
}

#[test]
fn is_safe_rel_path_blocks_windows_git_and_sensitive_bypasses() {
    for bad in [
        "",
        "/etc/passwd",
        "C:\\foo",
        "a.txt:$DATA",
        ".git.",
        "GIT~1",
        ".. /a",
        ".env",
        "id_rsa",
        "certs/server.pem",
        "CON.txt",
        "nul",
        " lead.txt",
        "trail.txt ",
        "a/./b.txt",
    ] {
        assert!(!is_safe_rel_path(bad), "expected unsafe path: {bad:?}");
    }
}
