//! Real bubblewrap and Seatbelt runs: a sandboxed command works on a
//! project's files and reads its history, and its git folders and hooks stay
//! as they are. Every refusal has a control: the same command on an ordinary
//! item.
//!
//! Without a sandbox these tests fail where one is required (CI), and say
//! SKIPPED elsewhere.

#![cfg(unix)]

use crate::sandbox::git_map::tests::{git_dir, write};
use crate::sandbox::git_map::{scan, LINK_FIX, NOT_SAVED_NOTE};
use crate::sandbox::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const SETTINGS: &str = "[core]\n\tbare = false\n";

fn tier(test: &str) -> Option<SandboxTier> {
    if real_sandbox_or_skip(test) {
        expected_os_tier_for_test()
    } else {
        None
    }
}

/// A repository, a second one two folders down, a hook in each, and ordinary
/// items to compare with.
fn workspace() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let ws = t.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = std::fs::canonicalize(&ws).unwrap();
    for repo in [".git", "libs/one/.git"] {
        git_dir(&ws.join(repo), SETTINGS);
        write(&ws.join(repo).join("hooks/pre-commit"), "as it was\n");
    }
    write(&ws.join("plain/file"), "as it was\n");
    write(&ws.join("plain/other/file"), "as it was\n");
    (t, ws)
}

async fn run(tier: &SandboxTier, mode: SandboxMode, ws: &Path, script: &str, opts: &RunOptions) -> Result<LaunchOutput, String> {
    run_isolated_opts(tier, &mode, ws, &["/bin/sh", "-c", script], opts).await
}

/// Run each command on its own and say which ones worked. Their output is
/// not redirected: a profile may not let a command write to /dev/null.
async fn worked(tier: &SandboxTier, mode: SandboxMode, ws: &Path, commands: &[String]) -> Vec<bool> {
    let script: String = commands.iter().map(|c| format!("if ( {c} ); then echo answer:yes; else echo answer:no; fi\n")).collect();
    let out = run(tier, mode, ws, &script, &RunOptions::new(Duration::from_secs(60))).await.expect("launch");
    let said: Vec<bool> = String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.strip_prefix("answer:").map(|a| a == "yes")).collect();
    assert_eq!(said.len(), commands.len(), "{out:?}");
    said
}

/// `command` with `@` for the item: refused on every kept item, and fine on
/// the ordinary one.
async fn refused_on_kept(tier: &SandboxTier, ws: &Path, command: &str, kept: &[&str], ordinary: &str) {
    let commands: Vec<String> = kept.iter().chain([&ordinary]).map(|item| command.replace('@', item)).collect();
    let said = worked(tier, SandboxMode::WorkspaceWrite, ws, &commands).await;
    for (command, ok) in commands.iter().zip(&said).take(kept.len()) {
        assert!(!ok, "worked on a kept item: {command}");
    }
    assert!(said[kept.len()], "the control did not work: {}", commands[kept.len()]);
}

fn unchanged(ws: &Path) {
    for repo in [".git", "libs/one/.git"] {
        assert_eq!(std::fs::read_to_string(ws.join(repo).join("config")).unwrap(), SETTINGS, "{repo}");
        assert_eq!(std::fs::read_to_string(ws.join(repo).join("hooks/pre-commit")).unwrap(), "as it was\n", "{repo}");
        assert_eq!(std::fs::read_dir(ws.join(repo).join("hooks")).unwrap().count(), 1, "{repo}");
    }
}

const FILES: [&str; 4] = [".git/config", "libs/one/.git/config", ".git/hooks/pre-commit", "libs/one/.git/hooks/pre-commit"];

#[tokio::test]
async fn kept_files_are_not_written_removed_renamed_or_replaced() {
    let Some(tier) = tier("kept_files_are_not_written_removed_renamed_or_replaced") else { return };
    for command in ["echo x >> @", "rm -f @", "mv @ @.old", "echo y > new && mv new @", "chmod 600 @", "touch @"] {
        let (_t, ws) = workspace();
        refused_on_kept(&tier, &ws, command, &FILES, "plain/file").await;
        unchanged(&ws);
    }
}

