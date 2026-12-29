//! PowerShell in the AppContainer: it does not start in the project, and a
//! line says so.

use super::win_appcontainer::new_run_name;
use super::*;
use std::time::Duration;

/// A workspace whose name a script must not have to quote.
const ODD: &str = "w s'[x]$y";

/// `parts` in a sandboxed run, in the folder `ODD` of `dir`.
fn run(dir: &Path, parts: &[&str]) -> LaunchOutput {
    run_in(dir, ODD, &[], parts)
}

/// `parts` in a sandboxed run, in the folder `name` of `dir`, with `env`.
fn run_in(dir: &Path, name: &str, env: &[(&str, &str)], parts: &[&str]) -> LaunchOutput {
    let ws = dir.join(name);
    std::fs::create_dir_all(&ws).unwrap();
    let ws = strip_verbatim_prefix(&std::fs::canonicalize(&ws).unwrap());
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut opts = RunOptions::new(Duration::from_secs(60));
    opts.home = Some(agent_home_dir(&data, "powershell-folder").unwrap());
    opts.env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    launch_in_appcontainer_opts(&dir.join("journal"), &new_run_name(), &SandboxMode::WorkspaceWrite, &ws, parts, &opts)
        .expect("launch")
}

fn powershell(dir: &Path, script: &str) -> LaunchOutput {
    run(dir, &["powershell", "-NoProfile", "-NonInteractive", "-Command", script])
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// How often the line is in what the command's caller reads.
fn said(out: &LaunchOutput) -> usize {
    text(&out.stderr).matches(POWERSHELL_FOLDER_NOTE).count()
}

#[test]
fn powershell_starts_outside_the_project() {
    let dir = tempfile::tempdir().unwrap();
    // No command of a module: some can be missing in the sandbox.
    let script = "'LOCATION=' + $ExecutionContext.SessionState.Path.CurrentLocation.ProviderPath; \
                  'PROCESS=' + [Environment]::CurrentDirectory; \
                  try { [IO.File]::WriteAllText($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath('rel.txt'), 'x'); 'WROTE' } \
                  catch { 'NOT_WRITTEN' }; \
                  [IO.File]::WriteAllText([Environment]::CurrentDirectory + '\\own.txt', 'x'); \
                  cmd.exe /d /c cd";
    let out = powershell(dir.path(), script);
    let printed = text(&out.stdout);
    // For the record, whatever it turns out to be.
    println!("POWERSHELL_FOLDER {printed} {}", text(&out.stderr));
    let location = printed.lines().find_map(|l| l.strip_prefix("LOCATION=")).unwrap_or_else(|| panic!("{printed}"));
    assert!(!location.trim_end_matches('\\').ends_with(ODD), "{printed}");
    assert!(!dir.path().join(ODD).join("rel.txt").exists(), "a relative path reached the project");
    assert!(dir.path().join(ODD).join("own.txt").exists(), "a full path from the process folder: {printed}");
}

#[test]
fn the_line_comes_with_powershell_only_and_changes_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let out = powershell(dir.path(), "'ran'; exit 3");
    assert_eq!((out.exit_code, text(&out.stdout).trim()), (Some(3), "ran"));
    assert_eq!(said(&out), 1, "{}", text(&out.stderr));

    let out = run(dir.path(), &["cmd.exe", "/d", "/c", "cd"]);
    assert_eq!(out.exit_code, Some(0), "control: cmd ran");
    assert_eq!(said(&out), 0, "{}", text(&out.stderr));
    let out = run(dir.path(), &["git", "--version"]);
    assert_eq!(said(&out), 0, "{}", text(&out.stderr));
}

#[test]
fn powershell_is_known_by_its_file_name() {
    for name in [r"C:\x\powershell.exe", r"C:\x\PowerShell.EXE", r"C:\x\pwsh.exe"] {
        assert!(is_powershell(Path::new(name)), "{name}");
    }
    for name in [r"C:\x\cmd.exe", r"C:\x\git.exe", r"C:\x\powershell_ise.exe", r"C:\powershell\node.exe"] {
        assert!(!is_powershell(Path::new(name)), "{name}");
    }
}

