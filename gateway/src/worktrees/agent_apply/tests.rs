//! Applying an agent's copy, in a repository of the test's own.

use super::*;
use crate::principal::{self, Cap, IssueAgent};
use std::fs;

struct Env {
    db: Database,
    ws: PathBuf,
    copy: PathBuf,
    task: String,
    // Last: fields are dropped in this order, and Windows cannot delete a
    // folder while the database in it is open.
    dir: tempfile::TempDir,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = crate::sandbox::scrubbed_host_command("git").arg("-C").arg(dir).args(args).output().expect("git installed");
    assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "."]);
    git(dir, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", message]);
}

fn write(root: &Path, path: &str, content: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, content).unwrap();
}

fn read(root: &Path, path: &str) -> Option<String> {
    fs::read_to_string(root.join(path)).ok()
}

/// A project with `shared.txt`, `old.txt` and `two.txt`, changed by `more`
/// before it is committed, and an agent's copy of it.
fn env_with(more: impl FnOnce(&Path)) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("workspace");
    fs::create_dir_all(&ws).unwrap();
    git(&ws, &["init", "-q"]);
    git(&ws, &["config", "user.email", "test@local"]);
    git(&ws, &["config", "user.name", "Test"]);
    git(&ws, &["config", "core.autocrlf", "false"]);
    write(&ws, "shared.txt", "one\ntwo\nthree\n");
    write(&ws, "old.txt", "old\n");
    write(&ws, "two.txt", "2\n");
    // No conversion of line ends, whatever this computer's settings say.
    write(&ws, ".gitattributes", "* -text\n");
    more(&ws);
    commit(&ws, "initial");
    let db = Database::open(&dir.path().join("harness.db")).unwrap();
    let issue = IssueAgent {
        agent_id: "helper".into(),
        session_id: "s1".into(),
        caps: vec![Cap::ToolsCall],
        max_sandbox_mode: None,
        ttl_minutes: None,
        max_calls: None,
        max_depth: None,
    };
    let (agent, _) = principal::issue_agent(&db, &issue).unwrap();
    let row = super::super::agent_lifecycle::fork(&db, &ws, &agent.id, None).map_err(|e| format!("{e:?}")).unwrap();
    Env { db, copy: PathBuf::from(&row.path), task: row.task_id, ws, dir }
}

fn env() -> Env {
    env_with(|_| {})
}

impl Env {
    fn shown(&self) -> Preview {
        preview(&self.db, &self.ws, &self.task).map_err(|e| format!("{e:?}")).unwrap()
    }
    fn apply(&self, hash: &str) -> Outcome {
        apply_and_record(&self.db, &self.ws, &self.task, hash, "owner").map_err(|e| format!("{e:?}")).unwrap()
    }
    /// Show, then apply what was shown.
    fn take(&self) -> Outcome {
        self.apply(&self.shown().hash)
    }
    /// `why`, with the commit the copy started from named after it.
    fn since(&self, why: &str) -> String {
        format!("{why} (the copy started from commit {})", git(&self.ws, &["rev-parse", "HEAD"]))
    }
    /// The three files the project started with, and whether `new.txt` came.
    fn unchanged(&self) {
        assert_eq!(read(&self.ws, "shared.txt").unwrap(), "one\ntwo\nthree\n");
        assert_eq!(read(&self.ws, "old.txt").unwrap(), "old\n");
        assert_eq!(read(&self.ws, "two.txt").unwrap(), "2\n");
        assert!(read(&self.ws, "new/inner.txt").is_none());
        assert!(!self.ws.join("new").exists());
    }
    /// A change of each kind.
    fn work(&self) {
        write(&self.copy, "shared.txt", "one\n2\nthree\n");
        write(&self.copy, "new/inner.txt", "made\n");
        fs::remove_file(self.copy.join("old.txt")).unwrap();
    }
}

