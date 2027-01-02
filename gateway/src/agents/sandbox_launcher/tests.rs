//! The launcher with the real OS sandbox and small programs every computer
//! has: `sh`, or Windows PowerShell and `cmd.exe`. Where the run manager is
//! used, its gate answers no model call.

use super::*;
use crate::agents::channel::{Call, Cause, Gate, Limits, Refusal, Reply};
use crate::agents::run_manager::{RunGate, RunManager, View};
use crate::agents::runs::NewRun;
use crate::db::Database;
use crate::sandbox::{agent_home_dir, expected_os_tier_for_test, real_sandbox_or_skip};
use tokio::io::AsyncReadExt;

/// A test that does not finish fails instead of hanging.
async fn limited<T>(test: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(150), test)
        .await
        .expect("the test did not finish in time")
}

fn tier(test: &str) -> Option<SandboxTier> {
    if real_sandbox_or_skip(test) {
        expected_os_tier_for_test()
    } else {
        None
    }
}

struct Folders {
    dir: tempfile::TempDir,
    ws: PathBuf,
    home: PathBuf,
}

fn folders() -> Folders {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    // macOS reaches its temporary folders through a link.
    #[cfg(unix)]
    let ws = std::fs::canonicalize(&ws).unwrap();
    let home = agent_home_dir(&data, "launcher-test").unwrap();
    Folders { dir, ws, home }
}

fn system32(program: &str) -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    format!(r"{}\System32\{}", root, program)
}

/// The script for `sh` on Linux and macOS, or for PowerShell on Windows.
fn script(sh: &str, powershell: &str) -> Vec<String> {
    if cfg!(target_os = "windows") {
        let program = system32(r"WindowsPowerShell\v1.0\powershell.exe");
        vec![
            program,
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            powershell.into(),
        ]
    } else {
        vec!["/bin/sh".into(), "-c".into(), sh.into()]
    }
}

fn sleeps() -> Vec<String> {
    script("exec sleep 600", "[Threading.Thread]::Sleep(600000)")
}

fn launcher(tier: SandboxTier, f: &Folders, argv: Vec<String>) -> SandboxLauncher {
    SandboxLauncher {
        tier,
        mode: SandboxMode::WorkspaceWrite,
        workspace: f.ws.clone(),
        home: f.home.clone(),
        argv,
        limit: Duration::from_secs(600),
    }
}

struct NoModel;

impl Gate for NoModel {
    async fn call(&self, _: Call) -> Result<Reply, Refusal> {
        Err(Refusal {
            cause: Cause::Policy,
            reason: "no model in this test".into(),
        })
    }
}

impl RunGate for NoModel {
    fn cost_usd(&self) -> Option<f64> {
        None
    }
}

fn manager(f: &Folders) -> RunManager {
    RunManager::new(Database::open(&f.dir.path().join("data").join("harness.db")).unwrap())
}

fn go(manager: &RunManager, launcher: SandboxLauncher) -> Result<String, String> {
    let new = NewRun {
        adapter: "pi",
        adapter_version: None,
        session_id: "s1",
        principal_id: "p1",
        worktree_id: None,
        provider: "ollama",
        model_id: "model-of-the-test",
        sandbox_mode: "WorkspaceWrite",
        limits: Limits::chosen(Some(2), None, None, None),
        max_usd: 0.0,
    };
    manager.start(
        "owner",
        &new,
        "task-marker-7261".into(),
        launcher,
        Arc::new(NoModel),
    )
}

async fn pause() {
    tokio::time::sleep(Duration::from_millis(20)).await;
}

async fn recorded(manager: &RunManager, id: &str) -> View {
    loop {
        let view = manager.one(id).unwrap().unwrap();
        if view.run.state != "running" {
            return view;
        }
        pause().await;
    }
}

/// Another run is accepted, which is so only once the last one's program is
/// confirmed as ended or was never started. Returns when it is recorded.
async fn next_run_may_start(manager: &RunManager, f: &Folders) {
    let id = loop {
        // Refused before it reaches the sandbox: there is no such program.
        let nothing = launcher(
            SandboxTier::PolicyOnlyFallback,
            f,
            vec!["no-such-program".into()],
        );
        match go(manager, nothing) {
            Ok(id) => break id,
            Err(_) => pause().await,
        }
    };
    assert_eq!(recorded(manager, &id).await.run.state, "never_started");
}

#[test]
fn only_a_signalled_end_of_a_run_with_a_result_is_confirmed() {
    assert_eq!(ending(Some(Some(3)), true), Ending::Exited(Some(3)));
    assert_eq!(ending(Some(None), true), Ending::Exited(None));
    assert_eq!(ending(Some(Some(0)), false), Ending::Unconfirmed);
    assert_eq!(ending(None, true), Ending::Unconfirmed);
    assert_eq!(ending(None, false), Ending::Unconfirmed);
}