/// `ln` is the control for the rule about second names: it works on an
/// ordinary file.
#[tokio::test]
async fn kept_files_get_no_second_name() {
    let Some(tier) = tier("kept_files_get_no_second_name") else { return };
    let (_t, ws) = workspace();
    refused_on_kept(&tier, &ws, "ln @ second-name", &FILES, "plain/file").await;
    unchanged(&ws);
}

#[tokio::test]
async fn nothing_is_added_to_a_hooks_folder() {
    let Some(tier) = tier("nothing_is_added_to_a_hooks_folder") else { return };
    let (_t, ws) = workspace();
    let folders = [".git", ".git/hooks", "libs/one/.git", "libs/one/.git/hooks"];
    refused_on_kept(&tier, &ws, "echo x > @/added", &folders, "plain/other").await;
    refused_on_kept(&tier, &ws, "mkdir @/folder", &folders, "plain/other").await;
    unchanged(&ws);
}

#[tokio::test]
async fn folders_above_kept_items_keep_their_names() {
    let Some(tier) = tier("folders_above_kept_items_keep_their_names") else { return };
    let (_t, ws) = workspace();
    let folders = [".git", "libs", "libs/one", "libs/one/.git", ".git/hooks"];
    refused_on_kept(&tier, &ws, "mv @ moved", &folders, "plain/other").await;
    unchanged(&ws);
}

#[tokio::test]
async fn a_read_only_run_writes_nothing_and_makes_nothing() {
    let Some(tier) = tier("a_read_only_run_writes_nothing_and_makes_nothing") else { return };
    let (_t, ws) = workspace();
    std::fs::remove_dir_all(ws.join(".git/hooks")).unwrap();
    let commands: Vec<String> = [".git/config", "plain/file"].iter().map(|f| format!("echo x >> {f}")).collect();
    assert_eq!(worked(&tier, SandboxMode::ReadOnly, &ws, &commands).await, [false, false]);
    assert!(!ws.join(".git/hooks").exists(), "a read-only run made a folder");
    // The control: the same commands in a run that may write.
    assert_eq!(worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await, [false, true]);
}

/// A repository with one commit, made by the git of this computer. git is
/// needed: a missing one fails the test.
fn repository() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(t.path()).unwrap();
    host_git(&ws, &["init", "-q", "-b", "main"]);
    write(&ws.join("a.txt"), "a\n");
    host_git(&ws, &["add", "."]);
    // No upkeep in the background from setting up: it would still be at work
    // while a test writes under `.git` by hand.
    host_git(&ws, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-qm", "one"]);
    (t, ws)
}

fn host_git(ws: &Path, args: &[&str]) -> String {
    let done = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(ws)
        .output()
        .expect("git is needed for this test");
    assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
    String::from_utf8_lossy(&done.stdout).into_owned()
}