/// HEAD, the index, the settings and the hooks folder, byte for byte.
fn git_state(ws: &Path) -> Vec<(String, Vec<u8>)> {
    let git_dir = ws.join(".git");
    let mut all: Vec<PathBuf> = ["HEAD", "index", "config"].iter().map(|n| git_dir.join(n)).collect();
    all.extend(fs::read_dir(git_dir.join("hooks")).unwrap().map(|e| e.unwrap().path()));
    all.sort();
    all.into_iter().map(|p| (p.display().to_string(), fs::read(&p).unwrap())).collect()
}

fn reasons(outcome: Outcome) -> Vec<(String, String)> {
    match outcome {
        Outcome::Refused(no) => no.into_iter().map(|r| (r.path, r.reason)).collect(),
        other => panic!("not refused: {other:?}"),
    }
}

fn refusal(e: &Env, path: &str) -> String {
    let shown = e.shown();
    assert!(!shown.can_apply, "{shown:?}");
    let found = shown.refused.iter().find(|r| r.path == path).unwrap_or_else(|| panic!("{path} not refused: {:?}", shown.refused));
    found.reason.clone()
}

/// A folder that leads elsewhere, without needing a permission on Windows.
fn link_folder(link: &Path, to: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, link).unwrap();
    #[cfg(windows)]
    {
        let out = std::process::Command::new("cmd").args(["/D", "/C", "mklink", "/J"]).arg(link).arg(to).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn changes_of_each_kind_are_shown_and_arrive_and_git_is_untouched() {
    let e = env();
    e.work();
    let copy_index = e.ws.join(".git").join("worktrees").join(&e.task).join("index");
    let (before, index_before) = (git_state(&e.ws), fs::read(&copy_index).unwrap());

    let shown = e.shown();
    assert!(shown.can_apply, "{shown:?}");
    let files: Vec<(&str, Kind)> = shown.files.iter().map(|f| (f.path.as_str(), f.change)).collect();
    assert_eq!(files, [("new/inner.txt", Kind::Added), ("old.txt", Kind::Deleted), ("shared.txt", Kind::Changed)]);
    assert!(shown.diff.contains("+++ b/new/inner.txt\n@@ -0,0 +1,1 @@\n+made\n"), "{}", shown.diff);
    assert!(shown.diff.contains("@@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n"), "{}", shown.diff);
    assert_eq!(fs::read(&copy_index).unwrap(), index_before, "showing wrote the copy's index");
    e.unchanged();

    assert!(matches!(e.apply(&shown.hash), Outcome::Applied(files) if files.len() == 3));
    assert_eq!(read(&e.ws, "shared.txt").unwrap(), "one\n2\nthree\n");
    assert_eq!(read(&e.ws, "new/inner.txt").unwrap(), "made\n");
    assert!(read(&e.ws, "old.txt").is_none());
    assert_eq!(git_state(&e.ws), before);
}

#[test]
fn the_changes_are_those_since_the_copy_was_made() {
    let e = env();
    write(&e.ws, "two.txt", "committed later\n");
    commit(&e.ws, "later");
    write(&e.copy, "shared.txt", "mine\n");
    let shown = e.shown();
    assert_eq!(shown.files.len(), 1, "{shown:?}");
    assert!(matches!(e.apply(&shown.hash), Outcome::Applied(_)));
    assert_eq!(read(&e.ws, "two.txt").unwrap(), "committed later\n");
}

#[test]
fn another_hash_applies_nothing() {
    let e = env();
    e.work();
    let shown = e.shown();
    write(&e.copy, "two.txt", "added after it was shown\n");
    match e.apply(&shown.hash) {
        Outcome::Different(now) => assert_eq!(now.files.len(), 4),
        other => panic!("{other:?}"),
    }
    e.unchanged();
}

#[test]
fn a_file_the_owner_changed_stops_all_of_it() {
    let e = env();
    e.work();
    write(&e.ws, "shared.txt", "the owner's\n");
    let no = reasons(e.take());
    assert_eq!(no, [("shared.txt".to_string(), e.since("you changed it since the copy was made"))]);
    assert_eq!(read(&e.ws, "shared.txt").unwrap(), "the owner's\n");
    assert_eq!(read(&e.ws, "old.txt").unwrap(), "old\n");
    assert!(!e.ws.join("new").exists());
}

#[test]
fn a_new_file_the_owner_already_has_under_another_spelling_is_refused() {
    let e = env();
    write(&e.copy, "New.txt", "agent\n");
    write(&e.ws, "new.txt", "owner\n");
    assert_eq!(reasons(e.take()), [("New.txt".to_string(), SAME_NAME.to_string())]);
    assert_eq!(read(&e.ws, "new.txt").unwrap(), "owner\n");
}

#[test]
fn hooks_and_settings_of_git_are_refused() {
    let e = env_with(|ws| {
        git(ws, &["config", "core.hooksPath", "my-hooks"]);
    });
    e.work();
    write(&e.copy, "my-hooks/pre-commit", "#!/bin/sh\n");
    write(&e.copy, ".husky/pre-commit", "#!/bin/sh\n");
    write(&e.copy, ".gitmodules", "[submodule \"x\"]\n");
    assert_eq!(refusal(&e, "my-hooks/pre-commit"), HOOKS_FOLDER);
    assert_eq!(refusal(&e, ".husky/pre-commit"), HOOKS_FOLDER);
    assert_eq!(refusal(&e, ".gitmodules"), SUBMODULE);
    assert_eq!(reasons(e.take()).len(), 3);
    e.unchanged();
}

#[test]
fn paths_that_are_never_applied() {
    for (path, why) in [
        (".git/config", GIT_FOLDER),
        ("a/.GIT/x", GIT_FOLDER),
        ("git~1/x", GIT_FOLDER),
        ("../x", OUTSIDE),
        ("a//b", OUTSIDE),
        (".harness-worktrees/x", OUTSIDE),
        ("a/con.txt", WINDOWS_NAME),
        ("LPT1", WINDOWS_NAME),
        ("a./b", WINDOWS_NAME),
        ("x:y", WINDOWS_NAME),
        ("a\\b", WINDOWS_NAME),
    ] {
        assert_eq!(path_refusal(path, &[]), Some(why), "{path}");
    }
    assert_eq!(path_refusal("src/hooks/useChat.ts", &[]), None);
    assert_eq!(same_names(["Readme.md", "readme.md", "Src/a", "src/b", "c"].into_iter(), &["readme.md", "src/b", "c"]), ["readme.md", "src/b"]);
}

#[test]
fn a_binary_file_and_a_large_one_are_refused() {
    let e = env();
    e.work();
    fs::write(e.copy.join("image.bin"), [1u8, 0, 2]).unwrap();
    write(&e.copy, "large.txt", &"x".repeat(MAX_FILE_BYTES as usize + 1));
    assert_eq!(refusal(&e, "image.bin"), BINARY);
    assert_eq!(refusal(&e, "large.txt"), TOO_LARGE);
    assert_eq!(reasons(e.take()).len(), 2);
    e.unchanged();
}

#[test]
fn a_new_link_in_the_copy_is_refused() {
    let e = env();
    let outside = e.dir.path().join("outside");
    write(&outside, "secret.txt", "secret\n");
    link_folder(&e.copy.join("away"), &outside);
    let shown = e.shown();
    assert!(!shown.can_apply && !shown.diff.contains("secret"), "{shown:?}");
    assert!(shown.refused.iter().any(|r| r.reason == LINK), "{shown:?}");
}

#[test]
fn a_link_on_the_way_to_a_file_of_the_project_is_refused() {
    let e = env();
    e.work();
    write(&e.copy, "away/added.txt", "agent\n");
    let outside = e.dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    link_folder(&e.ws.join("away"), &outside);
    assert_eq!(reasons(e.take()), [("away/added.txt".to_string(), LINK.to_string())]);
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
    e.unchanged();
}

#[test]
fn something_in_a_submodule_is_refused() {
    let e = env_with(|ws| {
        git(ws, &["-c", "maintenance.auto=false", "commit", "-q", "--allow-empty", "-m", "first"]);
        let head = git(ws, &["rev-parse", "HEAD"]);
        git(ws, &["update-index", "--add", "--cacheinfo", &format!("160000,{head},vendor")]);
        fs::create_dir_all(ws.join("vendor")).unwrap();
    });
    assert!(e.shown().refused.is_empty(), "control: an untouched submodule is no change");
    write(&e.copy, "vendor/added.txt", "agent\n");
    assert_eq!(refusal(&e, "vendor"), SUBMODULE);
}

#[cfg(unix)]
#[test]
fn a_file_that_becomes_executable_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    e.work();
    write(&e.copy, "run.sh", "#!/bin/sh\n");
    for file in ["run.sh", "two.txt"] {
        fs::set_permissions(e.copy.join(file), fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(refusal(&e, "run.sh"), EXECUTABLE);
    assert_eq!(refusal(&e, "two.txt"), EXECUTABLE);
    e.unchanged();
}

#[test]
fn files_git_ignores_are_named_and_left_out() {
    let e = env_with(|ws| write(ws, ".gitignore", "*.log\n"));
    write(&e.copy, "run.log", "noise\n");
    write(&e.copy, "two.txt", "changed\n");
    let shown = e.shown();
    assert_eq!(shown.left_out, ["run.log"]);
    assert!(matches!(e.apply(&shown.hash), Outcome::Applied(_)));
    assert!(read(&e.ws, "run.log").is_none());
}

#[test]
fn a_copy_without_a_recorded_start_is_not_applied() {
    let e = env();
    e.work();
    e.db.with_conn(|c| Ok(c.execute("UPDATE agent_worktrees SET base_commit = NULL", [])?)).unwrap();
    assert!(matches!(preview(&e.db, &e.ws, &e.task), Err(LeaseError::Conflict(_))));
    assert!(matches!(apply(&e.db, &e.ws, &e.task, "x", "owner"), Err(LeaseError::Conflict(_))));
    e.unchanged();
}

/// Run `apply` with these writes of this thread failing.
fn failing(e: &Env, which: &[usize]) -> (String, Vec<Left>) {
    let hash = e.shown().hash;
    FAIL.with(|f| *f.borrow_mut() = (0, which.to_vec()));
    let outcome = e.apply(&hash);
    FAIL.with(|f| *f.borrow_mut() = (0, Vec::new()));
    match outcome {
        Outcome::Failed { path, left, .. } => (path, left),
        other => panic!("{other:?}"),
    }
}

/// Order: `old.txt` is deleted, then `new/inner.txt` and `shared.txt` are
/// written.
#[test]
fn a_write_that_fails_halfway_puts_everything_back() {
    let e = env();
    e.work();
    let (path, left) = failing(&e, &[3]);
    assert_eq!(path, "shared.txt");
    assert!(left.is_empty(), "{left:?}");
    e.unchanged();
}

#[test]
fn what_cannot_be_put_back_is_named() {
    let e = env();
    e.work();
    // The third write fails, and so does the first of the putting back.
    let (_, left) = failing(&e, &[3, 4]);
    assert_eq!(left, [Left { path: "shared.txt".into(), state: "is partly written" }]);
    assert_eq!(read(&e.ws, "old.txt").unwrap(), "old\n");
    assert!(!e.ws.join("new").exists());
}

#[test]
fn the_audit_entry_has_numbers_and_no_content() {
    let e = env();
    e.work();
    assert!(matches!(e.take(), Outcome::Applied(_)));
    let entries: Vec<_> = e.db.list_audit_log().unwrap().into_iter().filter(|a| a["tool_name"] == "worktree_apply").collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["command_or_args"], format!("task={} added=1 changed=1 deleted=1", e.task));
    let text = serde_json::to_string(&entries).unwrap();
    assert!(!text.contains("made\\n") && !text.contains("inner.txt"), "{text}");
    let started: Vec<_> = e.db.list_audit_log().unwrap().into_iter().filter(|a| a["tool_name"] == "worktree_apply_start").collect();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0]["command_or_args"], entries[0]["command_or_args"]);
}

