//! Discovery probes: neutral folder, scrubbed environment, timeouts, and the
//! module lookup. None of these change the test process's folder or environment.

use super::*;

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

    let ollama = probe_env("ollama", base.clone());
    assert_eq!(value(&ollama, "OLLAMA_HOST"), Some("127.0.0.1:11500"));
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