#[tokio::test]
async fn a_run_through_the_manager_ends_normally() {
    let Some(tier) = tier("a_run_through_the_manager_ends_normally") else {
        return;
    };
    limited(async {
        let f = folders();
        let manager = manager(&f);
        let says = script(
            "read -r task; echo '{\"type\":\"progress\",\"text\":\"working\"}'; echo '{\"type\":\"finished\",\"ok\":true}'",
            "$null=[Console]::In.ReadLine(); $q=[string][char]34; \
             [Console]::Out.WriteLine('{~type~:~progress~,~text~:~working~}'.Replace('~',$q)); \
             [Console]::Out.WriteLine('{~type~:~finished~,~ok~:true}'.Replace('~',$q))",
        );
        let id = go(&manager, launcher(tier, &f, says)).unwrap();
        let view = recorded(&manager, &id).await;
        assert_eq!((view.run.state.as_str(), view.ended), ("finished", true));
        assert_eq!(view.progress, ["working"]);
        next_run_may_start(&manager, &f).await;
    })
    .await;
}

#[tokio::test]
async fn a_program_that_is_not_there_is_never_started() {
    limited(async {
        let f = folders();
        let missing = f.ws.join("no-such-program").to_string_lossy().into_owned();
        for argv in [vec![missing], vec!["sh".into()], Vec::new()] {
            let tier = SandboxTier::PolicyOnlyFallback;
            let refused = launcher(tier, &f, argv).launch().await.err();
            assert_eq!(refused.as_deref(), Some(NO_PROGRAM));
        }
        let manager = manager(&f);
        next_run_may_start(&manager, &f).await;
        next_run_may_start(&manager, &f).await;
    })
    .await;
}

#[tokio::test]
async fn without_an_os_sandbox_nothing_is_started() {
    limited(async {
        let f = folders();
        let manager = manager(&f);
        let marker = f.ws.join("ran");
        let target = marker.to_string_lossy().into_owned();
        let mkdir = if cfg!(target_os = "windows") {
            vec![system32("cmd.exe"), "/C".into(), "mkdir".into(), target]
        } else {
            vec!["/bin/mkdir".into(), target]
        };
        let id = go(
            &manager,
            launcher(SandboxTier::PolicyOnlyFallback, &f, mkdir),
        )
        .unwrap();
        let view = recorded(&manager, &id).await;
        assert_eq!(
            (view.run.state.as_str(), view.ended),
            ("never_started", true)
        );
        assert!(!marker.exists(), "the program ran without an OS sandbox");
        next_run_may_start(&manager, &f).await;
    })
    .await;
}

#[tokio::test]
async fn stop_ends_a_program_that_only_sleeps_and_the_end_is_confirmed() {
    let Some(tier) = tier("stop_ends_a_program_that_only_sleeps_and_the_end_is_confirmed") else {
        return;
    };
    limited(async {
        let f = folders();
        let manager = manager(&f);
        let says = script(
            "echo '{\"type\":\"progress\",\"text\":\"asleep\"}'; exec sleep 600",
            "$q=[string][char]34; [Console]::Out.WriteLine('{~type~:~progress~,~text~:~asleep~}'.Replace('~',$q)); \
             [Threading.Thread]::Sleep(600000)",
        );
        let id = go(&manager, launcher(tier, &f, says)).unwrap();
        while manager.one(&id).unwrap().unwrap().progress.is_empty() {
            assert_eq!(manager.one(&id).unwrap().unwrap().run.state, "running");
            pause().await;
        }
        assert!(manager.stop(&id));
        let view = recorded(&manager, &id).await;
        assert_eq!((view.run.state.as_str(), view.ended), ("stopped", true));
        next_run_may_start(&manager, &f).await;
    })
    .await;
}

#[tokio::test]
async fn dropping_end_ends_the_program() {
    let Some(tier) = tier("dropping_end_ends_the_program") else {
        return;
    };
    limited(async {
        let f = folders();
        let program = launcher(tier, &f, sleeps()).launch().await.expect("launch");
        drop(program.end);
        assert_eq!(program.ended.await, Ending::Exited(None));
    })
    .await;
}

#[tokio::test]
async fn sending_end_ends_a_program_whose_output_nobody_reads() {
    let Some(tier) = tier("sending_end_ends_a_program_whose_output_nobody_reads") else {
        return;
    };
    limited(async {
        let f = folders();
        let endless = "$o=[Console]::OpenStandardOutput(); $b=[byte[]]::new(8192); while($true){$o.Write($b,0,$b.Length)}";
        let mut program = launcher(tier, &f, script("exec yes", endless)).launch().await.expect("launch");
        let mut some = [0u8; 16];
        program.output.read_exact(&mut some).await.unwrap();
        program.end.send(()).unwrap();
        assert_eq!(program.ended.await, Ending::Exited(None));
    })
    .await;
}

#[tokio::test]
async fn dropping_the_launch_while_it_is_starting_ends_the_program() {
    let Some(tier) = tier("dropping_the_launch_while_it_is_starting_ends_the_program") else {
        return;
    };
    limited(async {
        let f = folders();
        let began = f.ws.join("began");
        let says = script(
            &format!(": > '{}'; exec sleep 600", began.display()),
            &format!(
                "[IO.File]::WriteAllText('{}','x'); [Threading.Thread]::Sleep(600000)",
                began.display()
            ),
        );
        let (over, returned) = oneshot::channel();
        let mut starting = Box::pin(launcher(tier, &f, says).launch_telling(Some(over)));
        // Asked once and then left alone: it has not handed the program over.
        tokio::select! {
            biased;
            _ = &mut starting => panic!("the launch was over at once"),
            () = std::future::ready(()) => {}
        }
        while !began.exists() {
            pause().await;
        }
        drop(starting);
        assert!(returned.await.unwrap(), "the run was not stopped");
    })
    .await;
}

