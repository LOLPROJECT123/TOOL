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
            "(deny mach-register",
            "(deny lsopen",
            "(deny appleevent-send",
            "(deny job-creation",
            "(deny user-preference-read user-preference-write",
            "(deny distributed-notification-post",
            "(deny signal",
            "(allow signal",
            "(deny process-info*",
            "(allow process-info*",
            "(deny sysctl-read",
            "(deny mach-priv*",
        ]
    );
    assert_eq!(RULES[1].matches("(global-name \"com.apple.").count(), 5);
    assert_eq!(RULES[1].matches("-name").count(), 5, "names only, no patterns");
    assert_eq!(RULES[9], "(allow signal (target same-sandbox))");
    assert_eq!(RULES[11], "(allow process-info* (target same-sandbox))");
    for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite, SandboxMode::Container] {
        let text = profile(mode.clone(), "/not-there/project").unwrap();
        assert!(text.contains(&format!("(deny file-write*){}", rules())), "{mode:?}: {text}");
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

    /// Asks the system for the environment of the program `pid` and looks for
    /// the mark in it.
    const READ: &str = "import ctypes, sys\n\
        mib = (ctypes.c_int * 3)(1, 49, int(sys.argv[1]))\n\
        size = ctypes.c_size_t(1 << 20)\n\
        text = ctypes.create_string_buffer(size.value)\n\
        done = ctypes.CDLL(None).sysctl(mib, 3, text, ctypes.byref(size), None, ctypes.c_size_t(0)) == 0\n\
        print('read' if done and sys.argv[2].encode() in text.raw[:size.value] else 'none')\n";

    /// Only reports, fails nothing: which written forms of the rule about
    /// program details this macOS takes, which of them hold, and which tools
    /// run under each.
    #[test]
    fn forms_for_the_details_rule_are_reported() {
        if !sandbox_required_for_test() || !real_sandbox_or_skip("forms_for_the_details_rule_are_reported") {
            return;
        }
        let (_t, ws, _outside) = fixture();
        let run = of_a_run(&ws);
        let base = run.replacen(RULES[12], "", 1);
        let mark = format!("mark-{}-{}", std::process::id(), std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos());
        let other = Sleeping::start(&mark);
        let pid = other.0.id().to_string();
        std::fs::write(ws.join("read.py"), READ).unwrap();
        let program = ws.join("read.py");
        let reader = ["/usr/bin/python3", program.to_str().unwrap(), &pid, &mark];
        let mut control = Command::new(reader[0]);
        control.args(&reader[1..]);
        let readable = bounded(control, 60).is_some_and(|o| o.stdout == b"read\n");
        if !readable {
            println!("EVIDENCE details forms: holds is not decided on this machine");
        }

        let forms = [
            "(deny sysctl-read (sysctl-name-prefix \"kern.procargs\"))",
            "(deny sysctl-read (sysctl-name-prefix \"kern.procargs2.\"))",
            "(deny sysctl-read (sysctl-name-regex #\"^kern\\.procargs\"))",
            "(deny sysctl-read)",
        ];
        let compile = "printf 'int main(){return 0;}' > t.c && cc t.c -o t && ./t && echo ran";
        let count = "import os,platform;print(os.cpu_count(),platform.machine())";
        let tools: [(&str, &[&str]); 6] = [
            ("sh", &["/bin/sh", "-c", "echo ok"]),
            ("cc", &["/bin/sh", "-c", compile]),
            ("python3", &["python3", "-c", count]),
            ("git", &["git", "--version"]),
            ("make", &["make", "-v"]),
            ("uname", &["uname", "-m"]),
        ];
        let yes = |b: bool| if b { "yes" } else { "no" };
        for (n, form) in forms.iter().enumerate() {
            let text = format!("{base}{form}");
            let taken = accepted(&text);
            let holds = readable && bounded(under(&text, &ws, &reader), 60).is_some_and(|o| o.stdout == b"none\n");
            let ran: String = tools
                .iter()
                .map(|(name, parts)| {
                    let _ = std::fs::remove_file(ws.join("t"));
                    let done = bounded(under(&text, &ws, parts), 120).is_some_and(|o| o.status.success());
                    format!(" {name} {}", if done { "y" } else { "n" })
                })
                .collect();
            println!("EVIDENCE details form {}: accepted {}, holds {}, tools{ran}", n + 1, yes(taken), yes(holds));
        }

        // Whether `ps` shows the shell that asks, without the service rules and
        // with them.
        let shows = |text: &str| {
            let parts = ["/bin/sh", "-c", "echo $$; ps -o pid= -p $$; :"];
            bounded(under(text, &ws, &parts), 60).is_some_and(|o| {
                let said = String::from_utf8_lossy(&o.stdout);
                let mut lines = said.lines().map(str::trim);
                let shell = lines.next();
                shell.is_some() && lines.next() == shell
            })
        };
        let main = run.replacen(&rules(), "", 1);
        println!("EVIDENCE ps: main {}, rules {}", if shows(&main) { "y" } else { "n" }, if shows(&run) { "y" } else { "n" });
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

    /// The name the program is built under, which the system's log shows.
    const PROBE: &str = "tool-metal-probe";

    /// Only reports, fails nothing: whether a program can use the graphics
    /// processor without the service rules, with them, and with a name added.
    #[test]
    fn the_graphics_processor_is_reported() {
        if !sandbox_required_for_test() || !real_sandbox_or_skip("the_graphics_processor_is_reported") {
            return;
        }
        let (_t, ws, _outside) = fixture();
        std::fs::write(ws.join("metal.m"), METAL).unwrap();
        let mut build = Command::new("/usr/bin/cc");
        build.args(["-framework", "Foundation", "-framework", "Metal", "-framework", "CoreGraphics", "metal.m", "-o", PROBE]);
        build.current_dir(&ws);
        if !bounded(build, 120).is_some_and(|o| o.status.success()) {
            println!("EVIDENCE metal: not decided on this machine: the program was not built");
            return;
        }
        let program = ws.join(PROBE);
        let program = program.to_str().unwrap();
        let said = |o: Option<Output>| match o {
            Some(o) if !o.stdout.is_empty() => String::from_utf8_lossy(&o.stdout).trim_end().to_string(),
            Some(o) => format!("no answer, {}", o.status),
            None => "no answer in time".to_string(),
        };
        let control = said(bounded(Command::new(program), 60));
        println!("EVIDENCE metal control: {control}");
        if control != "device yes, library yes, pipeline yes" {
            println!("EVIDENCE metal: not decided on this machine");
            return;
        }

        let run = of_a_run(&ws);
        let main = run.replacen(&rules(), "", 1);
        println!("EVIDENCE metal main: {}", said(bounded(under(&main, &ws, &[program]), 60)));
        println!("EVIDENCE metal rules: {}", said(bounded(under(&run, &ws, &[program]), 60)));
        report_refused(PROBE);
        for (label, rule) in [
            ("xpc name", "(allow mach-lookup (xpc-service-name \"com.apple.MTLCompilerService\"))"),
            ("global name", "(allow mach-lookup (global-name \"com.apple.MTLCompilerService\"))"),
        ] {
            let text = format!("{run}{rule}");
            let what = match accepted(&text) {
                true => said(bounded(under(&text, &ws, &[program]), 60)),
                false => "not accepted".to_string(),
            };
            println!("EVIDENCE metal rules + {label}: {what}");
        }
    }

    /// What the system's log says was refused to `program`, at most 40 lines:
    /// the operation and the name. What names the user is left out.
    fn report_refused(program: &str) {
        // The log is written a moment later.
        std::thread::sleep(Duration::from_secs(3));
        let wanted = format!("eventMessage CONTAINS \"{program}\" AND eventMessage CONTAINS \"deny\"");
        let mut log = Command::new("/usr/bin/log");
        log.args(["show", "--last", "2m", "--style", "compact", "--predicate", &wanted]);
        let Some(out) = bounded(log, 90).filter(|o| o.status.success()) else {
            println!("EVIDENCE metal refused: log not read");
            return;
        };
        let own: Vec<String> = ["HOME", "USER"].iter().filter_map(|k| std::env::var(k).ok()).filter(|v| !v.is_empty()).collect();
        let of_it = format!("{program}(");
        let mut refused = std::collections::BTreeSet::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            // "... <program>(<number>) deny(1) <operation> <name>"
            let Some((_, after)) = line.split_once(&of_it).and_then(|(_, rest)| rest.split_once(" deny")) else { continue };
            let Some((_, what)) = after.split_once(' ') else { continue };
            let (operation, name) = what.split_once(' ').unwrap_or((what, ""));
            let named = name.contains("/Users/") || own.iter().any(|v| name.contains(v.as_str()));
            refused.insert(format!("{operation} {}", if named { "(left out)" } else { name }));
        }
        if refused.is_empty() {
            println!("EVIDENCE metal refused: nothing in the log");
        }
        for line in refused.iter().take(40) {
            println!("EVIDENCE metal refused: {line}");
        }
    }

    /// A program of the test's own that sleeps, ended when dropped.
    struct Sleeping(std::process::Child);

    impl Sleeping {
        fn start(mark: &str) -> Sleeping {
            Sleeping(Command::new("/bin/sleep").arg("60").env("TOOL_TEST_MARK", mark).spawn().unwrap())
        }
    }

    impl Drop for Sleeping {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Whether there is a program with this number.
    fn running(pid: &str) -> bool {
        own("/bin/kill", &["-0", pid]).status.success()
    }

    /// Waits up to 5 s for the program with this number to be gone.
    fn gone(pid: &str) -> bool {
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while running(pid) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
        !running(pid)
    }

    #[tokio::test]
    async fn a_command_signals_only_what_it_started() {
        if !real_sandbox_or_skip("a_command_signals_only_what_it_started") {
            return;
        }
        let (_t, ws, _outside) = fixture();
        let mut control = Sleeping::start("control");
        assert!(own("/bin/kill", &["-TERM", &control.0.id().to_string()]).status.success(), "control");
        assert!(!control.0.wait().unwrap().success(), "control");

        let mut other = Sleeping::start("other");
        let out = asked(&ws, &["/bin/sh", "-c", &format!("kill -TERM {}", other.0.id())], None).await;
        assert_ne!(out.exit_code, Some(0), "{out:?}");
        std::thread::sleep(Duration::from_secs(1));
        assert!(other.0.try_wait().unwrap().is_none(), "{out:?}");

        // What the command started itself it still ends.
        let out = asked(&ws, &["/bin/sh", "-c", "sleep 60 & kill $!; wait $!; echo $?"], None).await;
        assert_eq!(String::from_utf8_lossy(&out.stdout), "143\n", "{out:?}");

        // A program that one of its own started.
        let script = "sh -c 'sleep 60 & echo $! > g; wait' & i=0; while [ ! -s g ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i+1)); done; kill -TERM $(cat g); echo $?; kill $!";
        let out = asked(&ws, &["/bin/sh", "-c", script], None).await;
        assert_eq!(String::from_utf8_lossy(&out.stdout), "0\n", "{out:?}");
        let pid = std::fs::read_to_string(ws.join("g")).unwrap();
        assert!(gone(pid.trim()), "{out:?}");

        // And one of its own may signal the shell that started it.
        let script = "trap 'echo signalled' TERM; sh -c 'kill -TERM $PPID'; echo end";
        let out = asked(&ws, &["/bin/sh", "-c", script], None).await;
        assert_eq!(String::from_utf8_lossy(&out.stdout), "signalled\nend\n", "{out:?}");
    }

    /// Stop in TOOL is not a request of the command: it ends the run and what
    /// the run started.
    #[tokio::test]
    async fn a_stop_still_ends_a_run() {
        if !real_sandbox_or_skip("a_stop_still_ends_a_run") {
            return;
        }
        let (_t, ws, _outside) = fixture();
        let tier = expected_os_tier_for_test().unwrap();
        let opts = RunOptions::new(Duration::from_secs(60));
        let (cancel, file) = (opts.cancel.clone(), ws.join("pid"));
        // Presses Stop once the command has said what it started.
        let presses = std::thread::spawn(move || {
            let end = std::time::Instant::now() + Duration::from_secs(30);
            let pid = loop {
                let text = std::fs::read_to_string(&file).unwrap_or_default();
                if text.ends_with('\n') || std::time::Instant::now() >= end {
                    break text.trim().to_string();
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            let was = !pid.is_empty() && running(&pid);
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            (pid, was)
        });
        let parts = ["/bin/sh", "-c", "sleep 60 & echo $! > pid; wait"];
        let out = run_isolated_opts(&tier, &SandboxMode::WorkspaceWrite, &ws, &parts, &opts).await.expect("launch");
        let (pid, was) = presses.join().unwrap();
        assert!(was, "the control: it was running before the stop: {out:?}");
        assert!(out.cancelled && !out.timed_out, "{out:?}");
        assert!(gone(&pid), "{out:?}");
    }

    #[tokio::test]
    async fn a_command_sees_no_details_of_other_programs() {
        if !real_sandbox_or_skip("a_command_sees_no_details_of_other_programs") {
            return;
        }
        let (_t, ws, _outside) = fixture();
        let mark = format!("mark-{}-{}", std::process::id(), std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos());
        let other = Sleeping::start(&mark);
        let pid = other.0.id().to_string();

        // By `ps`. A `ps` that does not start in a run decides nothing.
        let control = own("/bin/ps", &["eww", "-p", &pid]);
        let script = format!("echo $$; ps -o pid= -p $$; ps eww -p {pid}; ps -ww -o command= -p {pid}; echo end");
        let out = asked(&ws, &["/bin/sh", "-c", &script], None).await;
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.ends_with("end\n") && !said.contains(&mark), "{out:?}");
        let shell = said.lines().next().unwrap_or_default();
        let ps_ran = said.lines().skip(1).any(|l| l.trim() == shell);
        if !ps_ran || !String::from_utf8_lossy(&control.stdout).contains(&mark) {
            println!("EVIDENCE a_command_sees_no_details_of_other_programs by ps: not decided on this machine");
        }

        // By the system call, from a program that any user's command can start.
        std::fs::write(ws.join("read.py"), READ).unwrap();
        let program = ws.join("read.py");
        let control = own("/usr/bin/python3", &[program.to_str().unwrap(), &pid, &mark]);
        if String::from_utf8_lossy(&control.stdout) != "read\n" {
            println!("EVIDENCE a_command_sees_no_details_of_other_programs by sysctl: not decided on this machine");
            return;
        }
        let out = asked(&ws, &["/usr/bin/python3", "read.py", &pid, &mark], None).await;
        assert_eq!(String::from_utf8_lossy(&out.stdout), "none\n", "{out:?}");
    }

    #[tokio::test]
    async fn a_command_reaches_no_local_socket() {
        if !real_sandbox_or_skip("a_command_reaches_no_local_socket") {
            return;
        }
        let (_t, ws, outside) = fixture();
        let path = outside.join("s");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let path = path.to_str().unwrap();

        let mut control = Command::new("/usr/bin/nc").args(["-w", "3", "-U", path]).stdin(std::process::Stdio::null()).spawn().unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(10);
        let mut accepted = listener.accept();
        while accepted.is_err() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
            accepted = listener.accept();
        }
        let connected = accepted.is_ok();
        // Closing the connection ends the asking program.
        drop(accepted);
        let _ = control.wait();
        assert!(connected, "control");

        let out = asked(&ws, &["/usr/bin/nc", "-w", "3", "-U", path], None).await;
        assert_ne!(out.exit_code, Some(0), "{out:?}");
        assert!(listener.accept().is_err(), "{out:?}");
    }

    /// The program of this name in the folders a command looks in, when a
    /// command can read it.
    fn found(name: &str) -> bool {
        let there = ["/usr/local/bin", "/usr/bin", "/bin"].iter().any(|d| std::fs::canonicalize(Path::new(d).join(name)).is_ok_and(|p| !p.starts_with("/Users")));
        if !there {
            println!("EVIDENCE tool {name}: not in PATH, not shown");
        }
        there
    }

    #[tokio::test]
    async fn the_usual_tools_still_run() {
        if !real_sandbox_or_skip("the_usual_tools_still_run") {
            return;
        }
        let (_t, ws, outside) = fixture();
        register_protected_dir(&outside);
        let home = agent_home_dir(&outside, "tools").unwrap();
        std::fs::write(ws.join("f"), "one\n").unwrap();
        for args in [&["init", "-q"][..], &["add", "f"], &["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", "one"]] {
            assert!(Command::new("git").args(args).current_dir(&ws).status().unwrap().success(), "{args:?}");
        }
        std::fs::write(ws.join("f"), "two\n").unwrap();
        std::fs::write(
            ws.join("t.py"),
            "import multiprocessing, os, pwd, subprocess, tempfile\n\
             def twice(x):\n    return x * 2\n\
             if __name__ == '__main__':\n\
             \x20   pwd.getpwuid(os.getuid())\n\
             \x20   with tempfile.TemporaryFile() as t:\n        t.write(b'x')\n\
             \x20   subprocess.run(['/usr/bin/true'], check=True)\n\
             \x20   with multiprocessing.Pool(2) as pool:\n        print(sum(pool.map(twice, [1, 2, 3])))\n",
        )
        .unwrap();
        std::fs::write(
            ws.join("t.js"),
            "require('child_process').execFileSync('/usr/bin/true');\n\
             require('fs').writeFileSync('written', 'x');\n\
             console.log('done');\n",
        )
        .unwrap();
        std::fs::write(
            ws.join("w.js"),
            "const fs = require('fs');\n\
             const say = what => { console.log(what); process.exit(0); };\n\
             const watcher = fs.watch('.', () => say('seen'));\n\
             watcher.on('error', e => say('not watched ' + e.code));\n\
             setTimeout(() => fs.writeFileSync('watched', 'x'), 500);\n\
             setTimeout(() => say('not seen'), 10000);\n",
        )
        .unwrap();
        std::fs::write(ws.join("package.json"), "{\"name\":\"t\",\"version\":\"1.0.0\",\"scripts\":{\"t\":\"echo ran\"}}\n").unwrap();
        std::fs::write(ws.join("Makefile"), "all:\n\t@echo made\n").unwrap();
        // The program, what it is asked, and what its output holds.
        let tools = [
            ("git", "git status --porcelain && git log --format=%s && git diff", "+two"),
            ("python3", "python3 t.py", "12\n"),
            ("make", "make", "made\n"),
            ("node", "node t.js", "done\n"),
            ("npm", "npm run --silent t", "ran\n"),
            ("pnpm", "pnpm run --silent t", "ran\n"),
            ("cargo", "cargo --version", "cargo "),
            ("uv", "uv --version", "uv "),
        ];
        let mut failed = Vec::new();
        for (name, script, holds) in tools {
            if !found(name) {
                continue;
            }
            let out = asked(&ws, &["/bin/sh", "-c", script], Some(&home)).await;
            let ran = out.exit_code == Some(0) && String::from_utf8_lossy(&out.stdout).contains(holds);
            println!("EVIDENCE tool {name}: {}", if ran { "ran" } else { "did not run" });
            if !ran {
                failed.push((name, out));
            }
        }
        // Watching files is only reported, whatever comes out.
        if found("node") {
            let out = asked(&ws, &["/bin/sh", "-c", "node w.js"], Some(&home)).await;
            let said = String::from_utf8_lossy(&out.stdout);
            let what = said.lines().last().unwrap_or("did not run");
            println!("EVIDENCE tool node watching: {what}");
        }
        // All of them are tried, so that one run names every one that fails.
        assert!(failed.is_empty(), "{failed:?}");
    }
}
