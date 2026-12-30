use super::*;
use crate::providers::approx_tokens;
use std::collections::HashSet;

fn item(id: &str, kind: ItemKind, pinned: bool, text: &str) -> ContextItem {
    ContextItem {
        id: id.to_string(),
        kind,
        pinned,
        text: text.to_string(),
    }
}

#[test]
fn planner_masks_oldest_tool_outputs_before_pruning_messages() {
    let big_tool = "x".repeat(400);
    let items = vec![
        item("m1", ItemKind::Message, false, "hello world from an early message"),
        item("t1", ItemKind::ToolOutput, false, &big_tool),
        item("t2", ItemKind::ToolOutput, false, &big_tool),
        item("tail", ItemKind::Message, false, "most recent message"),
    ];

    let t1_tokens = approx_tokens(&big_tool).max(0) as usize;
    let total: usize = items.iter().map(|i| approx_tokens(&i.text).max(0) as usize).sum();
    // Target small enough to require masking t1, not requiring pruning m1.
    let target = total.saturating_sub(t1_tokens / 2);

    let report = PrunePlanner::plan(&items, target, 1);
    assert_eq!(report.tokens_before, total);
    assert!(report.tokens_after <= target);
    assert_eq!(report.masked_items.len(), 1);
    assert_eq!(report.masked_items[0].id, "t1");
    assert_eq!(report.masked_items[0].original_bytes, big_tool.len());
    assert!(report.masked_items[0].pointer.starts_with("[masked tool_output id=t1 sha256="));
    assert!(report.masked_items[0].pointer.ends_with(&format!("bytes={}]", big_tool.len())));
    assert!(report.pruned_ids.is_empty());
    assert_eq!(report.preserved_verbatim_ids, vec!["tail"]);
    assert!(!report.still_needs_summary);
}

#[test]
fn planner_sanitizes_tool_output_id_in_pointer() {
    let big_tool = "a".repeat(600);
    let items = vec![
        item("bad]id=x\n [spoof\t\u{202E}\u{200B}", ItemKind::ToolOutput, false, &big_tool),
        item("tail", ItemKind::Message, false, "keep"),
    ];
    let total: usize = items.iter().map(|i| approx_tokens(&i.text).max(0) as usize).sum();
    let report = PrunePlanner::plan(&items, total.saturating_sub(1), 1);
    assert_eq!(report.masked_items.len(), 1);
    assert!(report.masked_items[0].pointer.contains("id=badidxspoof "));

    // Empty after sanitization falls back to "_".
    assert_eq!(sanitize_id("[]=\u{200B}\u{202E} "), "_");
    // Capped at 128 ASCII chars.
    assert_eq!(sanitize_id(&"a".repeat(200)).len(), 128);
}

#[test]
fn planner_preserves_summary_items() {
    let big = "s".repeat(500);
    let items = vec![
        item("sum1", ItemKind::Summary, false, &big),
        item("old_msg", ItemKind::Message, false, "drop me"),
        item("tail", ItemKind::Message, false, "keep"),
    ];

    let report = PrunePlanner::plan(&items, 10, 1);
    assert!(report.masked_items.is_empty());
    assert_eq!(report.pruned_ids, vec!["old_msg"]);
    assert!(report.still_needs_summary);
}

#[test]
fn planner_never_masks_when_pointer_would_not_reduce_tokens() {
    // Just over MASK_MIN_BYTES (160) so pointer (~110 bytes) is still shorter,
    // verify an item at exact boundary MASK_MIN_BYTES is NOT masked in phase 1.
    let at_min = "z".repeat(MASK_MIN_BYTES);
    let items = vec![
        item("t_min", ItemKind::ToolOutput, false, &at_min),
        item("tail", ItemKind::Message, false, "keep"),
    ];
    let report = PrunePlanner::plan(&items, 1, 1);
    // Not masked because len == MASK_MIN_BYTES (requires > MASK_MIN_BYTES).
    assert!(report.masked_items.is_empty());
    assert_eq!(report.pruned_ids, vec!["t_min"]);
}

#[test]
fn planner_skips_masking_when_pointer_is_larger_than_item() {
    // Multibyte UTF-8 text is still > MASK_MIN_BYTES; here check a very long id
    // makes the pointer larger than the item so Phase 1 refuses to mask it.
    let payload = "p".repeat(MASK_MIN_BYTES + 10);
    let long_id = "i".repeat(300);
    let items = vec![
        item(&long_id, ItemKind::ToolOutput, false, &payload),
        item("tail", ItemKind::Message, false, "keep"),
    ];
    let report = PrunePlanner::plan(&items, approx_tokens(&payload) as usize, 1);
    // Phase 1 must not mask because pointer_tokens >= item_tokens.
    assert!(report.masked_items.is_empty());
    // Phase 2 drops it instead to meet budget.
    assert_eq!(report.pruned_ids, vec![long_id]);
}