/// Standard error can hold the task's text.
#[tokio::test]
async fn standard_error_is_in_no_record() {
    let Some(tier) = tier("standard_error_is_in_no_record") else {
        return;
    };
    limited(async {
        let f = folders();
        let manager = manager(&f);
        let says = script(
            "read -r task; echo error-marker-4417 \"$task\" >&2; exit 3",
            "$t=[Console]::In.ReadLine(); [Console]::Error.WriteLine('error-marker-4417 ' + $t); exit 3",
        );
        let id = go(&manager, launcher(tier, &f, says)).unwrap();
        let view = recorded(&manager, &id).await;
        assert_eq!((view.run.state.as_str(), view.ended), ("failed", true));
        next_run_may_start(&manager, &f).await;
        let view = format!("{:?}", manager.one(&id).unwrap().unwrap());
        let on_disk: Vec<u8> = std::fs::read_dir(f.dir.path().join("data"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_file())
            .flat_map(|path| std::fs::read(path).unwrap())
            .collect();
        let holds = |text: &str| on_disk.windows(text.len()).any(|w| w == text.as_bytes());
        assert!(holds("model-of-the-test"), "the search sees what is stored");
        for marker in ["error-marker", "task-marker"] {
            assert!(!holds(marker) && !view.contains(marker), "{marker} was kept");
        }
    })
    .await;
}

/// Something was started, so this is not `never_started`.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cannot_be_run_is_recorded_as_failed() {
    let Some(tier) = tier("a_file_that_cannot_be_run_is_recorded_as_failed") else {
        return;
    };
    limited(async {
        let f = folders();
        let manager = manager(&f);
        let text = f.ws.join("notes.txt");
        std::fs::write(&text, "not a program").unwrap();
        let id = go(
            &manager,
            launcher(tier, &f, vec![text.to_string_lossy().into_owned()]),
        )
        .unwrap();
        let view = recorded(&manager, &id).await;
        assert_eq!((view.run.state.as_str(), view.ended), ("failed", true));
        next_run_may_start(&manager, &f).await;
    })
    .await;
}

/// A program the program started is ended with it.
#[cfg(unix)]
#[tokio::test]
async fn a_child_of_the_program_is_gone_after_the_end() {
    let Some(tier) = tier("a_child_of_the_program_is_gone_after_the_end") else {
        return;
    };
    limited(async {
        let f = folders();
        let n = 1_900_000 + (uuid::Uuid::new_v4().as_u128() % 90_000) as u64;
        let pattern = format!("sleep {n}");
        let count = || {
            let out = std::process::Command::new("pgrep")
                .args(["-f", &pattern])
                .output()
                .expect("pgrep");
            assert!(
                matches!(out.status.code(), Some(0) | Some(1)),
                "pgrep failed: {:?}",
                out.status
            );
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count()
        };
        let says = script(&format!("sleep {n} & sleep {n} & wait"), "");
        let program = launcher(tier, &f, says).launch().await.expect("launch");
        while count() < 2 {
            pause().await;
        }
        drop(program.end);
        assert_eq!(program.ended.await, Ending::Exited(None));
        while count() != 0 {
            pause().await;
        }
    })
    .await;
}

/// Live `cmd.exe` processes whose command line holds `marker`; `usize::MAX`
/// when Windows did not answer.
#[cfg(target_os = "windows")]
fn count_cmd_with(marker: &str) -> usize {
    let script = format!(
        "@(Get-CimInstance Win32_Process -Filter \"Name='cmd.exe'\" | Where-Object {{ $_.CommandLine -like '*{}*' }}).Count",
        marker
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .expect("powershell");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(usize::MAX)
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn a_child_of_the_program_is_gone_after_the_end() {
    let Some(tier) = tier("a_child_of_the_program_is_gone_after_the_end") else {
        return;
    };
    limited(async {
        let f = folders();
        let n = 1_900_000_000u64 + (uuid::Uuid::new_v4().as_u128() % 90_000_000) as u64;
        let marker = format!("(1,1,{n})");
        let line = format!(
            "start /b cmd /C for /L %i in {m} do @rem & for /L %j in {m} do @rem",
            m = marker
        );
        let argv = vec![system32("cmd.exe"), "/C".into(), line];
        let program = launcher(tier, &f, argv).launch().await.expect("launch");
        let mut seen = count_cmd_with(&marker);
        while seen < 2 || seen == usize::MAX {
            pause().await;
            seen = count_cmd_with(&marker);
        }
        drop(program.end);
        assert_eq!(program.ended.await, Ending::Exited(None));
        assert_eq!(
            count_cmd_with(&marker),
            0,
            "a process of the run is still alive"
        );
    })
    .await;
}
