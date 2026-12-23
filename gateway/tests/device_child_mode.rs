//! The hidden start mode of the Windows device check (#111), on the real
//! gateway binary, outside the sandbox. Elsewhere there is no such mode.
#![cfg(target_os = "windows")]

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn the_child_mode_prints_its_answer_and_does_nothing_else() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("cwd");
    let temp = root.path().join("temp");
    let data = root.path().join("data");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(&temp).unwrap();
    // Held by the test, so a gateway that started anyway could not serve.
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_harnessd"))
        .arg("__sandbox-device-probe")
        .current_dir(&cwd)
        .env("HARNESS_DATA_DIR", &data)
        .env("HARNESS_PORT", held.local_addr().unwrap().port().to_string())
        .env("LOCALAPPDATA", &data)
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The limit only makes a child that does not exit fail instead of hang.
    // It is generous: the first start of a new program can be slow.
    let until = Instant::now() + Duration::from_secs(180);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the child mode did not exit");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let (mut out, mut err) = (String::new(), String::new());
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();

    assert_eq!(status.code(), Some(0), "{out}{err}");
    assert_eq!(err, "");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    for (line, name) in lines.iter().zip(["nul_read", "nul_write", "mount_point_manager"]) {
        let answer = line.strip_prefix(&format!("HARNESS_DEVICE {name} ")).unwrap_or_else(|| panic!("{out}"));
        let is_error = answer.strip_prefix("err ").is_some_and(|code| code.parse::<u32>().is_ok());
        assert!(answer == "ok" || is_error, "{out}");
    }
    // Reading the settings creates the data folder and its token.
    assert!(!data.exists(), "settings were read");
    for dir in [&cwd, &temp] {
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0, "a file was written in {}", dir.display());
    }
}
