//! What a sandboxed command on macOS may ask the system for. The tests of the
//! rules as text run on every system; the real runs are macOS only, and each
//! has a control: the test does the same thing itself, and takes it away.

use super::*;
use crate::sandbox::*;
use std::path::Path;

/// The profile of a run in `ws`, as text. The folder is not there, so its path
/// is used as given.
fn profile(mode: SandboxMode, ws: &str) -> Result<String, String> {
    let cmd = build_isolated_command(&SandboxTier::MacosSeatbelt, &mode, Path::new(ws), &["true"], &[], None, &GitKept::default(), &[])?;
    Ok(cmd.unwrap().as_std().get_args().nth(1).unwrap().to_string_lossy().into_owned())
}

#[test]
fn the_service_rules_are_these_and_stand_in_every_profile() {
    let words: Vec<&str> = RULES.iter().map(|r| r.split(" (").next().unwrap().trim_end_matches(')')).collect();
    assert_eq!(
        words,
        [
            "(deny mach-lookup",
            "(allow mach-lookup",
            "(allow mach-lookup",
            "(deny mach-register",
            "(deny lsopen",
            "(deny appleevent-send",
            "(deny job-creation",
            "(deny user-preference-read user-preference-write",
            "(deny distributed-notification-post",
        ]
    );
    assert_eq!(RULES[2].matches("(global-name \"com.apple.").count(), 5);
    let graphics = "(allow mach-lookup (xpc-service-name \"com.apple.MTLCompilerService\"))";
    assert_eq!(RULES[1], graphics);
    assert_eq!(rules().matches("-name").count(), 6, "five names and one xpc name, no patterns");
    for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite, SandboxMode::Container] {
        let text = profile(mode.clone(), "/not-there/project").unwrap();
        assert!(text.contains(&format!("(deny file-write*){}", rules())), "{mode:?}: {text}");
        assert_eq!(text.matches(graphics).count(), 1, "{mode:?}: {text}");
        assert_eq!(text.matches("xpc-service").count(), 1, "one xpc name and no pattern: {mode:?}: {text}");
    }
}

#[test]
fn rules_the_system_does_not_accept_stop_the_run() {
    let mut tried = String::new();
    assert_eq!(known_with(|p| {
        tried = p.to_string();
        true
    }), Ok(()));
    assert_eq!(tried, format!("(version 1)(allow default){}", rules()));
    let said = known_with(|_| false).unwrap_err();
    assert!(said.contains("does not accept a sandbox rule TOOL needs"), "{said}");
}