#[test]
fn nothing_is_written_when_the_start_cannot_be_written_down() {
    let e = env();
    e.work();
    let hash = e.shown().hash;
    e.db.with_conn(|c| {
        c.execute_batch(
            "CREATE TRIGGER no_start BEFORE INSERT ON audit_log WHEN NEW.tool_name = 'worktree_apply_start'
             BEGIN SELECT RAISE(ABORT, 'no'); END;",
        )?;
        Ok(())
    })
    .unwrap();
    assert!(matches!(apply(&e.db, &e.ws, &e.task, &hash, "owner"), Err(LeaseError::Internal(_))));
    e.unchanged();
}

/// As after a restart in the middle: some files are already the agent's.
#[test]
fn applying_again_finishes_an_interrupted_apply() {
    let e = env();
    e.work();
    write(&e.ws, "shared.txt", "one\n2\nthree\n");
    fs::remove_file(e.ws.join("old.txt")).unwrap();
    assert!(matches!(e.take(), Outcome::Applied(_)));
    assert_eq!(read(&e.ws, "new/inner.txt").unwrap(), "made\n");
    assert_eq!(read(&e.ws, "shared.txt").unwrap(), "one\n2\nthree\n");
    assert!(read(&e.ws, "old.txt").is_none());
    assert!(matches!(e.take(), Outcome::Applied(_)), "nothing left to do is no refusal");
}

