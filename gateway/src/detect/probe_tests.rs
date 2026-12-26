//! Discovery probes: neutral folder, scrubbed environment, timeouts, and the
//! module lookup. None of these change the test process's folder or environment.

use super::*;
use std::sync::{Arc, Mutex};

type Answer = Arc<dyn Fn(&str, &[&str], &[(String, String)], u64) -> Option<String> + Send + Sync>;

thread_local! {
    static STAND_IN: std::cell::RefCell<Option<Answer>> = Default::default();
}

pub(super) fn stand_in() -> Option<Answer> {
    STAND_IN.with(|s| s.borrow().clone())
}

pub(super) fn set_stand_in(answer: Option<Answer>) {
    STAND_IN.with(|s| *s.borrow_mut() = answer);
}

/// What was asked of the stand-in: program, arguments, environment.
#[derive(Clone, Default)]
pub(crate) struct Asked(Arc<Mutex<Vec<(String, Vec<String>, Vec<(String, String)>)>>>, Arc<Mutex<Vec<u64>>>);

impl Asked {
    pub(crate) fn programs(&self) -> Vec<String> {
        self.0.lock().unwrap().iter().map(|a| a.0.clone()).collect()
    }

    /// The time limit of each, in milliseconds.
    pub(crate) fn timeouts(&self) -> Vec<u64> {
        self.1.lock().unwrap().clone()
    }
}

/// From now on, on this thread, probes start nothing and get `answer`.
pub(crate) fn answer_with(
    answer: impl Fn(&str, &[&str], &[(String, String)]) -> Option<String> + Send + Sync + 'static,
) -> Asked {
    let asked = Asked::default();
    let log = asked.clone();
    set_stand_in(Some(Arc::new(move |program, args, env, timeout_ms| {
        log.1.lock().unwrap().push(timeout_ms);
        log.0.lock().unwrap().push((program.into(), args.iter().map(|a| a.to_string()).collect(), env.to_vec()));
        answer(program, args, env)
    })));
    asked
}

