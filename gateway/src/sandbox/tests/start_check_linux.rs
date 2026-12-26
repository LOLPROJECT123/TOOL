//! Real bubblewrap runs: before a command starts, TOOL looks in its sandbox for
//! the folders it looked at. A test changes the project between that first look
//! and the start.
//!
//! Without a sandbox these tests fail where one is required (CI), and say
//! SKIPPED elsewhere.

#![cfg(target_os = "linux")]

use crate::sandbox::git_map::tests::{git_dir, write};
use crate::sandbox::start_check::{wanted, NOT_CHECKED, STOPPED, TEST_CHECK, TEST_FOLLOWED, TEST_NEVER_READY, TEST_REMEMBERED, TEST_STOP_IN_LOOK};
use crate::sandbox::*;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

fn tier(test: &str) -> Option<SandboxTier> {
    if real_sandbox_or_skip(test) {
        expected_os_tier_for_test()
    } else {
        None
    }
}

fn differs(shown: &str) -> String {
    format!("Not run: {shown} changed while the command was being started. Nothing was run. Try again.")
}

/// A repository, a second one in `new` and a third two folders down.
fn workspace() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(t.path()).unwrap();
    let ws = base.join("ws");
    for repo in [".git", "new/.git", "libs/one/.git"] {
        git_dir(&ws.join(repo), "[core]\n\tbare = false\n");
    }
    (t, ws)
}

/// What the test does once the folders are looked at, for the next run.
fn then(step: impl FnOnce() + 'static) {
    TEST_REMEMBERED.with_borrow_mut(|next| *next = Some(Box::new(step)));
}

async fn run(tier: &SandboxTier, mode: SandboxMode, ws: &Path, script: &str) -> Result<LaunchOutput, String> {
    TEST_CHECK.set(Some(true));
    run_isolated_opts(tier, &mode, ws, &["/bin/sh", "-c", script], &RunOptions::new(Duration::from_secs(60))).await
}

fn entries(folder: &Path) -> Vec<String> {
    let mut all: Vec<String> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    all.sort();
    all
}

/// The trial start itself, which the other tests take as given.
#[tokio::test]
async fn the_trial_start_is_ready() {
    if tier("the_trial_start_is_ready").is_none() {
        return;
    }
    TEST_CHECK.set(None);
    assert!(wanted().await, "the start of a command cannot be looked at here");
}

#[tokio::test]
async fn a_run_starts_when_nothing_changed() {
    let Some(tier) = tier("a_run_starts_when_nothing_changed") else { return };
    for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
        let (_t, ws) = workspace();
        let looked = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = looked.clone();
        then(move || seen.set(true));
        let out = run(&tier, mode, &ws, "test -d libs/one/.git && echo ok").await.expect("launch");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n", "{out:?}");
        assert!(looked.get(), "the run was not looked at");
    }
}

/// The same with a private git folder, which lies in TOOL's own folder.
#[tokio::test]
async fn a_run_with_a_private_folder_starts_when_nothing_changed() {
    let Some(tier) = tier("a_run_with_a_private_folder_starts_when_nothing_changed") else { return };
    let project = tempfile::tempdir().unwrap();
    let runs = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(project.path()).unwrap();
    let runs = std::fs::canonicalize(runs.path()).unwrap();
    for args in [&["init", "-q", "-b", "main"][..], &["commit", "-qm", "one", "--allow-empty"]] {
        let done = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(&ws)
            .status()
            .expect("git is needed for this test");
        assert!(done.success(), "git {args:?}");
    }
    TEST_GIT_RUNS.with(|r| *r.borrow_mut() = Some(runs.clone()));
    let made = std::rc::Rc::new(std::cell::Cell::new(0));
    let (seen, folder) = (made.clone(), runs.clone());
    then(move || seen.set(entries(&folder).len()));
    let script = "git -c user.name=t -c user.email=t@example.invalid commit -qm two --allow-empty && echo ok";
    let out = run(&tier, SandboxMode::WorkspaceWrite, &ws, script).await.expect("launch");
    assert!(String::from_utf8_lossy(&out.stdout).ends_with("ok\n"), "{out:?}");
    assert_eq!(made.get(), 1, "the run had no private folder, or was not looked at");
}

#[tokio::test]
async fn a_folder_made_again_under_its_name_stops_the_start() {
    let Some(tier) = tier("a_folder_made_again_under_its_name_stops_the_start") else { return };
    let (_t, ws) = workspace();
    let at = ws.clone();
    then(move || {
        std::fs::rename(at.join("new"), at.join("aside")).unwrap();
        git_dir(&at.join("new/.git"), "");
    });
    let why = run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran").await.expect_err("must not run");
    assert_eq!(why, differs("`new`"));
    assert!(!ws.join("ran").exists() && !ws.join("new/ran").exists());
    // The control: with nothing changed the same command runs.
    run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran").await.expect("launch");
    assert!(ws.join("ran").exists());
}

#[tokio::test]
async fn the_project_folder_must_be_the_one_looked_at() {
    let Some(tier) = tier("the_project_folder_must_be_the_one_looked_at") else { return };
    for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
        let t = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(t.path()).unwrap();
        let (inner, beside) = (base.join("outer/inner"), base.join("beside"));
        for folder in [&inner, &beside] {
            git_dir(&folder.join(".git"), "");
        }
        write(&beside.join("there"), "as it was\n");
        let before = entries(&beside);
        let (at, to) = (inner.clone(), beside.clone());
        then(move || {
            std::fs::rename(&at, at.with_file_name("aside")).unwrap();
            symlink(&to, &at).unwrap();
        });
        let why = run(&tier, mode, &inner, "cat there; echo x > ran").await.expect_err("must not run");
        assert_eq!(why, differs("the project folder"));
        assert_eq!(entries(&beside), before);
    }
}

