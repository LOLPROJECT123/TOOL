//! TOOL's file tools work on a repository's files; its git settings and
//! hooks are changed from a normal terminal. Every write site is asked the
//! same questions here, and a refused write leaves the folder as it was.

use super::*;
use crate::db::Database;
use crate::sandbox::tests::{approve_for, req_for};
use crate::sandbox::*;
use std::collections::BTreeMap;
use tempfile::{tempdir, TempDir};

struct Env {
    _dir: TempDir,
    ws: PathBuf,
    db: Database,
}

fn env() -> Env {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let db = Database::open(&dir.path().join("h.db")).unwrap();
    Env { _dir: dir, ws, db }
}

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A folder git would accept as a git folder.
fn git_folder(root: &Path, rel: &str) {
    put(root, &format!("{rel}/HEAD"), "ref: refs/heads/main\n");
    put(root, &format!("{rel}/config"), "[core]\n\trepositoryformatversion = 0\n");
    std::fs::create_dir_all(root.join(rel).join("objects")).unwrap();
    std::fs::create_dir_all(root.join(rel).join("refs/heads")).unwrap();
}

fn dir_link(link: &Path, target: &Path) {
    // `cmd` reads `/` as the start of a switch.
    let (link, target): (PathBuf, PathBuf) = (link.components().collect(), target.components().collect());
    #[cfg(windows)]
    {
        let st = std::process::Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(&link).arg(&target).output().unwrap();
        assert!(st.status.success(), "could not create the junction: {}", String::from_utf8_lossy(&st.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// Every entry below `root` with its bytes; links are listed, not followed.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let t = e.file_type().unwrap();
            let bytes = if t.is_file() { Some(std::fs::read(e.path()).unwrap()) } else { None };
            out.insert(e.path(), bytes);
            if t.is_dir() {
                walk(&e.path(), out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, &mut out);
    out
}

impl Env {
    /// The effect of an already approved request: where the file tools write.
    async fn tool(&self, tool: &str, cmd: &str) -> ToolExecResult {
        let req = req_for("s1", tool, SandboxMode::WorkspaceWrite, cmd, None);
        perform_effect(&self.db, &self.ws, &req, active_sandbox_tier(), "WorkspaceWrite", &persisted_command(&req), None, None)
            .await
            .unwrap()
    }

    async fn file_write(&self, path: &str) -> ToolExecResult {
        self.tool("file_write", &format!("{path}\nnew text\n")).await
    }

    async fn file_edit(&self, path: &str) -> ToolExecResult {
        let cmd = serde_json::json!({ "path": path, "old_string": "a", "new_string": "b", "replace_all": true });
        self.tool("file_edit", &cmd.to_string()).await
    }

    fn edit_hashline(&self, path: &str) -> String {
        let ops = vec![crate::durable::CodeModeOp::EditHashline { path: path.into(), edits: vec![] }];
        let batch = crate::durable::execute_code_mode(&self.ws, &ops, crate::harness_engine::PermissionMode::FullAccess);
        batch.results[0].summary.clone()
    }

    fn tts(&self, path: &str) -> String {
        let settings = crate::voice::VoiceSettings {
            enabled: true,
            tts_provider_id: "windows_sapi_offline".into(),
            ..Default::default()
        };
        match crate::voice::dispatch_tts(&settings, &self.ws, None, "hello", path) {
            Ok(_) => "written".into(),
            Err(e) => e.to_string(),
        }
    }

    /// Every write site that takes a path refuses `path`, and nothing under
    /// the workspace (or beside it) changes.
    async fn all_refuse(&self, path: &str) {
        let root = self.ws.parent().unwrap().join("ws");
        let before = snapshot(&root);
        for r in [self.file_write(path).await, self.file_edit(path).await] {
            assert_eq!(r.status, "blocked_confinement", "{path}: {}", r.reason);
            assert_eq!(r.reason, REFUSAL, "{path}");
        }
        let s = self.edit_hashline(path);
        assert!(s.contains(REFUSAL), "{path}: {s}");
        assert_eq!(self.tts(&format!("{path}/out.wav")), REFUSAL, "{path}");
        assert_eq!(snapshot(&root), before, "{path} changed something");
    }

    /// `path` is an ordinary file: written, then edited by both edit tools.
    async fn all_write(&self, path: &str) {
        let r = self.file_write(path).await;
        assert_eq!(r.status, "executed", "{path}: {}", r.reason);
        put(&self.ws, path, "a\n");
        let r = self.file_edit(path).await;
        assert_eq!(r.status, "executed", "{path}: {}", r.reason);
        assert_eq!(std::fs::read_to_string(self.ws.join(path)).unwrap(), "b\n", "{path}");
        let s = self.edit_hashline(path);
        assert!(!s.contains(REFUSAL), "{path}: {s}");
        assert!(resolve_for_write(&self.ws, &format!("{path}.wav")).is_ok(), "{path}");
    }
}

const GIT_NAMES: &[&str] = &[
    ".git",
    ".GIT",
    ".Git",
    ".git.",
    ".git ",
    ".git. . ",
    "git~1",
    "GIT~1",
    "Git~1.",
    ".git::$INDEX_ALLOCATION",
    ".git:stream",
    ".git .:x",
    ".g\u{200c}it",
    "\u{feff}.git",
    ".GI\u{202e}T\u{206f}",
];

const OTHER_NAMES: &[&str] = &[
    ".gitignore",
    ".gitattributes",
    ".gitmodules",
    ".github",
    ".git-blame-ignore-revs",
    "my.git.txt",
    "repo.git",
    "git",
    "git~2",
    "agit~1",
    "x.git",
    ". git",
    "..git",
    "HEAD",
    "config",
];

#[test]
fn names_git_reads_as_its_own_folder_on_every_system() {
    for n in GIT_NAMES {
        assert!(is_git_name(n), "{n:?}");
        assert!(has_git_name(&format!("a/{n}/config")), "{n:?}");
        assert!(has_git_name(&format!("a\\{n}")), "{n:?}");
    }
    for n in OTHER_NAMES {
        assert!(!is_git_name(n), "{n:?}");
    }
}

/// Each half of the check on its own: the request's spelling, and the
/// resolved path.
#[test]
fn the_written_and_the_resolved_path_are_both_checked() {
    let e = env();
    let plain = e.ws.join("a.txt");
    assert!(check_write("a.txt", &plain).is_ok());
    for n in GIT_NAMES {
        assert_eq!(check_write(&format!("\"{n}/config\""), &plain), Err(REFUSAL.to_string()), "{n:?}");
        assert_eq!(check_write("a.txt", &e.ws.join(n).join("config")), Err(REFUSAL.to_string()), "{n:?}");
    }
}

/// The whole way through: an owner's approval does not change the answer.
#[tokio::test]
async fn an_approved_write_is_refused_all_the_same() {
    let e = env();
    git_folder(&e.ws, ".git");
    let before = snapshot(&e.ws);
    let edit = serde_json::json!({ "path": ".git/config", "old_string": "[core]", "new_string": "[x]", "replace_all": false }).to_string();
    for (n, (tool, cmd)) in [("file_write", ".git/hooks/new/hook\ntext\n".to_string()), ("file_edit", edit)].into_iter().enumerate() {
        let code = format!("GG{n}");
        approve_for(&e.db, &e.ws, "s1", tool, SandboxMode::WorkspaceWrite, &cmd, &code);
        let req = req_for("s1", tool, SandboxMode::WorkspaceWrite, &cmd, Some(&code));
        let r = execute_sandboxed_tool(&e.db, &e.ws, &req).await.unwrap();
        assert_eq!((r.status.as_str(), r.reason.as_str()), ("blocked_confinement", REFUSAL), "{tool}");
    }
    assert_eq!(snapshot(&e.ws), before);
    let audits = e.db.list_audit_log().unwrap();
    assert_eq!(audits.iter().filter(|a| a["outcome"] == "blocked_confinement").count(), 2, "{audits:?}");
}

#[tokio::test]
async fn every_spelling_is_refused_at_every_write_site() {
    let e = env();
    git_folder(&e.ws, ".git");
    put(&e.ws, ".git/hooks/pre-commit", "a\n");
    // With a repository there, and where nothing exists yet.
    for n in GIT_NAMES {
        e.all_refuse(&format!("{n}/config")).await;
        e.all_refuse(&format!("new/deeper/{n}/config")).await;
    }
    for p in [".git/hooks/pre-commit", ".git/hooks/new/deeper/hook", ".git/info/exclude", ".git/new-file", ".git"] {
        e.all_refuse(p).await;
    }
    let absolute = e.ws.join(".git").join("config");
    e.all_refuse(&absolute.to_string_lossy()).await;
    assert!(!e.ws.join("new").exists(), "a folder was made on the way");
    // Under an ordinary file the name is what is answered.
    put(&e.ws, "a.txt", "text\n");
    e.all_refuse("a.txt/.git/config").await;

    let audits = e.db.list_audit_log().unwrap();
    assert!(audits.iter().any(|a| a["outcome"] == "blocked_confinement"), "{audits:?}");
    // Reading is as before.
    let read = e.tool("file_read", ".git/config").await;
    assert_eq!(read.status, "executed", "{}", read.reason);
    assert!(read.stdout.contains("repositoryformatversion"));
}

#[tokio::test]
async fn links_to_a_git_folder_are_followed() {
    let e = env();
    git_folder(&e.ws, ".git");
    dir_link(&e.ws.join("alias"), &e.ws.join(".git"));
    for p in ["alias/config", "alias/hooks/new-hook", "alias/new/deeper/file"] {
        e.all_refuse(p).await;
    }
    // Only the resolved name says so: this folder has nothing in it yet.
    std::fs::create_dir_all(e.ws.join("empty/.git")).unwrap();
    dir_link(&e.ws.join("alias2"), &e.ws.join("empty/.git"));
    e.all_refuse("alias2/config").await;
    // Only the written name says so: `.git` leads to an ordinary folder.
    std::fs::create_dir_all(e.ws.join("other/store")).unwrap();
    dir_link(&e.ws.join("other/.git"), &e.ws.join("other/store"));
    e.all_refuse("other/.git/config").await;
}

#[tokio::test]
async fn git_folders_under_other_names_are_recognised() {
    let e = env();
    git_folder(&e.ws, "bare");
    put(&e.ws, "bare/hooks/pre-commit", "a\n");
    for p in ["bare/config", "bare/hooks/pre-commit", "bare/hooks/new/deeper", "bare/HEAD", "bare/config:x"] {
        e.all_refuse(p).await;
    }
    git_folder(&e.ws, "a/b/.git");
    e.all_refuse("a/b/.git/config").await;
    e.all_write("a/b/file.txt").await;

    // A submodule and a linked worktree.
    git_folder(&e.ws, ".git");
    git_folder(&e.ws, ".git/modules/sub");
    put(&e.ws, "sub/.git", "gitdir: ../.git/modules/sub\n");
    put(&e.ws, ".git/worktrees/wt/HEAD", "ref: refs/heads/side\n");
    put(&e.ws, ".git/worktrees/wt/commondir", "../..\n");
    put(&e.ws, "wt/.git", "gitdir: ../.git/worktrees/wt\n");
    dir_link(&e.ws.join("seen"), &e.ws.join(".git/modules/sub"));
    for p in ["sub/.git", "wt/.git", ".git/worktrees/wt/HEAD", ".git/modules/sub/config", "seen/config"] {
        e.all_refuse(p).await;
    }
    e.all_write("sub/file.txt").await;
    e.all_write("wt/file.txt").await;
}

#[tokio::test]
async fn folders_named_by_a_git_file_or_commondir_are_recognised() {
    let e = env();
    // Targets that hold nothing git would recognise by itself.
    put(&e.ws, "p/.git", "gitdir: store\n");
    put(&e.ws, "p/store/commondir", "../../shared\n");
    for p in ["p/store/config", "p/store/new/deeper", "p/.git"] {
        e.all_refuse(p).await;
    }
    put(&e.ws, "q/.git", "gitdir: kept\n");
    e.all_refuse("q/kept/config").await;
    put(&e.ws, "q/kept/commondir", "../common\n");
    e.all_refuse("q/common/config").await;
    e.all_write("q/file.txt").await;
    e.all_write("src/file.txt").await;

    // A folder with HEAD and commondir, seen on its own.
    put(&e.ws, "moved/HEAD", "ref: refs/heads/x\n");
    put(&e.ws, "moved/commondir", "..\n");
    e.all_refuse("moved/config").await;
}

/// When it cannot be decided, nothing is written.
#[tokio::test]
async fn an_undecidable_folder_is_refused() {
    let e = env();
    for (folder, text) in [("big", "x".repeat(MAX_POINTER_BYTES as usize + 1)), ("junk", "hello\n".into()), ("net", "gitdir: //host/share\n".into())] {
        put(&e.ws, &format!("{folder}/.git"), &text);
        e.all_refuse(&format!("{folder}/file.txt")).await;
    }
    std::fs::write(e.ws.join("junk/.git"), [0xff, 0xfe, 0x00]).unwrap();
    e.all_refuse("junk/file.txt").await;
}

#[tokio::test]
async fn ordinary_files_stay_writable() {
    let e = env();
    git_folder(&e.ws, ".git");
    for p in [
        ".gitignore",
        ".gitattributes",
        ".gitmodules",
        ".github/workflows/ci.yml",
        ".git-blame-ignore-revs",
        "my.git.txt",
        "repo.git/readme",
        "new/deeper/file.txt",
        "HEAD",
    ] {
        e.all_write(p).await;
    }
    // A `HEAD` file, or `HEAD` with only one of the two folders.
    put(&e.ws, "notes/HEAD", "a\n");
    e.all_write("notes/file.txt").await;
    put(&e.ws, "half/HEAD", "a\n");
    std::fs::create_dir_all(e.ws.join("half/objects")).unwrap();
    e.all_write("half/file.txt").await;
    let tts = e.tts("sound.txt");
    assert_ne!(tts, REFUSAL);
}

fn change(e: &Env, id: &str) -> crate::workspace_collab::openspec::CreateReq {
    
    crate::workspace_collab::openspec::CreateReq {
        session_id: e.db.create_session("spec", "local_only", "qwen3-4b-local", "local_builtin", "Auto", "Simple", "native").unwrap().id,
        change_id: id.into(),
        title: "Title".into(),
        proposal_md: "Text".into(),
        tasks: vec![],
    }
}

/// OpenSpec writes fixed names under the workspace; the workspace itself can
/// be, or lie in, a git folder.
#[test]
fn openspec_folders_follow_the_same_rule() {
    use crate::workspace_collab::openspec::create_change;
    for inside in ["bare", "repo/.git/sub"] {
        let mut e = env();
        git_folder(&e.ws, "bare");
        std::fs::create_dir_all(e.ws.join("repo/.git/sub")).unwrap();
        let req = change(&e, "one");
        e.ws = e.ws.join(inside);
        let before = snapshot(&e.ws);
        let err = create_change(&e.db, &e.ws, "owner", "owner", &req).unwrap_err();
        assert!(format!("{err:?}").contains(REFUSAL), "{inside}: {err:?}");
        assert_eq!(snapshot(&e.ws), before, "{inside}");
    }
}

#[test]
fn openspec_file_writes_follow_the_same_rule() {
    use crate::workspace_collab::openspec::{create_change, renew_approval};
    let e = env();
    let req = change(&e, "one");
    create_change(&e.db, &e.ws, "owner", "owner", &req).unwrap();
    git_folder(&e.ws, "openspec/changes/one");
    std::fs::write(e.ws.join("openspec/changes/one/proposal.md"), "Other text\n").unwrap();
    let before = snapshot(&e.ws);
    let err = renew_approval(&e.db, &e.ws, "owner", "owner", "one").unwrap_err();
    assert!(format!("{err:?}").contains(REFUSAL), "{err:?}");
    assert_eq!(snapshot(&e.ws), before);
}

/// A file with a second name is not changed in place, wherever the other
/// name is; both names keep their bytes.
#[tokio::test]
async fn a_file_linked_under_two_names_is_not_changed() {
    let e = env();
    git_folder(&e.ws, ".git");
    put(&e.ws, "notes.txt", "a\n");
    std::fs::hard_link(e.ws.join("notes.txt"), e.ws.join("notes-again.txt")).unwrap();
    std::fs::hard_link(e.ws.join(".git/config"), e.ws.join("settings.txt")).unwrap();
    let before = snapshot(&e.ws);
    for path in ["notes.txt", "notes-again.txt", "settings.txt"] {
        for r in [e.file_write(path).await, e.file_edit(path).await] {
            assert_eq!((r.status.as_str(), r.reason.as_str()), ("blocked_confinement", LINKED_REFUSAL), "{path}");
        }
        let s = e.edit_hashline(path);
        assert!(s.contains(LINKED_REFUSAL), "{path}: {s}");
        // Reading is as before.
        let read = e.tool("file_read", path).await;
        assert_eq!(read.status, "executed", "{path}: {}", read.reason);
    }
    assert_eq!(snapshot(&e.ws), before);

    // With one name again, the same file is written.
    std::fs::remove_file(e.ws.join("notes-again.txt")).unwrap();
    e.all_write("notes.txt").await;
}

/// TTS only makes new files, so an existing linked one is left alone.
#[test]
fn speech_output_never_changes_a_linked_file() {
    let e = env();
    put(&e.ws, "a.wav", "a\n");
    std::fs::hard_link(e.ws.join("a.wav"), e.ws.join("b.wav")).unwrap();
    let before = snapshot(&e.ws);
    let said = e.tts("b.wav");
    assert!(said.contains("never overwrites"), "{said}");
    assert_eq!(snapshot(&e.ws), before);
}

/// OpenSpec replaces its files through a new file and a rename, so another
/// name of the old file keeps the old bytes.
#[test]
fn openspec_replaces_a_linked_file_instead_of_changing_it() {
    use crate::workspace_collab::openspec::{create_change, renew_approval};
    let e = env();
    git_folder(&e.ws, ".git");
    let req = change(&e, "one");
    create_change(&e.db, &e.ws, "owner", "owner", &req).unwrap();
    let status = e.ws.join("openspec/changes/one/status.json");
    std::fs::remove_file(&status).unwrap();
    std::fs::hard_link(e.ws.join(".git/config"), &status).unwrap();
    let config = std::fs::read(e.ws.join(".git/config")).unwrap();
    std::fs::write(e.ws.join("openspec/changes/one/proposal.md"), "Other text\n").unwrap();
    renew_approval(&e.db, &e.ws, "owner", "owner", "one").unwrap();
    assert_eq!(std::fs::read(e.ws.join(".git/config")).unwrap(), config);
    assert_ne!(std::fs::read(&status).unwrap(), config);
}

/// A folder is judged as it will be once the file is written, including the
/// folders made on the way.
#[tokio::test]
async fn a_write_that_would_complete_a_git_folder_is_refused() {
    let e = env();
    // `HEAD` and `objects` are there; the write would make `refs`.
    put(&e.ws, "one/HEAD", "a\n");
    std::fs::create_dir_all(e.ws.join("one/objects")).unwrap();
    e.all_refuse("one/refs/heads/main").await;
    // `objects` and `refs` are there; the write would make `HEAD`.
    std::fs::create_dir_all(e.ws.join("two/objects")).unwrap();
    std::fs::create_dir_all(e.ws.join("two/refs")).unwrap();
    for p in ["two/HEAD", "two/head", "two/HEAD::$DATA"] {
        e.all_refuse(p).await;
    }
    e.all_write("two/file.txt").await;
}

#[tokio::test]
async fn a_write_that_would_complete_head_with_commondir_is_refused() {
    let e = env();
    put(&e.ws, "one/HEAD", "a\n");
    e.all_refuse("one/commondir").await;
    put(&e.ws, "two/commondir", "..\n");
    e.all_refuse("two/HEAD").await;
    e.all_write("three/HEAD").await;
    e.all_write("four/commondir").await;
}

/// `objects` and `refs` count whatever kind of entry they are.
#[tokio::test]
async fn a_write_beside_plain_objects_and_refs_entries_is_refused() {
    let e = env();
    // Both are files.
    for name in ["objects", "refs", "config"] {
        put(&e.ws, &format!("files/{name}"), "a\n");
    }
    e.all_refuse("files/HEAD").await;
    // One folder and one file, each way round.
    for (at, folder, file) in [("one", "objects", "refs"), ("two", "refs", "objects")] {
        std::fs::create_dir_all(e.ws.join(at).join(folder)).unwrap();
        put(&e.ws, &format!("{at}/{file}"), "a\n");
        e.all_refuse(&format!("{at}/HEAD")).await;
    }
    // The write that adds the last one, as a plain file.
    put(&e.ws, "last/HEAD", "a\n");
    put(&e.ws, "last/objects", "a\n");
    e.all_refuse("last/refs").await;
}

/// What the guard reads must be a regular file.
#[tokio::test]
async fn a_folder_in_place_of_a_pointer_file_is_refused() {
    let e = env();
    put(&e.ws, "q/.git", "gitdir: store\n");
    std::fs::create_dir_all(e.ws.join("q/store/commondir")).unwrap();
    e.all_refuse("q/file.txt").await;
}

#[cfg(unix)]
#[test]
fn a_named_pipe_in_place_of_a_file_the_guard_reads_is_refused_at_once() {
    fn pipe(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "{:?}", io::Error::last_os_error());
    }
    let e = env();
    put(&e.ws, "a/.git", "gitdir: store\n");
    pipe(&e.ws.join("a/store/commondir"));
    pipe(&e.ws.join("b/.git"));
    pipe(&e.ws.join("c/HEAD"));
    for path in ["a/file.txt", "b/file.txt", "c/file.txt"] {
        let (said, answer) = std::sync::mpsc::channel();
        let ws = e.ws.clone();
        // A thread left waiting must not keep the test waiting.
        std::thread::spawn(move || said.send(resolve_for_write(&ws, path)));
        let got = answer.recv_timeout(std::time::Duration::from_secs(60)).expect(path);
        assert_eq!(got, Err(REFUSAL.to_string()), "{path}");
    }
}

/// The whole path is looked at before any folder is made.
#[test]
fn a_refused_openspec_change_leaves_no_folder_behind() {
    use crate::workspace_collab::openspec::create_change;
    let e = env();
    put(&e.ws, "openspec/changes/HEAD", "a\n");
    put(&e.ws, "openspec/changes/refs", "a\n");
    // This name would be the last entry a git folder needs.
    let req = change(&e, "objects");
    let before = snapshot(&e.ws);
    let err = create_change(&e.db, &e.ws, "owner", "owner", &req).unwrap_err();
    assert!(format!("{err:?}").contains(REFUSAL), "{err:?}");
    assert_eq!(snapshot(&e.ws), before);
}

#[test]
fn openspec_archive_follows_the_same_rule() {
    use crate::workspace_collab::openspec::{archive_change, create_change};
    // The change folder is a git folder; then the archive folder would become one.
    for (id, at) in [("one", "openspec/changes/one"), ("objects", "openspec/archive")] {
        let e = env();
        let req = change(&e, id);
        create_change(&e.db, &e.ws, "owner", "owner", &req).unwrap();
        e.db.with_conn(|c| Ok(c.execute("UPDATE openspec_changes SET state = 'applied'", [])?)).unwrap();
        put(&e.ws, &format!("{at}/HEAD"), "a\n");
        put(&e.ws, &format!("{at}/refs"), "a\n");
        if id == "one" {
            put(&e.ws, &format!("{at}/objects"), "a\n");
        }
        let before = snapshot(&e.ws);
        let err = archive_change(&e.db, &e.ws, "owner", id).unwrap_err();
        assert!(format!("{err:?}").contains(REFUSAL), "{at}: {err:?}");
        assert_eq!(snapshot(&e.ws), before, "{at}");
    }
}