/// A stand-in program: an empty file that may be executed, which is enough to
/// be found.
pub(crate) fn put(folder: &Path, file: &str) -> PathBuf {
    std::fs::create_dir_all(folder).unwrap();
    let path = folder.join(file);
    std::fs::write(&path, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

#[test]
fn windows_hardware_programs_come_from_their_own_folders_not_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let (windows, files, elsewhere) = (dir.path().join("win"), dir.path().join("pf"), dir.path().join("work"));
    let mut env = Vec::new();
    for (k, v) in [("SystemRoot", &windows), ("ProgramFiles", &files), ("PATH", &elsewhere)] {
        env = with(env, k, v.to_str().unwrap());
    }
    put(&elsewhere, "nvidia-smi.exe");
    put(&elsewhere, "powershell.exe");
    assert_eq!(find_program("nvidia-smi", "windows", &env), None);
    assert_eq!(find_program("powershell", "windows", &env), None);

    let old = put(&files.join("NVIDIA Corporation").join("NVSMI"), "nvidia-smi.exe");
    assert_eq!(find_program("nvidia-smi", "windows", &env), Some(old));
    let system = put(&windows.join("System32"), "nvidia-smi.exe");
    assert_eq!(find_program("nvidia-smi", "windows", &env), Some(system));
    let shell = put(&windows.join("System32").join("WindowsPowerShell").join("v1.0"), "powershell.exe");
    assert_eq!(find_program("powershell", "windows", &env), Some(shell));
}

#[test]
fn other_programs_come_from_absolute_path_folders_only() {
    let dir = tempfile::tempdir().unwrap();
    let file = if cfg!(windows) { "ollama.exe" } else { "ollama" };
    let os = std::env::consts::OS;
    let installed = put(dir.path(), file);
    let env = with(Vec::new(), "PATH", dir.path().to_str().unwrap());
    assert_eq!(find_program("ollama", os, &env), Some(installed));

    // Cargo runs tests in the crate's folder, so "src" is a relative entry
    // that does hold a file of this name.
    let relative = with(Vec::new(), "PATH", "src");
    assert_eq!(find_program("main.rs", "linux", &relative), None);
    assert_eq!(find_program("src/main.rs", "linux", &env), None);
    for path in program_candidates("nvidia-smi", "linux", &relative) {
        assert!(path.has_root(), "{path:?}");
    }
    assert_eq!(program_candidates("sysctl", "macos", &env), [PathBuf::from("/usr/sbin/sysctl")]);
}

#[test]
fn a_program_in_a_relative_path_folder_is_not_found() {
    // Cargo runs tests in the crate's folder, so this folder can be named both
    // ways.
    let dir = tempfile::tempdir_in(".").unwrap();
    let name = dir.path().file_name().unwrap().to_str().unwrap();
    put(dir.path(), if cfg!(windows) { "ollama.exe" } else { "ollama" });
    let os = std::env::consts::OS;
    let absolute = std::env::current_dir().unwrap().join(name);
    let env = with(Vec::new(), "PATH", absolute.to_str().unwrap());
    assert!(find_program("ollama", os, &env).is_some(), "setup: it is a program");
    assert_eq!(find_program("ollama", os, &with(Vec::new(), "PATH", name)), None);
}

#[tokio::test]
async fn nvidia_smi_gets_the_library_path_only_after_failing_without_it() {
    let lib = std::env::temp_dir().to_string_lossy().into_owned();
    let list = std::env::join_paths([lib.as_str(), "relative"]).unwrap().into_string().unwrap();
    let base = with(Vec::new(), "LD_LIBRARY_PATH", &list);
    let paths = |asked: &Asked| -> Vec<Option<String>> {
        asked.0.lock().unwrap().iter().map(|a| value(&a.2, "LD_LIBRARY_PATH").map(String::from)).collect()
    };

    let asked = answer_with(|_, _, _| Some("fine".into()));
    assert_eq!(nvidia_smi(&[], base.clone(), true, 800).await.as_deref(), Some("fine"));
    assert_eq!(paths(&asked), [None]);

    let asked = answer_with(|_, _, env| value(env, "LD_LIBRARY_PATH").map(|_| "with".into()));
    assert_eq!(nvidia_smi(&[], base.clone(), true, 800).await.as_deref(), Some("with"));
    assert_eq!(paths(&asked), [None, Some(lib.clone())]);

    // Not on Windows, and not without one in the environment.
    for (base, linux) in [(base, false), (Vec::new(), true), (with(Vec::new(), "LD_LIBRARY_PATH", "relative"), true)] {
        let asked = answer_with(|_, _, _| None);
        assert_eq!(nvidia_smi(&[], base, linux, 800).await, None);
        assert_eq!(paths(&asked), [None]);
    }
}

fn os(family: &str, arch: &str) -> OsInfo {
    let mut os = detect_os().value;
    os.family = family.into();
    os.arch = arch.into();
    os
}

#[tokio::test]
async fn the_mlx_check_is_the_isolated_module_lookup() {
    let dir = tempfile::tempdir().unwrap();
    for (answer, status) in [(Some("ok"), "installed"), (None, "not_found")] {
        let asked = answer_with(move |program, _, _| answer.filter(|_| program == "python3").map(String::from));
        let (runtimes, _) = detect_runtimes_and_models(dir.path(), &os("macos", "aarch64")).await;
        assert_eq!(runtimes.iter().find(|r| r.id == "mlx").unwrap().status, status);
        let asked = asked.0.lock().unwrap();
        let python = asked.iter().find(|a| a.0 == "python3").expect("python3 was asked");
        assert_eq!(python.1, module_probe_args("mlx_lm"));
    }
}

fn amd_card(drm: &Path, total: Option<&str>, used: Option<&str>) {
    let device = drm.join("card0").join("device");
    std::fs::create_dir_all(&device).unwrap();
    std::fs::write(device.join("vendor"), "0x1002\n").unwrap();
    for (name, value) in [("mem_info_vram_total", total), ("mem_info_vram_used", used)] {
        if let Some(v) = value {
            std::fs::write(device.join(name), v).unwrap();
        }
    }
}

#[test]
fn amd_used_memory_that_cannot_be_read_is_unknown() {
    const GB8: &str = "8589934592";
    const GB2: &str = "2147483648";
    for (used, free, known) in [(Some(GB2), 6.0, true), (None, 0.0, false), (Some("?"), 0.0, false)] {
        let dir = tempfile::tempdir().unwrap();
        amd_card(dir.path(), Some(GB8), used);
        let gpus = amd_sysfs_gpus(dir.path());
        assert_eq!((gpus[0].vram_total_gb, gpus[0].vram_free_gb, gpus[0].vram_free_known), (8.0, free, known), "{used:?}");
    }
}

#[tokio::test]
async fn no_card_found_says_what_gave_no_answer() {
    let _asked = answer_with(|_, _, _| None);
    let dir = tempfile::tempdir().unwrap();
    let mem = detect_memory(&System::new(), &os("linux", "x86_64")).value;
    for family in ["linux", "windows"] {
        let found = detect_gpus_in(&os(family, "x86_64"), &mem, dir.path()).await;
        assert!(found.value.is_empty());
        assert_eq!(found.confidence, Confidence::Low);
        assert!(found.source.contains("no answer from nvidia-smi"), "{}", found.source);
        assert_eq!(found.source.contains("PowerShell"), family == "windows", "{}", found.source);
        let silent: &[&str] = if family == "windows" { &["nvidia-smi", "windows-device-list"] } else { &["nvidia-smi"] };
        assert_eq!(found.unanswered, silent);
    }
}

/// Long enough for a process to start on a busy CI runner.
const GENEROUS_MS: u64 = 30_000;

fn own_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

fn with(mut env: Vec<(String, String)>, name: &str, value: &str) -> Vec<(String, String)> {
    env.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    env.push((name.to_string(), value.to_string()));
    env
}

fn value<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// A base environment holding things no probe may see.
fn base_with_unwanted() -> (Vec<(String, String)>, String) {
    let secret = ["not", "-a-real-", "key"].concat();
    let mut env = own_env();
    for name in ["PROBE_FAKE_API_KEY", "PYTHONPATH", "PYTHONHOME", "PYTHONSTARTUP"] {
        env = with(env, name, &secret);
    }
    (env, secret)
}

/// What a child started by the real probe function sees: folder, then environment.
async fn child_view(base: Option<Vec<(String, String)>>) -> String {
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("cmd", &["/d", "/c", "cd & set"])
    } else {
        ("sh", &["-c", "pwd -P; env"])
    };
    match base {
        Some(base) => run_probe_with_env(program, args, GENEROUS_MS, base).await,
        None => run_isolated_probe(program, args, GENEROUS_MS).await,
    }
    .expect("the folder and environment listing runs")
}