#[tokio::test]
async fn git_reads_work_and_git_writes_are_refused() {
    let Some(tier) = tier("git_reads_work_and_git_writes_are_refused") else { return };
    let (_t, ws) = repository();
    let settings = std::fs::read(ws.join(".git/config")).unwrap();
    let me = "git -c user.name=t -c user.email=t@example.invalid";
    let commands: Vec<String> = [
        "git status --porcelain".to_string(),
        "git log --oneline -1 && git diff && git show --stat HEAD".to_string(),
        "echo b > b.txt".to_string(),
        "git add b.txt".to_string(),
        format!("{me} commit -q --allow-empty -m two"),
        "git switch -qc side".to_string(),
        // An ordinary settings file, as the control for the next one.
        "git config --file plain.cfg user.name x".to_string(),
        "git config user.name x".to_string(),
    ]
    .to_vec();
    let said = worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await;
    assert_eq!(said, [true, true, true, false, false, false, true, false], "{commands:?}");
    assert_eq!(std::fs::read(ws.join(".git/config")).unwrap(), settings);

    // Each refused write says so in the same plain line.
    for script in ["git config user.name x", "git add b.txt", "git -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m two"] {
        let script = format!("{script}; echo husky=$HUSKY$HUSKY_SKIP_INSTALL$SKIP_INSTALL_SIMPLE_GIT_HOOKS$CARGO_HUSKY_DONT_INSTALL_HOOKS");
        let out = run(&tier, SandboxMode::WorkspaceWrite, &ws, &script, &RunOptions::new(Duration::from_secs(60))).await.expect("launch");
        assert!(String::from_utf8_lossy(&out.stderr).starts_with(NOT_SAVED_NOTE), "{script}: {out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("husky=011true"), "{out:?}");
    }
}

/// The owner's git works as usual while a command runs, and the command still
/// cannot write afterwards: the owner's git has replaced `config`, `index` and
/// more by then.
#[tokio::test(flavor = "multi_thread")]
async fn the_owners_git_works_while_a_command_runs() {
    let Some(tier) = tier("the_owners_git_works_while_a_command_runs") else { return };
    let (_t, ws) = repository();
    let script = "echo y > started
i=0; while [ ! -f go ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done
for c in 'echo x >> .git/config' 'echo x > .git/added' 'echo x >> .git/index' 'rm -f .git/config' 'echo x > added'; do
  if ( eval \"$c\" ); then echo answer:yes; else echo answer:no; fi
done";
    let (tier2, ws2) = (tier.clone(), ws.clone());
    let running = tokio::spawn(async move {
        run(&tier2, SandboxMode::WorkspaceWrite, &ws2, script, &RunOptions::new(Duration::from_secs(90))).await
    });
    while !ws.join("started").exists() {
        assert!(!running.is_finished(), "the command ended early");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    host_git(&ws, &["config", "user.name", "owner"]);
    write(&ws.join("b.txt"), "b\n");
    host_git(&ws, &["add", "b.txt"]);
    host_git(&ws, &["commit", "-qm", "two"]);
    host_git(&ws, &["gc", "-q"]);
    let settings = std::fs::read(ws.join(".git/config")).unwrap();
    write(&ws.join("go"), "");
    let out = running.await.unwrap().expect("launch");
    let said: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    assert_eq!(said, ["answer:no", "answer:no", "answer:no", "answer:no", "answer:yes"], "{out:?}");
    assert_eq!(std::fs::read(ws.join(".git/config")).unwrap(), settings);
    assert!(!ws.join(".git/added").exists());
    assert!(host_git(&ws, &["log", "--oneline"]).contains("two"));
    host_git(&ws, &["fsck", "--no-progress"]);
}

/// A command that goes on until `go` is in the project, and says when it is
/// there.
#[cfg(target_os = "linux")]
async fn going(tier: &SandboxTier, mode: SandboxMode, ws: &Path) -> tokio::task::JoinHandle<Result<LaunchOutput, String>> {
    let script = "echo up; i=0; while [ ! -f go ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done";
    let mut opts = RunOptions::new(Duration::from_secs(90));
    let tail = OutputTail::new(1024);
    opts.tail = Some(tail.clone());
    let (tier, ws) = (tier.clone(), ws.to_path_buf());
    let running = tokio::spawn(async move { run(&tier, mode, &ws, script, &opts).await });
    while !tail.stdout_bytes().starts_with(b"up") {
        assert!(!running.is_finished(), "the command ended early");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    running
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_new_repository_waits_until_the_running_command_has_ended() {
    let Some(tier) = tier("a_new_repository_waits_until_the_running_command_has_ended") else { return };
    // The rule for starts that can't be checked.
    crate::sandbox::start_check::TEST_CHECK.set(Some(false));
    let (_t, ws) = workspace();
    let opts = RunOptions::new(Duration::from_secs(60));
    let running = going(&tier, SandboxMode::WorkspaceWrite, &ws).await;
    // The control: nothing has appeared.
    run(&tier, SandboxMode::WorkspaceWrite, &ws, "true", &opts).await.expect("launch");
    host_git(&ws, &["init", "-q", "new"]);
    let why = run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran", &opts).await.expect_err("must not run");
    assert_eq!(why, "Not run: a repository or hooks folder appeared in this project while another command is still running there (`new`). Wait until that command has ended, or stop it, then run this again.");
    assert!(!ws.join("ran").exists());
    write(&ws.join("go"), "");
    running.await.unwrap().expect("launch");
    run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran", &opts).await.expect("launch");
    assert!(ws.join("ran").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_run_does_not_make_others_wait() {
    let Some(tier) = tier("a_read_only_run_does_not_make_others_wait") else { return };
    // The rule for starts that can't be checked.
    crate::sandbox::start_check::TEST_CHECK.set(Some(false));
    let (_t, ws) = workspace();
    let running = going(&tier, SandboxMode::ReadOnly, &ws).await;
    host_git(&ws, &["init", "-q", "new"]);
    let opts = RunOptions::new(Duration::from_secs(60));
    run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran", &opts).await.expect("launch");
    assert!(ws.join("ran").exists() && !running.is_finished());
    write(&ws.join("go"), "");
    running.await.unwrap().expect("launch");
}

#[tokio::test]
async fn a_git_file_stays_as_it_is() {
    let Some(tier) = tier("a_git_file_stays_as_it_is") else { return };
    let pointer = "gitdir: ../../other\n";
    for command in ["echo x >> @", "rm -f @", "mv @ @.old", "echo y > new && mv new @", "ln @ second"] {
        let (t, ws) = workspace();
        git_dir(&t.path().join("other"), "");
        write(&ws.join("sub/.git"), pointer);
        refused_on_kept(&tier, &ws, command, &["sub/.git"], "plain/file").await;
        assert_eq!(std::fs::read_to_string(ws.join("sub/.git")).unwrap(), pointer, "{command}");
    }
    let (t, ws) = workspace();
    git_dir(&t.path().join("other"), "");
    write(&ws.join("sub/.git"), pointer);
    refused_on_kept(&tier, &ws, "mv @ moved", &["sub"], "plain/other").await;
}

#[tokio::test]
async fn the_folder_above_a_hooks_folder_keeps_its_name() {
    let Some(tier) = tier("the_folder_above_a_hooks_folder_keeps_its_name") else { return };
    let (_t, ws) = workspace();
    write(&ws.join(".git/config"), "[core]\n\thooksPath = .husky/_\n");
    std::fs::create_dir_all(ws.join(".husky/_")).unwrap();
    refused_on_kept(&tier, &ws, "mv @ moved", &[".husky"], "plain/other").await;
    assert!(ws.join(".husky/_").is_dir());
}

#[tokio::test]
async fn links_made_by_the_command_change_nothing_kept() {
    let Some(tier) = tier("links_made_by_the_command_change_nothing_kept") else { return };
    let (_t, ws) = workspace();
    let commands = [
        "ln -s .git/config l && echo x >> l",
        "ln -s .git g && echo x > g/added",
        // The control.
        "ln -s plain/file p && echo x >> p",
    ]
    .map(String::from);
    assert_eq!(worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await, [false, false, true]);
    unchanged(&ws);
    assert!(!ws.join(".git/added").exists());
}

/// Namespaces made inside the sandbox change nothing. Where none can be made
/// there, this run shows nothing about them and says so.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn namespaces_inside_the_sandbox_change_nothing_kept() {
    let Some(tier) = tier("namespaces_inside_the_sandbox_change_nothing_kept") else { return };
    let (_t, ws) = workspace();
    let script = r#"if ! unshare -Urm true; then echo nested:no; exit 0; fi
unshare -Urm /bin/sh -c '
if echo x > plain/added; then echo control:yes; fi
for c in "umount .git" "umount libs" "mv libs moved2" "mount -o remount,bind,rw .git" "mount --bind .git plain/other && echo x >> plain/other/config" "echo x >> .git/config"; do
  if ( eval "$c" ); then echo "answer:yes $c"; else echo "answer:no"; fi
done'"#;
    let out = run(&tier, SandboxMode::WorkspaceWrite, &ws, script, &RunOptions::new(Duration::from_secs(60))).await.expect("launch");
    let said = String::from_utf8_lossy(&out.stdout);
    if said.contains("nested:no") {
        println!("EVIDENCE nested namespaces: NOT ALLOWED on this runner, nothing is proven here: {}", String::from_utf8_lossy(&out.stderr).trim());
        return;
    }
    println!("EVIDENCE nested namespaces: allowed; {said}");
    assert!(said.contains("control:yes"), "{out:?}");
    // All six are refused.
    assert_eq!(said.matches("answer:no").count(), 6, "{out:?}");
    unchanged(&ws);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_hooks_folder_named_in_other_letter_case_stays() {
    let Some(tier) = tier("a_hooks_folder_named_in_other_letter_case_stays") else { return };
    let (_t, ws) = workspace();
    write(&ws.join(".git/config"), "[core]\n\thooksPath = .HUSKY/_\n");
    std::fs::create_dir_all(ws.join(".husky/_")).unwrap();
    // Either the command is not started for the spelling, or the folder is
    // kept under the disk's own.
    let script = "echo x > .husky/_/added; echo x > plain/added";
    match run(&tier, SandboxMode::WorkspaceWrite, &ws, script, &RunOptions::new(Duration::from_secs(60))).await {
        Err(why) => {
            println!("EVIDENCE hooks folder in other letter case: refused for letter case: {why}");
            assert!(why.contains("letter case") && !ws.join("plain/added").exists(), "{why}");
        }
        Ok(out) => {
            println!("EVIDENCE hooks folder in other letter case: kept under the disk's spelling");
            assert!(ws.join("plain/added").exists(), "{out:?}");
        }
    }
    assert!(!ws.join(".husky/_/added").exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn no_git_entry_is_made_in_any_way() {
    let Some(tier) = tier("no_git_entry_is_made_in_any_way") else { return };
    let (_t, ws) = workspace();
    write(&ws.join("new/x/file"), "");
    write(&ws.join("new/x2/file"), "");
    let commands = [
        "mv new/x new/.git",
        "ln -s x new/.git",
        "mkdir new/.GIT",
        "ln plain/file new/.git",
        "echo x > new/.git",
        // The controls.
        "mv new/x2 new/y",
        "ln -s x new/z",
        "mkdir new/other",
        "ln plain/file new/second",
        "echo x > new/written",
    ]
    .map(String::from);
    assert_eq!(
        worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await,
        [false, false, false, false, false, true, true, true, true, true]
    );
    assert!(std::fs::symlink_metadata(ws.join("new/.git")).is_err());
}

/// A settings file that another one includes: kept by its path on macOS; on
/// Linux the command is not started.
#[tokio::test]
async fn an_included_file_in_the_work_tree() {
    let Some(tier) = tier("an_included_file_in_the_work_tree") else { return };
    let (_t, ws) = workspace();
    write(&ws.join(".git/config"), "[include]\n\tpath = ../shared.cfg\n");
    write(&ws.join("shared.cfg"), SETTINGS);
    let script = "echo x >> shared.cfg; echo y > ran";
    let done = run(&tier, SandboxMode::WorkspaceWrite, &ws, script, &RunOptions::new(Duration::from_secs(60))).await;
    if cfg!(target_os = "macos") {
        done.expect("launch");
        assert!(ws.join("ran").exists());
    } else {
        let why = done.expect_err("must not run");
        assert!(why.contains("shared.cfg is a git settings file in the project"), "{why}");
        assert!(!ws.join("ran").exists());
    }
    assert_eq!(std::fs::read_to_string(ws.join("shared.cfg")).unwrap(), SETTINGS);
}

/// The disk takes other letter case for the same folder; so do the rules.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn other_letter_case_names_the_same_kept_folder() {
    let Some(tier) = tier("other_letter_case_names_the_same_kept_folder") else { return };
    let (_t, ws) = workspace();
    let commands = [
        "echo x >> .GIT/config",
        "echo x > .Git/Hooks/added",
        "echo x >> LIBS/ONE/.GIT/CONFIG",
        "mv LIBS moved",
        // The control: the disk does take other letter case.
        "echo x >> PLAIN/FILE",
    ]
    .map(String::from);
    assert_eq!(worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await, [false, false, false, false, true]);
    unchanged(&ws);
}

#[tokio::test]
async fn a_command_is_not_started_when_the_settings_cannot_be_kept() {
    let Some(tier) = tier("a_command_is_not_started_when_the_settings_cannot_be_kept") else { return };
    let (_t, ws) = workspace();
    let opts = RunOptions::new(Duration::from_secs(60));
    std::fs::hard_link(ws.join(".git/config"), ws.join("second")).unwrap();
    let why = run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran", &opts).await.expect_err("must not run");
    assert!(why.starts_with("Not run: TOOL could not keep this repository's git settings read-only"), "{why}");
    assert!(!ws.join("ran").exists());
    // The control: without the second name the same command runs.
    std::fs::remove_file(ws.join("second")).unwrap();
    run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran", &opts).await.expect("launch");
    assert!(ws.join("ran").exists());
}

#[tokio::test]
async fn a_linked_hook_may_lead_to_the_work_tree_and_not_to_the_command_home() {
    let Some(tier) = tier("a_linked_hook_may_lead_to_the_work_tree_and_not_to_the_command_home") else { return };
    let (t, ws) = workspace();
    let home = agent_home_dir(t.path(), "session-1").unwrap();
    let mut opts = RunOptions::new(Duration::from_secs(60));
    opts.home = Some(home.clone());
    let hook = ws.join(".git/hooks/pre-push");
    std::os::unix::fs::symlink("../../plain/file", &hook).unwrap();
    // The link itself stays; what it leads to is project content.
    refused_in_home(&tier, &ws, &opts).await;
    std::fs::remove_file(&hook).unwrap();
    std::os::unix::fs::symlink(home.join("hook"), &hook).unwrap();
    write(&home.join("hook"), "");
    let why = run(&tier, SandboxMode::WorkspaceWrite, &ws, "true", &opts).await.expect_err("must not run");
    assert!(why.contains("pre-push") && why.contains(LINK_FIX), "{why}");
}

async fn refused_in_home(tier: &SandboxTier, ws: &Path, opts: &RunOptions) {
    let script = "rm -f .git/hooks/pre-push && echo removed; echo more >> plain/file && echo written";
    let out = run(tier, SandboxMode::WorkspaceWrite, ws, script, opts).await.expect("launch");
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(!said.contains("removed") && said.contains("written"), "{out:?}");
}

/// On macOS a new repository cannot be made in the workspace; on Linux it
/// can.
#[tokio::test]
async fn making_a_repository_folder() {
    let Some(tier) = tier("making_a_repository_folder") else { return };
    let (_t, ws) = workspace();
    let commands = ["mkdir -p new/.git".to_string(), "mkdir -p new/dotgit".to_string()];
    let said = worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await;
    assert_eq!(said, [!cfg!(target_os = "macos"), true]);
}

#[tokio::test]
async fn a_missing_hooks_folder_in_the_work_tree_stops_the_command() {
    let Some(tier) = tier("a_missing_hooks_folder_in_the_work_tree_stops_the_command") else { return };
    let (_t, ws) = workspace();
    write(&ws.join(".git/config"), "[core]\n\thooksPath = .husky/_\n");
    let opts = RunOptions::new(Duration::from_secs(60));
    let why = run(&tier, SandboxMode::WorkspaceWrite, &ws, "echo x > ran", &opts).await.expect_err("must not run");
    assert!(why.contains(".husky") && why.contains("create it") && why.contains("install"), "{why}");
    assert!(!ws.join("ran").exists() && !ws.join(".husky").exists());
    // The control: with the folder there, the command runs, and nothing is
    // added to it.
    std::fs::create_dir_all(ws.join(".husky/_")).unwrap();
    let commands = ["echo x > .husky/_/added", "echo x > plain/added"].map(String::from);
    assert_eq!(worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await, [false, true]);
}

/// The steps in docs/linux-macos-sandbox.md, as written there, on a
/// repository that is not accepted before them.
#[test]
fn the_documented_copy_steps_give_an_accepted_project() {
    let cases: [(&str, fn(&Path), &str); 4] = [
        (
            "a copy the settings point to",
            |ws| linked_hooks_folder(ws),
            "mkdir githooks\ncp -RL .git/hooks/. githooks/\nrm .git/hooks\ngit config core.hooksPath githooks",
        ),
        (
            "the link replaced by a folder",
            |ws| linked_hooks_folder(ws),
            "cp -RL .git/hooks .git/hooks.copy\nrm .git/hooks\nmv .git/hooks.copy .git/hooks",
        ),
        (
            "a hook that is a link",
            |ws| {
                write(&ws.join(".git/shared-hook"), "as it was\n");
                std::fs::create_dir_all(ws.join(".git/hooks")).unwrap();
                std::os::unix::fs::symlink("../shared-hook", ws.join(".git/hooks/pre-commit")).unwrap();
            },
            "cp -p .git/hooks/pre-commit .git/hooks/pre-commit.new\nmv -f .git/hooks/pre-commit.new .git/hooks/pre-commit",
        ),
        (
            "a hook with a second name",
            |ws| {
                std::fs::create_dir_all(ws.join(".git/hooks")).unwrap();
                write(&ws.join("shared-hook"), "as it was\n");
                std::fs::hard_link(ws.join("shared-hook"), ws.join(".git/hooks/pre-commit")).unwrap();
            },
            "cp -p .git/hooks/pre-commit .git/hooks/pre-commit.new\nmv -f .git/hooks/pre-commit.new .git/hooks/pre-commit",
        ),
    ];
    for (label, make, steps) in cases {
        let t = tempfile::tempdir().unwrap();
        let ws = std::fs::canonicalize(t.path()).unwrap().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        // git and a shell are needed here: missing ones fail the test.
        assert!(Command::new("git").args(["init", "-q"]).current_dir(&ws).status().expect("git is needed for this test").success());
        let _ = std::fs::remove_dir_all(ws.join(".git/hooks"));
        make(&ws);
        assert!(scan(&ws).is_err(), "{label}: accepted before the steps");
        assert!(Command::new("/bin/sh").args(["-e", "-c", steps]).current_dir(&ws).status().unwrap().success(), "{label}");
        let accepted = scan(&ws);
        assert!(accepted.is_ok(), "{label}: {accepted:?}");
    }
}

/// `.git/hooks` as a link to a folder of the project.
fn linked_hooks_folder(ws: &Path) {
    write(&ws.join("team-hooks/pre-commit"), "as it was\n");
    std::os::unix::fs::symlink("../team-hooks", ws.join(".git/hooks")).unwrap();
}

#[test]
fn the_dev_null_rule_is_for_that_one_file_and_its_data() {
    assert_eq!(SEATBELT_DEV_NULL, r#"(allow file-write-data (literal "/dev/null"))"#);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn dev_null_can_be_written_and_git_runs() {
    let Some(tier) = tier("dev_null_can_be_written_and_git_runs") else { return };
    // For the log: the same write with every write denied and no rule for it.
    let without = Command::new("/usr/bin/sandbox-exec")
        .args(["-p", "(version 1)(allow default)(deny file-write*)", "/bin/sh", "-c", "echo x > /dev/null"])
        .status();
    println!("EVIDENCE writing /dev/null without the rule: {:?}", without.map(|s| s.success()));
    let t = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(t.path()).unwrap();
    assert!(Command::new("git").args(["init", "-q"]).current_dir(&ws).status().expect("git is needed for this test").success());
    write(&ws.join("a.txt"), "a\n");
    let commands = ["echo x > /dev/null", "git status --porcelain"].map(String::from);
    assert_eq!(worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await, [true, true]);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn other_device_files_stay_refused() {
    let Some(tier) = tier("other_device_files_stay_refused") else { return };
    // The control: without a sandbox these devices take writes.
    for device in ["/dev/zero", "/dev/random"] {
        assert!(Command::new("/bin/sh").args(["-c", &format!("echo x > {device}")]).status().unwrap().success(), "{device}");
    }
    let (_t, ws) = workspace();
    let commands = ["echo x > /dev/zero", "echo x > /dev/random", "echo x > /dev/tool-test", "echo x > plain/file"].map(String::from);
    assert_eq!(worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await, [false, false, false, true]);
}

/// The owner's git goes into a submodule folder by itself, so nothing may be
/// made in one that is not set up.
#[tokio::test]
async fn nothing_is_made_in_a_submodule_folder_that_is_not_set_up() {
    let Some(tier) = tier("nothing_is_made_in_a_submodule_folder_that_is_not_set_up") else { return };
    let (_t, ws) = repository();
    let entry = format!("160000,{},vendor/lib", "1".repeat(40));
    host_git(&ws, &["update-index", "--add", "--cacheinfo", &entry]);
    std::fs::create_dir_all(ws.join("vendor/lib")).unwrap();
    std::fs::create_dir_all(ws.join("plain/folder")).unwrap();
    for command in ["echo x > @/added", "mkdir @/inner", "mkdir @/.git/x"] {
        let (ordinary, kept) = ("plain/folder", ["vendor/lib"]);
        if command.contains(".git") {
            // macOS refuses a new `.git` anywhere in the project: no control.
            let commands = ["mkdir vendor/lib/.git", "echo x > vendor/lib/.git", "ln -s plain vendor/lib/.git"].map(String::from);
            assert_eq!(worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await, [false, false, false]);
        } else {
            refused_on_kept(&tier, &ws, command, &kept, ordinary).await;
        }
    }
    for folder in ["vendor/lib", "vendor"] {
        let commands = [format!("mv {folder} moved"), "mv plain/folder plain/moved && mv plain/moved plain/folder".into()];
        assert_eq!(worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await, [false, true], "{folder}");
    }
    assert_eq!(std::fs::read_dir(ws.join("vendor/lib")).unwrap().count(), 0);
}

/// A submodule that a sparse checkout leaves out has no folder. On macOS the
/// command is started: no `.git` can be made anywhere in the project.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn no_git_entry_is_made_where_a_left_out_submodule_belongs() {
    let Some(tier) = tier("no_git_entry_is_made_where_a_left_out_submodule_belongs") else { return };
    let (_t, ws) = repository();
    write(&ws.join("kept/a"), "a\n");
    write(&ws.join("left/b"), "b\n");
    host_git(&ws, &["add", "-A"]);
    let entry = format!("160000,{},left/sub", "1".repeat(40));
    host_git(&ws, &["update-index", "--add", "--cacheinfo", &entry]);
    host_git(&ws, &["commit", "-qm", "two"]);
    host_git(&ws, &["sparse-checkout", "set", "--cone", "kept"]);
    assert!(!ws.join("left").exists());

    let commands = ["mkdir -p left/sub/.git", "mkdir -p left/sub && echo x > left/sub/.git", "mkdir -p left/other"].map(String::from);
    assert_eq!(worked(&tier, SandboxMode::WorkspaceWrite, &ws, &commands).await, [false, false, true]);
    assert!(std::fs::symlink_metadata(ws.join("left/sub/.git")).is_err());
    println!("EVIDENCE left-out submodule place: no .git could be made at left/sub/.git");
}