#[tokio::test]
async fn a_folder_that_became_a_link_stops_the_start() {
    let Some(tier) = tier("a_folder_that_became_a_link_stops_the_start") else { return };
    let (t, ws) = workspace();
    let out = std::fs::canonicalize(t.path()).unwrap().join("out");
    git_dir(&out.join(".git"), "");
    let before = entries(&out);
    let (at, to) = (ws.clone(), out.clone());
    then(move || {
        std::fs::rename(at.join("new"), at.join("aside")).unwrap();
        symlink(&to, at.join("new")).unwrap();
    });
    // bubblewrap may end by itself here, so either line will do.
    let why = run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran; echo y > new/ran").await.expect_err("must not run");
    assert!(why.starts_with("Not run: "), "{why}");
    assert!(!ws.join("ran").exists());
    assert_eq!(entries(&out), before);
}

#[tokio::test]
async fn a_new_repository_makes_nobody_wait_when_the_start_is_checked() {
    let Some(tier) = tier("a_new_repository_makes_nobody_wait_when_the_start_is_checked") else { return };
    let (_t, ws) = workspace();
    TEST_CHECK.set(Some(true));
    let mut opts = RunOptions::new(Duration::from_secs(90));
    let tail = OutputTail::new(1024);
    opts.tail = Some(tail.clone());
    let (first_tier, first_ws) = (tier.clone(), ws.clone());
    let running = tokio::spawn(async move {
        let script = "echo up; i=0; while [ ! -f go ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done";
        run_isolated_opts(&first_tier, &SandboxMode::WorkspaceWrite, &first_ws, &["/bin/sh", "-c", script], &opts).await
    });
    while !tail.stdout_bytes().starts_with(b"up") {
        assert!(!running.is_finished(), "the command ended early");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    git_dir(&ws.join("later/.git"), "");
    run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran").await.expect("launch");
    assert!(ws.join("ran").exists() && !running.is_finished());
    write(&ws.join("go"), "");
    running.await.unwrap().expect("launch");
}

/// The look is held back, and the stop comes once it is under way.
#[tokio::test]
async fn a_stop_during_the_look_is_said_as_a_stop() {
    let Some(tier) = tier("a_stop_during_the_look_is_said_as_a_stop") else { return };
    for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
        let (_t, ws) = workspace();
        let opts = RunOptions::new(Duration::from_secs(60));
        TEST_CHECK.set(Some(true));
        TEST_NEVER_READY.set(Some(Duration::from_secs(60)));
        TEST_STOP_IN_LOOK.with_borrow_mut(|stop| *stop = Some(opts.cancel.clone()));
        let why = run_isolated_opts(&tier, &mode, &ws, &["/bin/sh", "-c", "echo x > ran"], &opts).await;
        TEST_NEVER_READY.set(None);
        TEST_STOP_IN_LOOK.with_borrow_mut(|stop| *stop = None);
        assert_eq!(why.expect_err("must not run"), STOPPED);
        assert!(!ws.join("ran").exists());
    }
}

/// A stop that comes as the look ends: a look that gave up and one that said go
/// are both said as a stop. A folder that was found to differ stays that.
#[tokio::test]
async fn a_stop_as_the_look_ends_is_said_as_a_stop() {
    let Some(tier) = tier("a_stop_as_the_look_ends_is_said_as_a_stop") else { return };
    for case in ["gave up", "go", "differs"] {
        let (_t, ws) = workspace();
        let opts = RunOptions::new(Duration::from_secs(60));
        TEST_CHECK.set(Some(true));
        TEST_NEVER_READY.set((case == "gave up").then_some(Duration::from_millis(100)));
        if case == "differs" {
            let at = ws.clone();
            then(move || {
                std::fs::rename(at.join("new"), at.join("aside")).unwrap();
                git_dir(&at.join("new/.git"), "");
            });
        }
        let stop = opts.cancel.clone();
        TEST_FOLLOWED.with_borrow_mut(|next| *next = Some(Box::new(move || stop.store(true, Ordering::SeqCst))));
        let why = run_isolated_opts(&tier, &SandboxMode::WorkspaceWrite, &ws, &["/bin/sh", "-c", "echo x > ran"], &opts).await;
        TEST_NEVER_READY.set(None);
        let expected = if case == "differs" { differs("`new`") } else { STOPPED.to_string() };
        assert_eq!(why.expect_err("must not run"), expected, "{case}");
        assert!(!ws.join("ran").exists(), "{case}");
    }
}

#[tokio::test]
async fn a_start_that_cannot_be_checked_is_refused() {
    let Some(tier) = tier("a_start_that_cannot_be_checked_is_refused") else { return };
    let (_t, ws) = workspace();
    TEST_NEVER_READY.set(Some(Duration::from_millis(100)));
    let why = run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran").await;
    TEST_NEVER_READY.set(None);
    assert_eq!(why.expect_err("must not run"), NOT_CHECKED);
    assert!(!ws.join("ran").exists());
}