fn assert_neutral_folder(listing: &str) {
    let folder = listing.lines().next().unwrap().trim();
    if cfg!(windows) {
        let windows = std::env::var("SystemRoot").unwrap();
        assert!(folder.eq_ignore_ascii_case(&windows), "folder was {folder}");
    } else {
        assert_eq!(folder, "/");
    }
}

#[tokio::test]
async fn probe_child_starts_in_a_neutral_folder_with_a_scrubbed_environment() {
    let (base, secret) = base_with_unwanted();
    let listing = child_view(Some(base)).await;
    assert_neutral_folder(&listing);
    assert!(!listing.contains(&secret), "an unwanted value reached the child");
    for name in ["PROBE_FAKE_API_KEY=", "PYTHONPATH=", "PYTHONHOME=", "PYTHONSTARTUP="] {
        assert!(!listing.contains(name), "{name} reached the child");
    }
}

#[tokio::test]
async fn real_probe_does_not_inherit_the_process_environment_or_folder() {
    // Cargo sets this for the test process; it is not on the allowlist.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let listing = child_view(None).await;
    assert_neutral_folder(&listing);
    assert!(!listing.contains("CARGO_MANIFEST_DIR="), "the process environment reached the child");

    // Nothing from the process environment is added to a passed-in base either.
    let listing = child_view(Some(base_with_unwanted().0.into_iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("CARGO_MANIFEST_DIR"))
        .collect()))
    .await;
    assert!(!listing.contains("CARGO_MANIFEST_DIR="), "the process environment reached the child");
}

