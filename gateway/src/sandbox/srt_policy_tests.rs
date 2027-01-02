use super::srt_policy::{
    evaluate_parity, is_path_allowed_for_srt, ParityBlocker, ParityCheck, SandboxBackend,
    MAX_PATH_BYTES,
};

fn passing_check(backend: SandboxBackend) -> ParityCheck {
    ParityCheck {
        backend,
        underlying_os_confined: true,
        network_isolated: true,
        filesystem_confined: true,
        env_scrubbed: true,
        hooks_blocked: true,
        allow_unconfined_override: false,
    }
}

#[test]
fn native_os_backends_and_confined_srt_bridge_pass() {
    for backend in [
        SandboxBackend::WindowsAppContainer,
        SandboxBackend::LinuxBubblewrap,
        SandboxBackend::MacosSeatbelt,
        SandboxBackend::SrtBridge,
    ] {
        let verdict = evaluate_parity(&passing_check(backend));
        assert!(verdict.parity_ok);
        assert!(verdict.blockers.is_empty());
    }
}

#[test]
fn srt_bridge_without_os_host_is_blocked() {
    let mut check = passing_check(SandboxBackend::SrtBridge);
    check.underlying_os_confined = false;
    let verdict = evaluate_parity(&check);
    assert!(!verdict.parity_ok);
    assert_eq!(verdict.blockers, vec![ParityBlocker::SrtMissingOsHost]);
}

#[test]
fn native_backends_without_os_confinement_are_blocked() {
    for backend in [
        SandboxBackend::WindowsAppContainer,
        SandboxBackend::LinuxBubblewrap,
        SandboxBackend::MacosSeatbelt,
    ] {
        let mut check = passing_check(backend);
        check.underlying_os_confined = false;
        let verdict = evaluate_parity(&check);
        assert!(!verdict.parity_ok);
        assert_eq!(verdict.blockers, vec![ParityBlocker::NoOsConfinement]);
    }
}

#[test]
fn unconfined_backend_is_always_blocked() {
    let check = passing_check(SandboxBackend::Unconfined);
    let verdict = evaluate_parity(&check);
    assert!(!verdict.parity_ok);
    assert_eq!(verdict.blockers, vec![ParityBlocker::NoOsConfinement]);
}

#[test]
fn unconfined_override_is_always_refused() {
    for backend in [
        SandboxBackend::WindowsAppContainer,
        SandboxBackend::LinuxBubblewrap,
        SandboxBackend::MacosSeatbelt,
        SandboxBackend::SrtBridge,
    ] {
        let mut check = passing_check(backend);
        check.allow_unconfined_override = true;
        let verdict = evaluate_parity(&check);
        assert!(!verdict.parity_ok);
        assert_eq!(
            verdict.blockers,
            vec![ParityBlocker::UnconfinedOverrideRefused]
        );
    }

    let mut unconfined = passing_check(SandboxBackend::Unconfined);
    unconfined.allow_unconfined_override = true;
    let verdict = evaluate_parity(&unconfined);
    assert!(!verdict.parity_ok);
    assert!(verdict
        .blockers
        .contains(&ParityBlocker::UnconfinedOverrideRefused));
    assert!(verdict.blockers.contains(&ParityBlocker::NoOsConfinement));
}

#[test]
fn each_missing_control_blocks_parity() {
    let mut c = passing_check(SandboxBackend::LinuxBubblewrap);
    c.network_isolated = false;
    let v = evaluate_parity(&c);
    assert!(!v.parity_ok);
    assert_eq!(v.blockers, vec![ParityBlocker::NetworkNotIsolated]);

    let mut c = passing_check(SandboxBackend::LinuxBubblewrap);
    c.filesystem_confined = false;
    let v = evaluate_parity(&c);
    assert!(!v.parity_ok);
    assert_eq!(v.blockers, vec![ParityBlocker::FilesystemNotConfined]);

    let mut c = passing_check(SandboxBackend::LinuxBubblewrap);
    c.env_scrubbed = false;
    let v = evaluate_parity(&c);
    assert!(!v.parity_ok);
    assert_eq!(v.blockers, vec![ParityBlocker::EnvNotScrubbed]);

    let mut c = passing_check(SandboxBackend::LinuxBubblewrap);
    c.hooks_blocked = false;
    let v = evaluate_parity(&c);
    assert!(!v.parity_ok);
    assert_eq!(v.blockers, vec![ParityBlocker::HooksNotBlocked]);
}

#[test]
fn srt_path_allows_normal_relative_paths() {
    assert!(is_path_allowed_for_srt("src/main.rs"));
    assert!(is_path_allowed_for_srt("README.md"));
    assert!(is_path_allowed_for_srt("a/b/c.txt"));
    assert!(is_path_allowed_for_srt("docs/console.md"));
    assert!(is_path_allowed_for_srt("src/config.rs"));
}