/// What a stopped write leaves: nothing, or the beginning of the new text.
#[test]
fn a_file_left_partly_written_is_named_as_that() {
    let e = env();
    e.work();
    let base = git(&e.ws, &["rev-parse", "HEAD"]);
    for left in ["", "one\n2\n"] {
        write(&e.ws, "shared.txt", left);
        let expected = format!("{PARTLY} Restore it with git from commit {base}, then apply again.");
        assert_eq!(reasons(e.take()), [("shared.txt".to_string(), expected)], "{left:?}");
    }
    write(&e.ws, "shared.txt", "one\ntwo\nthree\n");
    write(&e.ws, "new/inner.txt", "ma");
    let expected = format!("{PARTLY} It was not in commit {base}: delete it, then apply again.");
    assert_eq!(reasons(e.take()), [("new/inner.txt".to_string(), expected)]);
}

/// Gone, or cut short while the old text was put back: the commit is named
/// too, so that the file can be restored.
#[test]
fn a_changed_file_that_is_missing_or_cut_short_is_answered_with_the_commit() {
    let e = env();
    e.work();
    for left in [None, Some("one\ntw")] {
        match left {
            Some(text) => write(&e.ws, "shared.txt", text),
            None => fs::remove_file(e.ws.join("shared.txt")).unwrap(),
        }
        assert_eq!(reasons(e.take()), [("shared.txt".to_string(), e.since(OWNER_CHANGED))], "{left:?}");
    }
}