#[test]
fn the_rules_name_the_folder_as_it_is_spelled() {
    let text = profile(SandboxMode::WorkspaceWrite, "/not-there/a \"b\"").unwrap();
    assert!(text.contains(r#"(allow file-read* file-read-data (subpath "/not-there/a \"b\""))"#), "{text}");
    assert!(text.contains(r#"(allow file-write* file-link (subpath "/not-there/a \"b\""))"#), "{text}");
    assert!(text.contains(r#"(deny file-write-unlink file-write-create (literal "/not-there/a \"b\""))"#), "{text}");
    let said = profile(SandboxMode::WorkspaceWrite, "/not-there/a\nb").unwrap_err();
    assert!(said.contains("contains a control character"), "{said}");
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::path::PathBuf;
    use std::process::{Command, Output};
    use std::time::Duration;

    /// A project and a folder beside it, where a command cannot write.
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let base = resolved(t.path()).unwrap();
        let (ws, outside) = (base.join("ws"), base.join("outside"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        (t, ws, outside)
    }

    async fn asked(ws: &Path, parts: &[&str], home: Option<&Path>) -> LaunchOutput {
        let tier = expected_os_tier_for_test().unwrap();
        let mut opts = RunOptions::new(Duration::from_secs(60));
        opts.home = home.map(Path::to_path_buf);
        run_isolated_opts(&tier, &SandboxMode::WorkspaceWrite, ws, parts, &opts).await.expect("launch")
    }

    /// The same request made by the test itself, without a sandbox.
    fn own(program: &str, args: &[&str]) -> Output {
        Command::new(program).args(args).output().unwrap()
    }

    fn there_within(path: &Path, seconds: u64) -> bool {
        let end = std::time::Instant::now() + Duration::from_secs(seconds);
        while !path.exists() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
        path.exists()
    }

    /// Runs its command when dropped, whether or not the test got that far.
    struct Removed(&'static str, Vec<String>);

    impl Drop for Removed {
        fn drop(&mut self) {
            let _ = Command::new(self.0).args(&self.1).output();
        }
    }

    /// Every rule by itself, so that one run names each word that is not taken.
    #[test]
    fn the_service_rules_are_accepted_here() {
        if !real_sandbox_or_skip("the_service_rules_are_accepted_here") {
            return;
        }
        let mut refused = Vec::new();
        for rule in RULES {
            let taken = accepted(&format!("(version 1)(allow default){rule}"));
            println!("EVIDENCE rule accepted: {rule} {taken}");
            if !taken {
                refused.push(rule);
            }
        }
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(known(), Ok(()));
    }

    #[tokio::test]
    async fn a_command_starts_programs_only_as_its_own_children() {
        if !real_sandbox_or_skip("a_command_starts_programs_only_as_its_own_children") {
            return;
        }
        let (_t, ws, outside) = fixture();
        let mark = outside.join("mark");
        let contents = ws.join("Mark.app/Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n\
             <key>CFBundleExecutable</key><string>Mark</string>\n\
             <key>CFBundleIdentifier</key><string>tool.test.mark.{}</string>\n\
             <key>LSBackgroundOnly</key><true/>\n</dict></plist>\n",
            std::process::id()
        );
        std::fs::write(contents.join("Info.plist"), plist).unwrap();
        let program = contents.join("MacOS/Mark");
        std::fs::write(&program, format!("#!/bin/sh\n/usr/bin/touch \"{}\"\n", mark.display())).unwrap();
        std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

        assert!(own(program.to_str().unwrap(), &[]).status.success() && mark.exists(), "control");
        std::fs::remove_file(&mark).unwrap();
        // The same request by the test itself, only where a sandbox is
        // required: it starts an app on the machine.
        if sandbox_required_for_test() {
            let app = ws.join("Mark.app");
            let done = own("/usr/bin/open", &["-g", "-j", "-n", app.to_str().unwrap()]);
            assert!(done.status.success() && there_within(&mark, 10), "control: {done:?}");
            std::fs::remove_file(&mark).unwrap();
        }

        let out = asked(&ws, &["/usr/bin/open", "-g", "-j", "-n", "Mark.app"], None).await;
        assert_ne!(out.exit_code, Some(0), "{out:?}");
        assert!(!there_within(&mark, 3), "{out:?}");
    }

    #[tokio::test]
    async fn a_command_adds_no_job_to_the_system() {
        if !real_sandbox_or_skip("a_command_adds_no_job_to_the_system") {
            return;
        }
        let (_t, ws, outside) = fixture();
        let mark = outside.join("mark");
        let target = mark.to_str().unwrap().to_string();
        let label = format!("tool.test.job.{}", std::process::id());
        let control = format!("{label}.control");
        {
            let _job = Removed("/bin/launchctl", vec!["remove".into(), control.clone()]);
            let done = own("/bin/launchctl", &["submit", "-l", &control, "--", "/usr/bin/touch", &target]);
            assert!(done.status.success() && there_within(&mark, 10), "control: {done:?}");
        }
        std::thread::sleep(Duration::from_secs(1));
        std::fs::remove_file(&mark).unwrap();

        let job = Removed("/bin/launchctl", vec!["remove".into(), label.clone()]);
        let out = asked(&ws, &["/bin/launchctl", "submit", "-l", &label, "--", "/usr/bin/touch", &target], None).await;
        assert_ne!(out.exit_code, Some(0), "{out:?}");
        assert!(!there_within(&mark, 3), "{out:?}");
        drop(job);
        assert!(!own("/bin/launchctl", &["list", &label]).status.success(), "a job is left");
    }

    /// Only where a sandbox is required: on an owner's Mac the control could
    /// put a question on the screen.
    #[tokio::test]
    async fn a_command_sends_no_events_to_other_programs() {
        if !sandbox_required_for_test() || !real_sandbox_or_skip("a_command_sends_no_events_to_other_programs") {
            return;
        }
        let (_t, ws, _outside) = fixture();
        // Something only the other program can answer.
        let script = ["-e", "with timeout of 10 seconds", "-e", "tell application \"Finder\" to get name of startup disk", "-e", "end timeout"];
        let control = own("/usr/bin/osascript", &script);
        if !control.status.success() {
            println!("EVIDENCE a_command_sends_no_events_to_other_programs: not decided on this machine");
            return;
        }
        let parts: Vec<&str> = std::iter::once("/usr/bin/osascript").chain(script).collect();
        let out = asked(&ws, &parts, None).await;
        assert_ne!(out.exit_code, Some(0), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
    }

    #[tokio::test]
    async fn a_command_changes_no_setting_of_the_user() {
        if !real_sandbox_or_skip("a_command_changes_no_setting_of_the_user") {
            return;
        }
        let (_t, ws, _outside) = fixture();
        let domain = format!("tool.test.settings.{}", std::process::id());
        let settings = Removed("/usr/bin/defaults", vec!["delete".into(), domain.clone()]);
        // Only where a sandbox is required: the control writes into the
        // user's settings for a moment. A command reads no value there.
        if sandbox_required_for_test() {
            assert!(own("/usr/bin/defaults", &["write", &domain, "k", "v"]).status.success(), "control");
            assert!(own("/usr/bin/defaults", &["read", &domain, "k"]).status.success(), "control");
            let out = asked(&ws, &["/usr/bin/defaults", "read", &domain, "k"], None).await;
            assert!(out.stdout.is_empty(), "{out:?}");
            assert!(own("/usr/bin/defaults", &["delete", &domain]).status.success(), "control");
        }
        let out = asked(&ws, &["/usr/bin/defaults", "write", &domain, "k", "v"], None).await;
        std::thread::sleep(Duration::from_secs(3));
        // The real check: nothing was written. The exit code comes after it.
        assert!(!own("/usr/bin/defaults", &["read", &domain, "k"]).status.success(), "{out:?}");
        assert_ne!(out.exit_code, Some(0), "{out:?}");
        drop(settings);
    }

    #[tokio::test]
    async fn shells_and_user_names_still_work() {
        if !real_sandbox_or_skip("shells_and_user_names_still_work") {
            return;
        }
        let (_t, ws, outside) = fixture();
        register_protected_dir(&outside);
        let home = agent_home_dir(&outside, "services").unwrap();
        let names = "whoami; id -un; eval echo ~$(id -un)";
        for shell in [["/bin/sh", "-c"], ["/bin/bash", "-c"], ["/bin/zsh", "-fc"]] {
            let control = own(shell[0], &[shell[1], names]);
            let out = asked(&ws, &[shell[0], shell[1], names], Some(&home)).await;
            assert_eq!(out.exit_code, Some(0), "{out:?}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&control.stdout), "{shell:?}: {out:?}");
        }
        // A small C program is compiled and run, and python3 runs.
        // A run gets no TMPDIR, and the compiler writes a file of its own.
        let script = "export TMPDIR=\"$HOME\"; printf 'int main(){return 0;}' > t.c && cc t.c -o t && ./t && echo ran";
        let out = asked(&ws, &["/bin/sh", "-c", script], Some(&home)).await;
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ran\n", "{out:?}");
        let out = asked(&ws, &["/bin/sh", "-c", "python3 -c 'print(1)'"], Some(&home)).await;
        assert_eq!(String::from_utf8_lossy(&out.stdout), "1\n", "{out:?}");
        // A commit, in a repository in the home.
        let script = "git init -q \"$HOME/r\" && cd \"$HOME/r\" && git config user.name x && git config user.email x@example.invalid \
                      && echo f > f && git add f && git commit -q -m one && git log --format=%an";
        let out = asked(&ws, &["/bin/sh", "-c", script], Some(&home)).await;
        assert_eq!(String::from_utf8_lossy(&out.stdout), "x\n", "{out:?}");
    }

    fn drained(pipe: Option<impl std::io::Read + Send + 'static>) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut all = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = std::io::Read::read_to_end(&mut pipe, &mut all);
            }
            let _ = send.send(all);
        });
        receive
    }

    /// Runs `command` for at most `seconds`. `None` when it did not start or
    /// did not end in time; it is then ended.
    fn bounded(mut command: Command, seconds: u64) -> Option<Output> {
        use std::process::Stdio;
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().ok()?;
        let (stdout, stderr) = (drained(child.stdout.take()), drained(child.stderr.take()));
        let end = std::time::Instant::now() + Duration::from_secs(seconds);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let text = |from: std::sync::mpsc::Receiver<Vec<u8>>| from.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
                    return Some(Output { status, stdout: text(stdout), stderr: text(stderr) });
                }
                Ok(None) if std::time::Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }

    /// `parts` under `profile` in `ws`, started directly, with the folder as
    /// the home and the temporary folder.
    fn under(profile: &str, ws: &Path, parts: &[&str]) -> Command {
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command.arg("-p").arg(profile).args(parts).current_dir(ws).env_clear();
        command.env("PATH", "/usr/local/bin:/usr/bin:/bin").env("HOME", ws).env("TMPDIR", ws);
        command
    }

    /// The profile of a run in `ws`.
    fn of_a_run(ws: &Path) -> String {
        profile(SandboxMode::WorkspaceWrite, ws.to_str().unwrap()).unwrap()
    }

    /// Makes the default device and compiles a compute function from source.
    const METAL: &str = "#import <Foundation/Foundation.h>\n\
        #import <Metal/Metal.h>\n\
        int main(void) {\n\
          @autoreleasepool {\n\
            id<MTLDevice> device = MTLCreateSystemDefaultDevice();\n\
            NSError *error = nil;\n\
            id<MTLLibrary> library = [device newLibraryWithSource:@\"kernel void nothing(device float *x [[buffer(0)]]) { x[0] = 1; }\" options:nil error:&error];\n\
            id<MTLFunction> function = [library newFunctionWithName:@\"nothing\"];\n\
            BOOL pipeline = function != nil && [device newComputePipelineStateWithFunction:function error:&error] != nil;\n\
            printf(\"device %s, library %s, pipeline %s\", device ? \"yes\" : \"no\", library ? \"yes\" : \"no\", pipeline ? \"yes\" : \"no\");\n\
            if (!pipeline && error != nil) printf(\", error %s %ld\", [[error domain] UTF8String], (long)[error code]);\n\
            printf(\"\\n\");\n\
          }\n\
          return 0;\n\
        }\n";

    /// A program that compiles for the graphics processor does so under the
    /// rules too, where it does without a sandbox.
    #[test]
    fn a_command_can_use_the_graphics_processor() {
        if !real_sandbox_or_skip("a_command_can_use_the_graphics_processor") {
            return;
        }
        let (_t, ws, _outside) = fixture();
        std::fs::write(ws.join("metal.m"), METAL).unwrap();
        let mut build = Command::new("/usr/bin/cc");
        build.args(["-framework", "Foundation", "-framework", "Metal", "-framework", "CoreGraphics", "metal.m", "-o", "metal"]);
        build.current_dir(&ws);
        let said = |o: Option<Output>| match o {
            Some(o) if !o.stdout.is_empty() => String::from_utf8_lossy(&o.stdout).trim_end().to_string(),
            Some(o) => format!("no answer, {}", o.status),
            None => "no answer in time".to_string(),
        };
        let all = "device yes, library yes, pipeline yes";
        let program = ws.join("metal");
        let program = program.to_str().unwrap();
        let built = bounded(build, 120).is_some_and(|o| o.status.success());
        let control = if built { said(bounded(Command::new(program), 60)) } else { "the program was not built".to_string() };
        if control != all {
            // Where a sandbox is required the machine can do this.
            assert!(!sandbox_required_for_test(), "control: {control}");
            println!("EVIDENCE a_command_can_use_the_graphics_processor: not decided on this machine");
            return;
        }
        assert_eq!(said(bounded(under(&of_a_run(&ws), &ws, &[program]), 60)), all);
    }
}