#[test]
fn planner_preserves_pinned_write_refusal_and_verbatim_tail() {
    let big = "r".repeat(500);
    let items = vec![
        item("pin", ItemKind::ToolOutput, true, &big),
        item("ref", ItemKind::WriteRefusal, false, &big),
        item("old_msg", ItemKind::Message, false, "drop me"),
        item("t1", ItemKind::Message, false, "tail 1"),
        item("t2", ItemKind::ToolOutput, false, &big),
    ];

    let report = PrunePlanner::plan(&items, 10, 2);
    assert!(report.masked_items.is_empty());
    assert_eq!(report.pruned_ids, vec!["old_msg"]);
    assert_eq!(report.preserved_verbatim_ids, vec!["t1", "t2"]);
    assert_eq!(report.preserved_refusal_ids, vec!["ref"]);
    assert!(report.still_needs_summary);
}

#[test]
fn planner_keeps_masked_and_pruned_ids_disjoint_when_still_over_budget() {
    let big = "q".repeat(500);
    let items = vec![
        item("t1", ItemKind::ToolOutput, false, &big),
        item("m1", ItemKind::Message, false, "middle message"),
        item("t2", ItemKind::ToolOutput, false, &big),
        item("tail", ItemKind::Message, false, "tail"),
    ];

    // Target tiny so Phase 1 masks t1 & t2, Phase 2a prunes m1, Phase 2b prunes
    // masked pointers t1 & t2.
    let report = PrunePlanner::plan(&items, 1, 1);
    let masked_set: HashSet<&str> = report.masked_items.iter().map(|m| m.id.as_str()).collect();
    let pruned_set: HashSet<&str> = report.pruned_ids.iter().map(String::as_str).collect();
    assert!(masked_set.is_disjoint(&pruned_set));
    assert!(pruned_set.contains("m1"));
    assert!(pruned_set.contains("t1"));
    assert!(pruned_set.contains("t2"));
    assert_eq!(report.preserved_verbatim_ids, vec!["tail"]);
    assert!(report.still_needs_summary);
}

#[test]
fn write_refusal_memory_deduplicates_redacts_and_truncates() {
    let mut mem = WriteRefusalMemory::new();
    assert!(mem.is_empty());
    let long_detail = format!("line1\nline2\t{}", "é".repeat(MAX_REASON_CHARS + 50));

    let inserted = mem
        .record(" src\\foo\\.\\bar.rs ", "PERMISSION_DENIED", &long_detail, 5)
        .unwrap();
    assert!(inserted);
    assert!(!mem.is_empty());
    assert_eq!(mem.len(), 1);

    let inserted_dup = mem
        .record("SRC/FOO/BAR.RS", "permission_denied", "updated\r\nreason", 9)
        .unwrap();
    assert!(!inserted_dup);
    assert_eq!(mem.len(), 1);

    let rec = &mem.records()[0];
    assert_eq!(rec.normalized_path, "src/foo/bar.rs");
    assert_eq!(rec.occurrences, 2);
    assert_eq!(rec.at_seq, 9);
    assert!(!rec.detail.contains('\n'));
    assert!(!rec.detail.contains('\r'));

    // Verify char-safe truncation on multibyte input.
    let inserted_long = mem
        .record("a/b.rs", "READ_ONLY", &long_detail, 10)
        .unwrap();
    assert!(inserted_long);
    let long_rec = &mem.records()[1];
    assert_eq!(long_rec.detail.chars().count(), MAX_REASON_CHARS);
    assert!(!long_rec.detail.contains('\n'));
    assert!(!long_rec.detail.contains('\t'));

    // Verify secret redaction delegates to sandbox::redact_persisted for detail, path, and reason_code.
    let secret = "sk-test-secret-for-prune-unit-test";
    let expected = crate::sandbox::redact_persisted(&format!("token={secret}"));
    mem.record(
        &format!("c/{secret}/d.rs"),
        &format!("ERR_{secret}"),
        &format!("token={secret}"),
        11,
    )
    .unwrap();
    assert_eq!(mem.records()[2].detail, expected);
    assert_eq!(
        mem.records()[2].normalized_path,
        crate::sandbox::redact_persisted(&format!("c/{secret}/d.rs"))
    );
    assert_eq!(
        mem.records()[2].reason_code,
        crate::sandbox::redact_persisted(&format!("ERR_{secret}"))
    );

    // Deterministic sorted rendering.
    let lines = mem.render_summary_lines();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].contains("a/b.rs"));
    assert!(lines[1].contains("c/"));
    assert!(lines[2].contains("src/foo/bar.rs"));
}