#[test]
fn an_answer_of_git_larger_than_is_read_is_refused() {
    let e = env();
    e.work();
    OUTPUT.set(Some(10));
    let result = preview(&e.db, &e.ws, &e.task);
    OUTPUT.set(None);
    assert!(matches!(&result, Err(LeaseError::Conflict(why)) if why.contains("larger than TOOL reads")), "{result:?}");
}

#[test]
fn the_start_of_a_copy_is_recorded_as_the_whole_commit_id() {
    let e = env();
    assert_eq!(base_of(&e.db, &e.task).unwrap(), git(&e.ws, &["rev-parse", "HEAD"]));
}

/// Run `run` once, when the file `path` is about to be opened.
fn before_opening(path: &'static str, run: impl FnOnce() + 'static) {
    let mut run = Some(run);
    BEFORE_READ.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_, asked| {
            if asked == path {
                if let Some(run) = run.take() {
                    run()
                }
            }
        }))
    });
}

/// `sub/a.txt` of the copy, its folder swapped for a link to `to` between the
/// look and the opening.
fn swapped_for_a_link(e: &Env, to: PathBuf) -> Preview {
    let (folder, aside) = (e.copy.join("sub"), e.dir.path().join("aside"));
    before_opening("sub/a.txt", move || {
        fs::rename(&folder, &aside).unwrap();
        link_folder(&folder, &to);
    });
    e.shown()
}