#[test]
fn each_probe_gets_only_the_extra_variables_named_for_it() {
    let lib = std::env::temp_dir().to_string_lossy().into_owned();
    let lib_list = std::env::join_paths([lib.as_str(), "relative", ""]).unwrap().into_string().unwrap();
    let mut base = Vec::new();
    for (k, v) in [("OLLAMA_HOST", "127.0.0.1:11500"), ("OLLAMA_API_KEY", "x"), ("PYTHONPATH", "x")] {
        base = with(base, k, v);
    }
    base = with(base, "LD_LIBRARY_PATH", &lib_list);
    base = with(base, "PATH", &lib_list);

    // `ollama --version` asks this computer only.
    let ollama = probe_env("ollama", base.clone());
    assert_eq!(value(&ollama, "OLLAMA_HOST"), None);
    assert_eq!(value(&ollama, "LD_LIBRARY_PATH"), None);

    let engine = probe_env("llama-server", base.clone());
    assert_eq!(value(&engine, "OLLAMA_HOST"), None);
    assert_eq!(value(&engine, "LD_LIBRARY_PATH"), Some(lib.as_str()));

    for program in ["ollama", "llama-server", "basalt", "magnitude", "nvidia-smi", "sysctl", "powershell", "python3"] {
        let env = probe_env(program, base.clone());
        assert_eq!(value(&env, "PATH"), Some(lib.as_str()), "{program}: PATH keeps absolute folders only");
        assert_eq!(value(&env, "OLLAMA_API_KEY"), None, "{program}");
        assert_eq!(value(&env, "PYTHONPATH"), None, "{program}");
    }

    let with_login = with(base, "OLLAMA_HOST", "http://user:word@example.invalid");
    assert_eq!(value(&probe_env("ollama", with_login), "OLLAMA_HOST"), None);
}

#[tokio::test]
async fn a_probe_that_times_out_is_ended() {
    let dir = tempfile::tempdir().unwrap();
    let started = dir.path().join("started");
    let finished = dir.path().join("finished");

    // The timeout leaves room for the shell to start; the sleep outlasts it.
    let (timeout_ms, sleep_s) = if cfg!(windows) { (10_000, 15) } else { (3_000, 5) };
    let result = if cfg!(windows) {
        let script = format!(
            "Set-Content -LiteralPath '{}' x; Start-Sleep {sleep_s}; Set-Content -LiteralPath '{}' x",
            started.display(),
            finished.display()
        );
        run_isolated_probe("powershell", &["-NoProfile", "-Command", &script], timeout_ms).await
    } else {
        let script = format!("echo x > \"$0\"; sleep {sleep_s}; echo x > \"$1\"");
        run_isolated_probe(
            "sh",
            &["-c", &script, started.to_str().unwrap(), finished.to_str().unwrap()],
            timeout_ms,
        )
        .await
    };

    assert_eq!(result, None);
    assert!(started.exists(), "the probe never started, so this proves nothing");
    tokio::time::sleep(Duration::from_secs(sleep_s + 2)).await;
    assert!(!finished.exists(), "the probe kept running after its timeout");
}

/// A Python to test with. `None` (with a message) when there is none; on a
/// macOS or Linux CI runner that is a failure.
fn python() -> Option<&'static str> {
    let names: &[&str] = if cfg!(windows) { &["python3", "python"] } else { &["python3"] };
    let found = names.iter().copied().find(|name| {
        std::process::Command::new(name)
            .args(["-c", "print(1)"])
            .output()
            .is_ok_and(|o| o.status.success())
    });
    match found {
        Some(name) => eprintln!(
            "python probe test running with {name} on {}/{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
        None => {
            assert!(
                cfg!(windows) || std::env::var_os("CI").is_none(),
                "python3 is required on macOS and Linux CI"
            );
            eprintln!("NOT RUN: no python3 here, so this Python probe test checked nothing");
        }
    }
    found
}