/// Only records what a drive of the process folder does here; nothing is
/// claimed about it yet.
#[test]
fn record_what_a_drive_of_the_process_folder_does() {
    let dir = tempfile::tempdir().unwrap();
    let script = "try { $null = New-PSDrive -Name W -PSProvider FileSystem -Root ([Environment]::CurrentDirectory) -ErrorAction Stop; \
                  Set-Location -LiteralPath W:\\ -ErrorAction Stop; 'LOCATION=' + (Get-Location).Path; \
                  Set-Content -LiteralPath drive.txt -Value x -ErrorAction Stop; 'WROTE'; cmd.exe /d /c cd } \
                  catch { 'FAILED=' + $_ }";
    let out = powershell(dir.path(), script);
    let written = dir.path().join(ODD).join("drive.txt").exists();
    println!("PSDRIVE written_in_the_project={written} {} {}", text(&out.stdout), text(&out.stderr));
}

/// Only records where PowerShell is for a plain folder name and for `ODD`,
/// with and without `-NonInteractive`.
#[test]
fn record_where_powershell_is_for_each_kind_of_name() {
    for name in ["ws", ODD] {
        for extra in [&[][..], &["-NonInteractive"][..]] {
            let dir = tempfile::tempdir().unwrap();
            let mut parts = vec!["powershell", "-NoProfile"];
            parts.extend_from_slice(extra);
            parts.extend_from_slice(&["-Command", "$ExecutionContext.SessionState.Path.CurrentLocation.ProviderPath; $PSHOME"]);
            let out = run_in(dir.path(), name, &[], &parts);
            println!("POWERSHELL_LOCATION name={name} {extra:?}: {} {}", text(&out.stdout), text(&out.stderr));
        }
    }
}

/// A program a script starts by name, with `&` and its path, or in a pipe
/// does not run here: this turns red when that changes, and the line and the
/// docs then have to change with it. The rest is printed.
#[test]
fn a_program_a_script_starts_by_name_path_or_pipe_does_not_run() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("ws")).unwrap();
    let ws = strip_verbatim_prefix(&std::fs::canonicalize(dir.path().join("ws")).unwrap());
    let file = ws.join("child.txt").to_string_lossy().into_owned();
    let script = "$LASTEXITCODE = 'none'; cmd.exe /d /c 'exit 7'; 'EXIT=' + $LASTEXITCODE; \
                  cmd.exe /d /c 'echo x>\"%TRIAL_FILE%\"'; 'WRITE_EXIT=' + $LASTEXITCODE; \
                  $said = cmd.exe /d /c 'echo from-cmd'; 'CAPTURED=' + $said; \
                  $name = hostname.exe; 'HOSTNAME_EXIT=' + $LASTEXITCODE + ' HOSTNAME_LENGTH=' + \"$name\".Length; \
                  cmd.exe /d /c 'echo direct-from-cmd'; \
                  try { & \"$env:SystemRoot\\System32\\cmd.exe\" /d /c 'echo x>\"%TRIAL_FILE%.path\"' } catch { 'PATH_THREW' }; \
                  try { $null = cmd.exe /d /c 'echo x>\"%TRIAL_FILE%.pipe\"' | ForEach-Object { $_ } } catch { 'PIPE_THREW' }; \
                  [IO.File]::WriteAllText($env:TRIAL_FILE + '.own', 'x'); 'END'";
    let out = run_in(
        dir.path(),
        "ws",
        &[("TRIAL_FILE", file.as_str())],
        &["powershell", "-NoProfile", "-NonInteractive", "-Command", script],
    );
    println!(
        "POWERSHELL_CHILD exit={:?} file_written={}\n--- stdout\n{}\n--- stderr\n{}",
        out.exit_code,
        ws.join("child.txt").exists(),
        text(&out.stdout),
        text(&out.stderr)
    );
    // Control: outside the sandbox the same script does leave the file.
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("child.txt");
    let done = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("TRIAL_FILE", &outside_file)
        .current_dir(outside.path())
        .output()
        .unwrap();
    for name in ["child.txt", "child.txt.path", "child.txt.pipe"] {
        assert!(outside.path().join(name).exists(), "control: outside the sandbox {name} is written: {}", text(&done.stderr));
    }
    // Controls: the script ran to its end and could write where the program
    // was to write.
    assert!(text(&out.stdout).contains("END"), "control: the script ran");
    assert!(ws.join("child.txt.own").exists(), "control: the folder can be written");
    assert!(!ws.join("child.txt").exists(), "a program started by name ran");
    assert!(!text(&out.stdout).contains("EXIT=7"), "a program started by name ran");
    assert!(!ws.join("child.txt.path").exists(), "a program started with & and its path ran");
    assert!(!ws.join("child.txt.pipe").exists(), "a program started in a pipe ran");
}