#[test]
fn srt_path_blocks_unsafe_paths() {
    for bad in [
        "",
        "   ",
        " src/main.rs",
        "src/main.rs ",
        "/src/main.rs",
        "\\src\\main.rs",
        "src/",
        "src\\",
        "src//main.rs",
        "./src/main.rs",
        ".",
        "..",
        ".. ",
        "...",
        "src/../main.rs",
        "src/.. /main.rs",
        "C:\\foo",
        "a.txt:$DATA",
        ".git",
        ".git/config",
        ".git.",
        "src/.GIT/HEAD",
        "GIT~1",
        "src/git~1/config",
        "CON",
        "CON.rs",
        "src/prn.txt",
        "aux",
        "nul.log",
        "CONIN$",
        "CONOUT$.txt",
        "COM1",
        "com9.rs",
        "LPT1",
        "lpt9.dat",
        "src/ma\nin.rs",
        "src/ma\tin.rs",
        "src/ma\0in.rs",
        "src/ma\u{200b}in.rs",
        "src/ma\u{202e}in.rs",
        "src/\u{feff}.git",
        "\\\\server\\share",
        "//server/share",
        "\\??\\C:\\Windows",
        "~",
        "~/.ssh/id_rsa",
        "\"../secret\"",
        "\".git\"",
        "'/etc/passwd'",
        "src/foo<bar>.rs",
        "src/foo|bar.rs",
        "src/*.rs",
        "src/?.rs",
        "src/foo.",
        "src/foo ",
        "src/dir /a",
        "src/ dir/a",
        "CLOCK$",
        "clock$.txt",
        "COM0",
        "com0.rs",
        "LPT0",
        "lpt0.dat",
        "COM\u{00B9}",
        "com\u{00B2}.txt",
        "COM\u{00B3}",
        "LPT\u{00B9}",
        "lpt\u{00B2}.log",
        "LPT\u{00B3}",
        "src/\u{E0001}main.rs",
        "src/ma\u{2028}in.rs",
        "src/ma\u{2029}in.rs",
        "src/ma\u{00A0}in.rs",
        "src/ma\u{3000}in.rs",
    ] {
        assert!(!is_path_allowed_for_srt(bad), "expected blocked: {bad:?}");
    }

    let at_limit = "a".repeat(MAX_PATH_BYTES);
    assert!(is_path_allowed_for_srt(&at_limit));
    let over_limit = "a".repeat(MAX_PATH_BYTES + 1);
    assert!(!is_path_allowed_for_srt(&over_limit));
}

#[test]
fn srt_path_escape_matrix_matches_or_exceeds_resolve_confined_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path();

    let hostile_vectors: &[&str] = &[
        // traversal
        "../etc/passwd",
        "a/../../b",
        "src/../main.rs",
        "..",
        "...",
        // absolute / UNC / NT prefix
        "/etc/passwd",
        "\\Windows\\System32",
        "\\\\server\\share",
        "//server/share",
        "\\??\\C:\\Windows",
        // drive / ADS
        "C:\\foo",
        "note.txt:stream",
        "a.txt:$DATA",
        // Win32 reserved DOS device stems
        "CON",
        "NUL.txt",
        "COM\u{00B9}",
        "LPT1.log",
        "CLOCK$",
        "CONIN$",
        "CONOUT$.txt",
        // hidden Unicode
        "a\u{200B}b",
        "\u{202E}txt",
        "src/\u{feff}.git",
        // control characters
        "a\0b",
        "src/ma\nin.rs",
        "src/ma\tin.rs",
        // git metadata
        ".git",
        ".git/config",
        "sub/.GIT/hooks/pre-commit",
        "GIT~1",
        "src/git~1/config",
        // trailing dot / space
        "dir./file",
        "file ",
        "src/foo.",
        // wildcard / quotes
        "a*b",
        "src/?.rs",
        "\"../secret\"",
        "'/etc/passwd'",
        // home expansion
        "~",
        "~/.ssh/id_rsa",
    ];

    let mut stricter_rejections = Vec::new();
    for path in hostile_vectors {
        let srt_allowed = is_path_allowed_for_srt(path);
        let confined = super::resolve_confined_path(ws, path);

        // Every hostile vector in the escape matrix must be rejected by srt_policy.
        assert!(
            !srt_allowed,
            "is_path_allowed_for_srt unexpectedly allowed hostile vector {path:?} (resolve_confined_path: {confined:?})"
        );

        // If resolve_confined_path rejects a path, srt_policy must also reject it.
        if confined.is_err() {
            assert!(!srt_allowed, "parity breach for {path:?}");
        } else {
            // Intentionally stricter srt_policy rejection (e.g. syntactic guards on
            // relative names like reserved DOS stems, wildcards, hidden Unicode,
            // trailing dot/space, or `.git` segments that resolve_confined_path
            // leaves to higher-level guards).
            stricter_rejections.push(*path);
        }
    }

    // Benign relative paths must be accepted by both guards.
    for benign in ["src/main.rs", "docs/README.md", "web/src/App.tsx"] {
        assert!(is_path_allowed_for_srt(benign), "srt rejected benign {benign:?}");
        assert!(
            super::resolve_confined_path(ws, benign).is_ok(),
            "resolve_confined_path rejected benign {benign:?}"
        );
    }

    // Keep track of intentionally stricter rejections without failing the test.
    let _ = stricter_rejections;
}