const MODULE: &str = "harness_probe_fixture";

/// A folder holding `<name>.py`, which writes `marker` when it is imported.
fn folder_with_module(name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    // Forward slashes are valid on every platform and need no escaping.
    let path = marker.to_string_lossy().replace('\\', "/");
    std::fs::write(
        dir.path().join(format!("{name}.py")),
        format!("open(r'{path}', 'w').write('imported')\n"),
    )
    .unwrap();
    (dir, marker)
}

/// Run Python directly in `folder`, keeping this process's environment.
fn run_in(python: &str, args: &[&str], folder: &std::path::Path, pythonpath: Option<&std::path::Path>) -> bool {
    let mut cmd = std::process::Command::new(python);
    cmd.args(args).current_dir(folder).env_remove("PYTHONSAFEPATH").env_remove("PYTHONPATH");
    if let Some(p) = pythonpath {
        cmd.env("PYTHONPATH", p);
    }
    cmd.output().unwrap().status.success()
}

/// `MODULE_INSTALLED_SCRIPT` with one part swapped out, for controls which show
/// that a test would notice if the script lost that part.
fn script_with(part: &str, instead: &str) -> String {
    assert_eq!(MODULE_INSTALLED_SCRIPT.matches(part).count(), 1, "the script changed: {part}");
    MODULE_INSTALLED_SCRIPT.replace(part, instead)
}

#[test]
fn module_lookup_answers_the_same_in_any_folder() {
    let Some(python) = python() else { return };
    for name in ["mlx_lm", MODULE] {
        let (dir, marker) = folder_with_module(name);
        let empty = tempfile::tempdir().unwrap();

        // Control: the fixture works when it is imported.
        let import = format!("import {name}; print('ok')");
        assert!(run_in(python, &["-c", &import], dir.path(), None));
        assert!(marker.exists(), "control: the fixture was not imported");
        std::fs::remove_file(&marker).unwrap();

        // Compared with an empty folder, so a really installed mlx_lm is fine.
        let here = run_in(python, &module_probe_args(name), dir.path(), None);
        let elsewhere = run_in(python, &module_probe_args(name), empty.path(), None);
        assert_eq!(here, elsewhere, "{name}: the answer depends on the folder");
        assert!(!marker.exists(), "{name}: the module was imported");
        if name == MODULE {
            assert!(!here, "{name} is not installed");
            // Control: the answer comes from the import path cleanup.
            let unfiltered = script_with("sys.path[:] =", "unused =");
            assert!(run_in(python, &["-c", &unfiltered, name], dir.path(), None));
        }
    }
}

#[test]
fn module_lookup_does_not_import_what_it_finds() {
    let Some(python) = python() else { return };
    let (dir, marker) = folder_with_module(MODULE);
    let empty = tempfile::tempdir().unwrap();
    // An absolute import path entry, so the module is found.
    assert!(run_in(python, &module_probe_args(MODULE), empty.path(), Some(dir.path())));
    assert!(!marker.exists(), "the module was imported");

    // Control: a script that imports instead does leave the marker.
    let importing = script_with("importlib.util.find_spec(sys.argv[1])", "__import__(sys.argv[1])");
    assert!(run_in(python, &["-c", &importing, MODULE], empty.path(), Some(dir.path())));
    assert!(marker.exists(), "control: an import was not noticed");
}

#[tokio::test]
async fn real_probe_does_not_pass_pythonpath_on() {
    let Some(python) = python() else { return };
    let (dir, marker) = folder_with_module(MODULE);
    let base = with(own_env(), "PYTHONPATH", dir.path().to_str().unwrap());
    let found = run_probe_with_env(python, &module_probe_args(MODULE), GENEROUS_MS, base).await;
    assert_eq!(found, None, "PYTHONPATH reached the probe");
    assert!(!marker.exists());
}