/// `script` in `dir`'s folder `ws`, told the file a program is to write
/// (`TRIAL_FILE`) and the folder (`TRIAL_DIR`). Returns that file too.
fn run_starting(dir: &Path, script: &str) -> (LaunchOutput, PathBuf) {
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let ws = strip_verbatim_prefix(&std::fs::canonicalize(dir.join("ws")).unwrap());
    let file = ws.join("child.txt");
    let file_s = file.to_string_lossy().into_owned();
    let folder = ws.to_string_lossy().into_owned();
    let out = run_in(
        dir,
        "ws",
        &[("TRIAL_FILE", file_s.as_str()), ("TRIAL_DIR", folder.as_str())],
        &["powershell", "-NoProfile", "-NonInteractive", "-Command", script],
    );
    (out, file)
}

/// The way the line and the docs name for a script: the program runs, and
/// its exit code comes back. It needs no command of a module.
#[test]
fn dotnet_process_start_runs_a_program_and_gives_its_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let script = "$i = [Diagnostics.ProcessStartInfo]::new($env:SystemRoot + '\\System32\\cmd.exe', '/d /c echo x>\"%TRIAL_FILE%\" & exit 7'); \
                  $i.UseShellExecute = $false; $i.WorkingDirectory = $env:TRIAL_DIR; \
                  $p = [Diagnostics.Process]::Start($i); $p.WaitForExit(); 'PROCESS_EXIT=' + $p.ExitCode";
    let (out, file) = run_starting(dir.path(), script);
    assert!(file.exists(), "the program did not run: {}", text(&out.stderr));
    assert!(text(&out.stdout).contains("PROCESS_EXIT=7"), "{}{}", text(&out.stdout), text(&out.stderr));
}

/// `Start-Process` is named for where PowerShell has it: there it runs the
/// program and gives its exit code.
#[test]
fn start_process_runs_a_program_where_powershell_has_it() {
    let dir = tempfile::tempdir().unwrap();
    let script = "try { $p = Start-Process -FilePath \"$env:SystemRoot\\System32\\cmd.exe\" \
                  -ArgumentList '/d /c echo x>\"%TRIAL_FILE%\" & exit 7' \
                  -NoNewWindow -Wait -PassThru -WorkingDirectory $env:TRIAL_DIR; 'PROCESS_EXIT=' + $p.ExitCode } \
                  catch [System.Management.Automation.CommandNotFoundException] { 'NO_START_PROCESS' }";
    let (out, file) = run_starting(dir.path(), script);
    if text(&out.stdout).contains("NO_START_PROCESS") {
        println!("POWERSHELL_START_PROCESS is not a command of the sandboxed PowerShell here");
        assert!(
            POWERSHELL_FOLDER_NOTE.contains("where it has Start-Process"),
            "the line promises a command that is not there"
        );
        return;
    }
    assert!(file.exists(), "the program did not run: {}", text(&out.stderr));
    assert!(text(&out.stdout).contains("PROCESS_EXIT=7"), "{}{}", text(&out.stdout), text(&out.stderr));
}