#[test]
fn write_refusal_memory_rejects_invalid_and_enforces_cap() {
    let mut mem = WriteRefusalMemory::new();
    assert!(mem.record("", "DENIED", "x", 1).is_err());
    assert!(mem.record("   ", "DENIED", "x", 1).is_err());
    assert!(mem.record("a/b.rs", "", "x", 1).is_err());
    assert!(mem.record("a/\0b.rs", "DENIED", "x", 1).is_err());
    assert!(mem.record("a/b.rs", "BAD\nCODE", "x", 1).is_err());

    for i in 0..MAX_WRITE_REFUSALS {
        let added = mem
            .record(&format!("dir/file_{i}.rs"), "DENIED", "no write", i as u64)
            .unwrap();
        assert!(added);
    }
    assert_eq!(mem.len(), MAX_WRITE_REFUSALS);

    let err = mem
        .record("dir/overflow.rs", "DENIED", "no write", 999)
        .unwrap_err();
    assert!(err.contains("64"));
    assert_eq!(mem.len(), MAX_WRITE_REFUSALS);

    // Updating an existing entry still succeeds when at capacity.
    let added = mem
        .record("dir/file_0.rs", "DENIED", "still denied", 1000)
        .unwrap();
    assert!(!added);
    assert_eq!(mem.records()[0].occurrences, 2);
}

#[test]
fn file_output_contract_validates_paths_extensions_and_size() {
    let contract = FileOutputContract {
        allowed_extensions: vec![".RS".into(), "md".into()],
        max_bytes: 10,
        require_non_empty: true,
    };

    assert_eq!(check_file_output_contract("src/main.rs", b"fn x(){}", &contract), Ok(()));
    assert_eq!(check_file_output_contract("README.MD", b"hi", &contract), Ok(()));

    assert_eq!(
        check_file_output_contract("", b"x", &contract),
        Err(FileContractViolation::EmptyPath)
    );
    assert_eq!(
        check_file_output_contract("   ", b"x", &contract),
        Err(FileContractViolation::EmptyPath)
    );
    assert!(matches!(
        check_file_output_contract("a\0b.rs", b"x", &contract),
        Err(FileContractViolation::InvalidPath(_))
    ));
    assert!(matches!(
        check_file_output_contract("/etc/passwd.rs", b"x", &contract),
        Err(FileContractViolation::InvalidPath(_))
    ));
    assert!(matches!(
        check_file_output_contract("\\windows\\a.rs", b"x", &contract),
        Err(FileContractViolation::InvalidPath(_))
    ));
    assert!(matches!(
        check_file_output_contract("dir/", b"x", &contract),
        Err(FileContractViolation::InvalidPath(_))
    ));
    assert!(matches!(
        check_file_output_contract("C:foo.rs", b"x", &contract),
        Err(FileContractViolation::InvalidPath(_))
    ));
    assert!(matches!(
        check_file_output_contract("file.rs:ads", b"x", &contract),
        Err(FileContractViolation::InvalidPath(_))
    ));
    assert!(matches!(
        check_file_output_contract("a/../b.rs", b"x", &contract),
        Err(FileContractViolation::InvalidPath(_))
    ));
    // Whitespace, dot, trailing dot, empty segment, and Windows DOS device bypasses.
    for bad in [
        " /etc/cron.d/pwn.rs",
        " \\\\evil\\share\\pwn.rs",
        "dir/ ",
        "src/.",
        "src /main.rs",
        "src./main.rs",
        "a//b.rs",
        "CON.rs",
        "src/NUL.rs",
        "LPT1.md",
    ] {
        assert!(
            matches!(
                check_file_output_contract(bad, b"x", &contract),
                Err(FileContractViolation::InvalidPath(_))
            ),
            "expected InvalidPath for {bad:?}"
        );
    }
    // Empty normalized allowlist entries must not allow extensionless files.
    let bad_allowlist = FileOutputContract {
        allowed_extensions: vec!["".into(), ".".into(), "rs".into()],
        max_bytes: 10,
        require_non_empty: false,
    };
    assert_eq!(
        check_file_output_contract(".gitignore", b"target", &bad_allowlist),
        Err(FileContractViolation::DisallowedExtension {
            extension: String::new()
        })
    );
    assert_eq!(
        check_file_output_contract(".gitignore", b"target", &contract),
        Err(FileContractViolation::DisallowedExtension {
            extension: String::new()
        })
    );
    assert_eq!(
        check_file_output_contract("notes.txt", b"hi", &contract),
        Err(FileContractViolation::DisallowedExtension {
            extension: "txt".to_string()
        })
    );
    assert_eq!(
        check_file_output_contract("src/empty.rs", b"", &contract),
        Err(FileContractViolation::EmptyFile)
    );
    assert_eq!(
        check_file_output_contract("src/big.rs", b"01234567890", &contract),
        Err(FileContractViolation::TooLarge {
            bytes: 11,
            max_bytes: 10
        })
    );

    // Empty allowlist permits any extension (including dotfiles).
    let open = FileOutputContract {
        allowed_extensions: vec![],
        max_bytes: 10,
        require_non_empty: false,
    };
    assert_eq!(check_file_output_contract(".gitignore", b"", &open), Ok(()));
}