#[tokio::test]
async fn real_probe_reports_a_module_that_is_installed() {
    let Some(python) = python() else { return };
    let found = run_probe_with_env(python, &module_probe_args("wave"), GENEROUS_MS, own_env()).await;
    assert_eq!(found.as_deref(), Some("ok"));
    let missing = run_probe_with_env(python, &module_probe_args(MODULE), GENEROUS_MS, own_env()).await;
    assert_eq!(missing, None);
}

#[test]
fn a_name_with_a_separator_and_a_folder_are_not_programs() {
    let dir = tempfile::tempdir().unwrap();
    let os = std::env::consts::OS;
    let file = |name: &str| if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let env = with(Vec::new(), "PATH", dir.path().to_str().unwrap());

    // The file really is below the `PATH` folder.
    put(&dir.path().join("sub"), &file("tool"));
    assert_eq!(find_program("sub/tool", os, &env), None);

    std::fs::create_dir(dir.path().join(file("ollama"))).unwrap();
    assert_eq!(find_program("ollama", os, &env), None);
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_executed_does_not_hide_a_program_later_in_the_path() {
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(first.path().join("ollama"), "").unwrap();
    let program = put(second.path(), "ollama");
    let path = std::env::join_paths([first.path(), second.path()]).unwrap();
    let env = with(Vec::new(), "PATH", path.to_str().unwrap());
    assert_eq!(find_program("ollama", std::env::consts::OS, &env), Some(program));
}

#[tokio::test]
async fn free_memory_the_driver_cannot_say_is_unknown() {
    let _asked = answer_with(|program, _, _| (program == "nvidia-smi").then(|| "NVIDIA GeForce RTX 4060, 8192, [N/A], 551.0".into()));
    let dir = tempfile::tempdir().unwrap();
    let mem = detect_memory(&System::new(), &os("linux", "x86_64")).value;
    let found = detect_gpus_in(&os("linux", "x86_64"), &mem, dir.path()).await;
    let card = &found.value[0];
    assert_eq!((card.vram_total_gb, card.vram_free_gb, card.vram_free_known), (8.0, 0.0, false));
}

/// The Windows device list gives a size at most and no free memory.
#[tokio::test]
async fn the_windows_device_list_says_nothing_about_free_memory() {
    let _asked = answer_with(|program, _, _| {
        (program == "powershell")
            .then(|| "\"Name\",\"AdapterRAM\",\"DriverVersion\"\n\"AMD Radeon RX\",\"4293918720\",\"31.0\"\n\"Odd card\",\"\",\"1\"".into())
    });
    let dir = tempfile::tempdir().unwrap();
    let mem = detect_memory(&System::new(), &os("windows", "x86_64")).value;
    let found = detect_gpus_in(&os("windows", "x86_64"), &mem, dir.path()).await;
    let read: Vec<(f64, bool)> = found.value.iter().map(|g| (g.vram_total_gb, g.vram_free_known)).collect();
    assert_eq!(read, [(4.0, false), (0.0, false)]);
}

/// Every engine listed says what was seen, and none hands over a command.
#[tokio::test]
async fn engine_notes_name_a_site_in_words() {
    let _asked = answer_with(|_, _, _| None);
    let dir = tempfile::tempdir().unwrap();
    let (runtimes, _) = detect_runtimes_and_models(dir.path(), &os("macos", "aarch64")).await;
    for runtime in &runtimes {
        for bad in ["curl", "| sh", "http://", "https://"] {
            assert!(!runtime.note.contains(bad), "{}: {}", runtime.id, runtime.note);
        }
    }
    let mlx = runtimes.iter().find(|r| r.id == "mlx").unwrap();
    assert!(mlx.note.ends_with("TOOL does not download or install engines."), "{}", mlx.note);
}