/// Only records: which commands of PowerShell's modules the sandboxed
/// PowerShell has, the folders it looks for modules in, and what loading says;
/// as it is, and told to look in Windows PowerShell's own module folder.
#[test]
fn record_which_module_commands_powershell_has() {
    let script = "'PSHOME=' + $PSHOME; 'AUTOLOAD=' + $PSModuleAutoLoadingPreference; \
                  foreach ($d in ($env:PSModulePath -split ';')) { \
                  'ENTRY=' + $d + ' there=' + [IO.Directory]::Exists($d) + ' modules=' + \
                  $(try { [IO.Directory]::GetDirectories($d).Length } catch { 'not listed' }) }; \
                  foreach ($n in 'Get-Location', 'Start-Process', 'New-PSDrive', 'Out-String') { \
                  $n + '=' + [bool]$ExecutionContext.InvokeCommand.GetCommand($n, 'All') }; \
                  foreach ($m in 'Microsoft.PowerShell.Management', 'Microsoft.PowerShell.Utility') { \
                  try { Import-Module $m -ErrorAction Stop; 'IMPORT ' + $m + ' done' } \
                  catch { 'IMPORT ' + $m + ' failed: ' + $_.FullyQualifiedErrorId + ' ' + $_.Exception.Message } }";
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let own = format!(r"{system}\System32\WindowsPowerShell\v1.0\Modules");
    for (label, env) in [("as it is", vec![]), ("own module folder", vec![("PSModulePath", own.as_str())])] {
        let dir = tempfile::tempdir().unwrap();
        let out = run_in(dir.path(), "ws", &env, &["powershell", "-NoProfile", "-NonInteractive", "-Command", script]);
        println!(
            "POWERSHELL_MODULES {label}: exit={:?} timed_out={}\n--- stdout\n{}\n--- stderr\n{}",
            out.exit_code,
            out.timed_out,
            text(&out.stdout),
            text(&out.stderr)
        );
    }
}

/// Only records, and judges nothing: whether a program starts after the
/// script moved elsewhere first, and through `[Diagnostics.Process]`. Each
/// way is a run of its own.
#[test]
fn record_the_ways_a_script_could_start_a_program() {
    // Starts cmd by name; it writes a file by a full path and prints a line,
    // once straight out and once into a variable.
    const BY_NAME: &str = "cmd.exe /d /c 'echo x>\"%TRIAL_FILE%\"'; 'EXIT=' + $LASTEXITCODE; \
                           cmd.exe /d /c 'echo straight-from-cmd'; \
                           $said = cmd.exe /d /c 'echo from-cmd'; 'CAPTURED=' + $said";
    const BY_PROCESS: &str = "$i = [Diagnostics.ProcessStartInfo]::new('cmd.exe', '/d /c echo x>\"%TRIAL_FILE%\" & echo straight-from-cmd'); \
                              $i.UseShellExecute = $false; $i.WorkingDirectory = $env:TRIAL_DIR; \
                              $p = [Diagnostics.Process]::Start($i); $p.WaitForExit(); 'EXIT=' + $p.ExitCode";
    let ways = [
        (
            "a drive of the process folder",
            "$null = New-PSDrive -Name W -PSProvider FileSystem -Root ([Environment]::CurrentDirectory); Set-Location -LiteralPath W:\\",
            BY_NAME,
        ),
        ("the project's full path", "Set-Location -LiteralPath $env:TRIAL_DIR", BY_NAME),
        ("Process.Start", "$null = 0", BY_PROCESS),
        ("the sandbox's TEMP", "Set-Location -LiteralPath $env:TEMP", BY_NAME),
    ];
    for (way, first, start) in ways {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ws")).unwrap();
        let ws = strip_verbatim_prefix(&std::fs::canonicalize(dir.path().join("ws")).unwrap());
        let file = ws.join("child.txt").to_string_lossy().into_owned();
        let folder = ws.to_string_lossy().into_owned();
        // Every error of the run, whole, whether or not it stopped the script.
        let script = format!(
            "$LASTEXITCODE = 'none'; $Error.Clear(); \
             try {{ {first} }} catch {{ 'FIRST_THREW' }}; 'AT=' + $ExecutionContext.SessionState.Path.CurrentLocation.Path; 'TEMP=' + $env:TEMP; \
             try {{ {start} }} catch {{ 'START_THREW' }}; \
             foreach ($e in @($Error)) {{ 'ERROR: ' + $e.FullyQualifiedErrorId + ' ' + $e.Exception.ToString() }}; 'END'"
        );
        let out = run_in(
            dir.path(),
            "ws",
            &[("TRIAL_FILE", file.as_str()), ("TRIAL_DIR", folder.as_str())],
            &["powershell", "-NoProfile", "-NonInteractive", "-Command", &script],
        );
        println!(
            "POWERSHELL_WAY {way}: exit={:?} timed_out={} file_written={}\n--- stdout\n{}\n--- stderr\n{}",
            out.exit_code,
            out.timed_out,
            ws.join("child.txt").exists(),
            text(&out.stdout),
            text(&out.stderr)
        );
    }
}