#[test]
fn a_link_put_there_before_the_opening_is_not_read() {
    for inside_the_copy in [false, true] {
        let e = env();
        write(&e.copy, "sub/a.txt", "the agent's\n");
        let to = if inside_the_copy { e.copy.join("other") } else { e.dir.path().join("outside") };
        write(&to, "a.txt", "secret\n");
        let shown = swapped_for_a_link(&e, to);
        let found = shown.refused.iter().find(|r| r.path == "sub/a.txt").unwrap_or_else(|| panic!("{shown:?}"));
        assert_eq!(found.reason, LINK, "inside_the_copy={inside_the_copy}");
        assert!(!shown.files.iter().any(|f| f.path == "sub/a.txt"), "{shown:?}");
    }
}

#[test]
fn something_else_put_there_before_the_opening_is_not_read() {
    let e = env();
    write(&e.copy, "two.txt", "changed\n");
    let file = e.copy.join("two.txt");
    before_opening("two.txt", move || {
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
    });
    let shown = e.shown();
    assert!(!shown.can_apply && shown.files.is_empty(), "{shown:?}");
    assert_eq!(shown.refused.len(), 1, "{shown:?}");
}

/// A pipe nothing writes to: waiting for it would never end.
#[cfg(unix)]
#[test]
fn a_pipe_put_there_before_the_opening_is_not_waited_for() {
    let e = env();
    write(&e.copy, "two.txt", "changed\n");
    let file = e.copy.join("two.txt");
    before_opening("two.txt", move || {
        fs::remove_file(&file).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&file).status().unwrap().success());
    });
    let shown = e.shown();
    assert!(!shown.can_apply && shown.files.is_empty(), "{shown:?}");
}

#[test]
fn the_size_is_that_of_the_opened_file() {
    let e = env();
    write(&e.copy, "two.txt", "changed\n");
    let file = e.copy.join("two.txt");
    before_opening("two.txt", move || fs::write(&file, "x".repeat(MAX_FILE_BYTES as usize + 1)).unwrap());
    assert_eq!(refusal(&e, "two.txt"), TOO_LARGE);
}

#[test]
fn git_is_not_waited_for_past_its_limit() {
    let e = env();
    e.work();
    LIMIT.set(Some(Duration::ZERO));
    let result = preview(&e.db, &e.ws, &e.task);
    LIMIT.set(None);
    assert!(matches!(&result, Err(LeaseError::Conflict(why)) if why.contains("took too long")), "{result:?}");

    #[cfg(windows)]
    let (program, args) = ("ping", ["-n", "30", "127.0.0.1"]);
    #[cfg(unix)]
    let (program, args) = ("sleep", ["30"]);
    let mut slow = Command::new(program);
    slow.args(args);
    let asked = Instant::now();
    assert!(run_until(slow, asked + Duration::from_millis(200)).unwrap().is_none());
    assert!(asked.elapsed() < Duration::from_secs(10));
}

#[test]
fn git_is_read_before_the_writers_turn_is_waited_for() {
    let e = env();
    e.work();
    let e = &e;
    let turn = git_guard::turn();
    let answered = std::thread::scope(|scope| {
        let (say, hear) = std::sync::mpsc::channel();
        scope.spawn(move || say.send(matches!(apply(&e.db, &e.ws, &e.task, "another", "owner"), Ok(Outcome::Different(_)))));
        let answered = hear.recv_timeout(Duration::from_secs(60));
        drop(turn);
        answered
    });
    assert_eq!(answered, Ok(true));
}

#[cfg(unix)]
#[test]
fn a_deleted_file_comes_back_with_its_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    e.work();
    fs::set_permissions(e.ws.join("old.txt"), fs::Permissions::from_mode(0o700)).unwrap();
    let (_, left) = failing(&e, &[3]);
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(fs::metadata(e.ws.join("old.txt")).unwrap().permissions().mode() & 0o777, 0o700);
}

#[test]
fn the_path_that_is_written_is_compared_whole() {
    let e = env();
    // `a` leads to `x/a`: the end of the real path is still `a/b.txt`.
    fs::create_dir_all(e.ws.join("x").join("a")).unwrap();
    link_folder(&e.ws.join("a"), &e.ws.join("x").join("a"));
    assert!(named_elsewhere(&e.ws, "a/b.txt"));
    assert!(!named_elsewhere(&e.ws, "x/a/b.txt") && !named_elsewhere(&e.ws, "no/such/file"));
    let turn = git_guard::turn();
    let written = set_file(&turn, &e.ws, "a/b.txt", Some(b"agent\n"), Over::OnlyNew);
    assert_eq!(written, Err((ELSEWHERE.to_string(), false)));
    assert!(!e.ws.join("x").join("a").join("b.txt").exists());
}

/// A hooks folder of the project, asked for by its short name. On a disk that
/// makes no short names there is no second name to ask by.
#[cfg(windows)]
#[test]
fn a_hooks_folder_under_its_short_name_is_not_written() {
    use std::os::windows::process::CommandExt;
    let e = env_with(|ws| {
        git(ws, &["config", "core.hooksPath", "long-hooks-folder"]);
    });
    write(&e.ws, "long-hooks-folder/keep", "");
    let out = std::process::Command::new("cmd")
        .raw_arg(format!("/D /C for %I in (\"{}\") do @echo %~snxI", e.ws.join("long-hooks-folder").display()))
        .output()
        .unwrap();
    let short = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert!(!short.is_empty(), "{out:?}");
    if short.eq_ignore_ascii_case("long-hooks-folder") {
        return;
    }
    let path = format!("{short}/pre-commit");
    write(&e.copy, &path, "#!/bin/sh\n");
    let no = reasons(e.take());
    assert_eq!(no, [(path, ELSEWHERE.to_string())]);
    assert!(!e.ws.join("long-hooks-folder").join("pre-commit").exists());
}

#[test]
fn hooks_folders_of_the_worktree_and_included_settings_are_refused() {
    let e = env_with(|ws| {
        git(ws, &["config", "extensions.worktreeConfig", "true"]);
        git(ws, &["config", "--worktree", "core.hooksPath", "wt-hooks"]);
        write(ws, ".git/more.cfg", "[core]\n\thooksPath = included-hooks\n");
        git(ws, &["config", "include.path", "more.cfg"]);
    });
    write(&e.copy, "wt-hooks/pre-commit", "#!/bin/sh\n");
    write(&e.copy, "included-hooks/pre-commit", "#!/bin/sh\n");
    assert_eq!(refusal(&e, "wt-hooks/pre-commit"), HOOKS_FOLDER);
    assert_eq!(refusal(&e, "included-hooks/pre-commit"), HOOKS_FOLDER);
}

#[test]
fn names_that_hide_or_reorder_text_are_refused_and_shown_written_out() {
    let e = env();
    write(&e.copy, "a\u{202E}txt.sh", "x\n");
    assert_eq!(refusal(&e, "a\\u{202E}txt.sh"), HIDDEN_NAME);
    let shown = e.shown();
    assert!(!shown.diff.contains('\u{202E}'), "{shown:?}");
    for path in ["a\u{200B}b", "a\u{2028}b", "a\tb"] {
        assert_eq!(path_refusal(path, &[]), Some(HIDDEN_NAME), "{path:?}");
    }
    for path in [" a", "~a", "'a'"] {
        assert_eq!(path_refusal(path, &[]), Some(ODD_NAME), "{path:?}");
    }
}

#[test]
fn hidden_characters_and_changes_of_line_ends_are_marked() {
    let e = env();
    write(&e.copy, "shared.txt", "one\r\ntwo\r\nthree\r\n");
    write(&e.copy, "two.txt", "2 \u{202E} 3\n");
    write(&e.copy, "plain.txt", "\tplain\r\n");
    let shown = e.shown();
    let marks: Vec<(&str, bool, bool)> = shown.files.iter().map(|f| (f.path.as_str(), f.hidden_characters, f.only_line_ends)).collect();
    assert_eq!(marks, [("plain.txt", false, false), ("shared.txt", false, true), ("two.txt", true, false)]);
    // The bytes arrive as the copy has them.
    assert!(matches!(e.apply(&shown.hash), Outcome::Applied(_)));
    assert_eq!(read(&e.ws, "shared.txt").unwrap(), "one\r\ntwo\r\nthree\r\n");
}

#[test]
fn other_line_ends_in_the_project_are_said_to_be_just_that() {
    let e = env();
    write(&e.copy, "shared.txt", "mine\n");
    write(&e.ws, "shared.txt", "one\r\ntwo\r\nthree\r\n");
    assert_eq!(reasons(e.take()), [("shared.txt".to_string(), e.since(LINE_ENDS))]);
}

/// The start is read as the starting commit's `.gitattributes` say, not as the
/// copy's now do.
#[test]
fn the_start_is_read_with_the_attributes_of_the_starting_commit() {
    let changed = || {
        let e = env_with(|ws| {
            write(ws, ".gitattributes", "* -text\n*.dat text eol=crlf\n");
            write(ws, "c.dat", "a\r\nb\r\n");
        });
        write(&e.copy, ".gitattributes", "* -text\n*.dat text eol=lf\n");
        write(&e.copy, "c.dat", "a\r\nc\r\n");
        e
    };
    let e = changed();
    assert!(matches!(e.take(), Outcome::Applied(_)));
    assert_eq!(read(&e.ws, "c.dat").unwrap(), "a\r\nc\r\n");

    // The attributes the copy changed cannot be the reason here.
    let e = changed();
    write(&e.ws, "c.dat", "the owner's\r\n");
    assert_eq!(reasons(e.take()), [("c.dat".to_string(), e.since(OWNER_CHANGED))]);

    let e = changed();
    OLDER_GIT.set(true);
    let no = reasons(e.take());
    OLDER_GIT.set(false);
    assert_eq!(no, [("c.dat".to_string(), e.since(OLD_GIT))]);
}

#[test]
fn at_most_200_files_and_4_mib_are_applied_at_once() {
    let e = env();
    for i in 0..MAX_FILES {
        write(&e.copy, &format!("many/{i:03}"), "x\n");
    }
    assert!(e.shown().can_apply);
    write(&e.copy, "many/last", "x\n");
    assert!(refusal(&e, "many/last").starts_with("there are too many"));

    let e = env();
    let size = MAX_FILE_BYTES as usize;
    for i in 0..4 {
        write(&e.copy, &format!("big/{i}"), &"x".repeat(size));
    }
    assert!(e.shown().can_apply);
    write(&e.copy, "big/4", "x");
    assert!(refusal(&e, "big/4").starts_with("there are too many"));
}

#[test]
fn a_repository_inside_the_copy_is_refused() {
    let e = env();
    let inner = e.copy.join("inner");
    write(&inner, "a.txt", "a\n");
    git(&inner, &["init", "-q"]);
    assert_eq!(refusal(&e, "inner/"), SUBMODULE);
}

/// Windows and macOS do not take such a name.
#[cfg(target_os = "linux")]
#[test]
fn a_name_that_is_not_utf8_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let e = env();
    fs::write(e.copy.join(std::ffi::OsStr::from_bytes(b"a\xff")), "x\n").unwrap();
    assert_eq!(refusal(&e, "a\u{FFFD}"), "its name is not readable text");
}

#[test]
fn the_hash_covers_the_names_left_out() {
    let e = env_with(|ws| write(ws, ".gitignore", "*.log\n"));
    write(&e.copy, "two.txt", "changed\n");
    let shown = e.shown();
    write(&e.copy, "run.log", "noise\n");
    assert!(matches!(e.apply(&shown.hash), Outcome::Different(now) if now.diff == shown.diff));
    assert_eq!(read(&e.ws, "two.txt").unwrap(), "2\n");
}
