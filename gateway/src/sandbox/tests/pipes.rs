//! `RunOptions::pipes`: standard input and output as live streams. The runs
//! use the OS sandbox and small programs every computer has: `sh` and `cat`,
//! or Windows PowerShell. The last tests drive the copying alone, on in-memory
//! streams and a paused clock.

use crate::sandbox::*;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::task::JoinHandle;

type Run = JoinHandle<std::result::Result<LaunchOutput, String>>;

/// Long enough for PowerShell to start on a loaded computer.
const LONG: Duration = Duration::from_secs(90);

/// Copies standard input to standard output as it arrives.
const COPY: &str = "$i=[Console]::OpenStandardInput(); $o=[Console]::OpenStandardOutput(); $b=[byte[]]::new(8192); \
                    while(($n=$i.Read($b,0,$b.Length)) -gt 0){$o.Write($b,0,$n); $o.Flush()}";

/// Writes standard output until it is ended.
const ENDLESS: &str = "$o=[Console]::OpenStandardOutput(); $b=[byte[]]::new(8192); while($true){$o.Write($b,0,$b.Length)}";

/// A test that does not finish fails instead of hanging.
async fn limited<T>(test: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(150), test).await.expect("the test did not finish in time")
}

fn tier(test: &str) -> Option<SandboxTier> {
    if real_sandbox_or_skip(test) {
        expected_os_tier_for_test()
    } else {
        None
    }
}

fn ws() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = std::fs::canonicalize(&ws).unwrap();
    #[cfg(target_os = "windows")]
    let ws = strip_verbatim_prefix(&ws);
    (dir, ws)
}

/// The script for `sh` on Linux and macOS, or for PowerShell on Windows.
fn script(sh: &str, powershell: &str) -> Vec<String> {
    if cfg!(target_os = "windows") {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let program = format!(r"{}\System32\WindowsPowerShell\v1.0\powershell.exe", root);
        vec![program, "-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), powershell.into()]
    } else {
        vec!["/bin/sh".into(), "-c".into(), sh.into()]
    }
}

fn mkdir(target: &std::path::Path) -> Vec<String> {
    let target = target.to_string_lossy().into_owned();
    if cfg!(target_os = "windows") {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        vec![format!(r"{}\System32\cmd.exe", root), "/C".into(), "mkdir".into(), target]
    } else {
        vec!["/bin/mkdir".into(), target]
    }
}

fn start(tier: SandboxTier, ws: PathBuf, parts: Vec<String>, o: RunOptions) -> Run {
    tokio::spawn(async move {
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        run_isolated_opts(&tier, &SandboxMode::WorkspaceWrite, &ws, &parts, &o).await
    })
}

fn connected(timeout: Duration) -> (RunOptions, DuplexStream, DuplexStream) {
    let (pipes, input, output) = Pipes::new();
    let mut o = RunOptions::new(timeout);
    o.pipes = Some(pipes);
    (o, input, output)
}

async fn finished(run: Run) -> LaunchOutput {
    run.await.unwrap().expect("launch")
}

async fn rest(output: &mut DuplexStream) -> Vec<u8> {
    let mut all = Vec::new();
    output.read_to_end(&mut all).await.unwrap();
    all
}

/// Returns once a write is refused: nothing reads the input any more.
async fn input_is_closed(input: &mut DuplexStream) {
    while input.write_all(b"x").await.is_ok() {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn bytes_go_both_ways_while_the_program_runs() {
    let Some(tier) = tier("bytes_go_both_ways_while_the_program_runs") else { return };
    limited(async {
        let (_d, ws) = ws();
        let (mut o, mut input, mut output) = connected(LONG);
        let tail = OutputTail::new(DEFAULT_MAX_OUTPUT);
        o.tail = Some(tail.clone());
        let run = start(tier, ws, script("exec cat", COPY), o);

        // Answered while the input is still open; not UTF-8.
        let first = b"hello \0\xff\xfe\x80\n".to_vec();
        input.write_all(&first).await.unwrap();
        let mut got = vec![0u8; first.len()];
        output.read_exact(&mut got).await.unwrap();
        assert_eq!(got, first);

        let big: Vec<u8> = (0..3 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        let sent = big.clone();
        let writer = tokio::spawn(async move {
            input.write_all(&sent).await.unwrap();
            input
        });
        let mut got = vec![0u8; big.len()];
        output.read_exact(&mut got).await.unwrap();
        assert!(got == big, "the bytes came back changed");
        drop(writer.await.unwrap());

        assert!(rest(&mut output).await.is_empty());
        let out = finished(run).await;
        assert_eq!(out.exit_code, Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stdout.is_empty(), "standard output was also kept: {} bytes", out.stdout.len());
        assert!(tail.stdout_bytes().is_empty(), "standard output was also kept in the tail");
    })
    .await;
}

#[tokio::test]
async fn end_of_input_is_seen_and_the_exit_code_is_kept() {
    let Some(tier) = tier("end_of_input_is_seen_and_the_exit_code_is_kept") else { return };
    limited(async {
        let (_d, ws) = ws();
        let (o, mut input, mut output) = connected(LONG);
        let run = start(tier, ws, script("cat; exit 7", &format!("{COPY}; exit 7")), o);
        input.write_all(b"abc").await.unwrap();
        input.shutdown().await.unwrap();
        assert_eq!(rest(&mut output).await, b"abc");
        let out = finished(run).await;
        assert_eq!(out.exit_code, Some(7), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(!out.timed_out && !out.cancelled, "{:?}", out);
    })
    .await;
}

#[tokio::test]
async fn without_a_connection_input_is_at_its_end_and_output_is_kept() {
    let Some(tier) = tier("without_a_connection_input_is_at_its_end_and_output_is_kept") else { return };
    limited(async {
        let (_d, ws) = ws();
        let parts = script("cat; echo end", &format!("{COPY}; [Console]::Out.WriteLine('end')"));
        let out = finished(start(tier, ws, parts, RunOptions::new(LONG))).await;
        assert_eq!(out.exit_code, Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "end");
    })
    .await;
}

#[tokio::test]
async fn without_an_os_sandbox_a_connected_run_is_refused() {
    limited(async {
        let (_d, ws) = ws();
        let marker = ws.join("ran");
        let (o, _input, mut output) = connected(LONG);
        assert!(!o.require_confinement, "the refusal must not depend on this");
        let r = start(SandboxTier::PolicyOnlyFallback, ws, mkdir(&marker), o).await.unwrap();
        assert!(r.as_ref().is_err_and(|e| e.contains("no OS sandbox")), "{:?}", r);
        assert!(!marker.exists(), "the command ran");
        assert!(rest(&mut output).await.is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_connection_serves_one_run() {
    let Some(tier) = tier("a_connection_serves_one_run") else { return };
    limited(async {
        let (_d, ws) = ws();
        let (o, input, _output) = connected(LONG);
        drop(input);
        let first = finished(start(tier.clone(), ws.clone(), script("exec cat", COPY), o.clone())).await;
        assert_eq!(first.exit_code, Some(0), "{}", String::from_utf8_lossy(&first.stderr));
        let marker = ws.join("ran_again");
        let second = start(tier, ws, mkdir(&marker), o).await.unwrap();
        assert!(second.as_ref().is_err_and(|e| e.contains("already used")), "{:?}", second);
        assert!(!marker.exists(), "the second command ran");
    })
    .await;
}

#[tokio::test]
async fn the_time_limit_ends_a_program_that_waits_for_input() {
    let Some(tier) = tier("the_time_limit_ends_a_program_that_waits_for_input") else { return };
    limited(async {
        let (_d, ws) = ws();
        let (o, mut input, mut output) = connected(Duration::from_secs(3));
        let out = finished(start(tier, ws, script("exec cat", COPY), o)).await;
        assert!(out.timed_out && !out.cancelled, "{:?}", out);
        assert!(rest(&mut output).await.is_empty());
        input_is_closed(&mut input).await;
    })
    .await;
}

#[tokio::test]
async fn cancel_ends_a_program_that_waits_for_input() {
    let Some(tier) = tier("cancel_ends_a_program_that_waits_for_input") else { return };
    limited(async {
        let (_d, ws) = ws();
        let (o, mut input, mut output) = connected(LONG);
        let cancel = o.cancel.clone();
        let run = start(tier, ws, script("echo ready; exec cat", &format!("[Console]::Out.WriteLine('ready'); {COPY}")), o);
        let mut byte = [0u8; 1];
        while byte[0] != b'\n' {
            output.read_exact(&mut byte).await.unwrap();
        }
        cancel.store(true, Ordering::SeqCst);
        let out = finished(run).await;
        assert!(out.cancelled && !out.timed_out, "{:?}", out);
        rest(&mut output).await;
        input_is_closed(&mut input).await;
    })
    .await;
}

#[tokio::test]
async fn the_time_limit_ends_a_program_whose_output_nobody_reads() {
    let Some(tier) = tier("the_time_limit_ends_a_program_whose_output_nobody_reads") else { return };
    limited(async {
        let (_d, ws) = ws();
        let (o, mut input, mut output) = connected(Duration::from_secs(3));
        let out = finished(start(tier, ws, script("exec yes", ENDLESS), o)).await;
        assert!(out.timed_out && !out.cancelled, "{:?}", out);
        // What was on its way, then the end of the stream.
        rest(&mut output).await;
        input_is_closed(&mut input).await;
    })
    .await;
}

#[tokio::test]
async fn cancel_ends_a_program_whose_output_nobody_reads() {
    let Some(tier) = tier("cancel_ends_a_program_whose_output_nobody_reads") else { return };
    limited(async {
        let (_d, ws) = ws();
        let (o, mut input, mut output) = connected(LONG);
        let cancel = o.cancel.clone();
        let run = start(tier, ws, script("exec yes", ENDLESS), o);
        let mut some = [0u8; 16];
        output.read_exact(&mut some).await.unwrap();
        cancel.store(true, Ordering::SeqCst);
        let out = finished(run).await;
        assert!(out.cancelled && !out.timed_out, "{:?}", out);
        rest(&mut output).await;
        input_is_closed(&mut input).await;
    })
    .await;
}

#[tokio::test]
async fn a_caller_that_stops_reading_does_not_hold_the_run() {
    let Some(tier) = tier("a_caller_that_stops_reading_does_not_hold_the_run") else { return };
    limited(async {
        let (_d, ws) = ws();
        let (o, _input, output) = connected(LONG);
        drop(output);
        // Far more than every buffer on the way holds.
        let writes = "$o=[Console]::OpenStandardOutput(); $b=[byte[]]::new(8192); for($i=0; $i -lt 500; $i++){$o.Write($b,0,$b.Length)}";
        let out = finished(start(tier, ws, script("head -c 4000000 /dev/zero", writes), o)).await;
        assert!(!out.timed_out && !out.cancelled, "{:?}", out);
    })
    .await;
}

#[tokio::test]
async fn standard_error_is_still_capped_and_in_the_result() {
    let Some(tier) = tier("standard_error_is_still_capped_and_in_the_result") else { return };
    limited(async {
        let (_d, ws) = ws();
        let (mut o, _input, mut output) = connected(LONG);
        o.max_output = 4096;
        let parts = script(
            "i=0; while [ $i -lt 2000 ]; do echo 0123456789012345678901234567890123456789 >&2; i=$((i+1)); done; echo out",
            "for($i=0; $i -lt 2000; $i++){[Console]::Error.WriteLine('0123456789012345678901234567890123456789')}; \
             [Console]::Out.WriteLine('out')",
        );
        let run = start(tier, ws, parts, o);
        assert_eq!(String::from_utf8_lossy(&rest(&mut output).await).trim(), "out");
        let out = finished(run).await;
        let errors = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.exit_code, Some(0), "{errors}");
        assert!(errors.contains("earlier bytes not kept"), "{errors}");
        assert!(errors.contains("0123456789012345678901234567890123456789"), "{errors}");
        assert!(out.stderr.len() < 20_000, "{} bytes kept", out.stderr.len());
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_end_is_signalled_only_when_it_is_confirmed() {
    limited(async {
        for confirmed in [true, false] {
            let (o, _input, _output) = connected(LONG);
            let (mut started, over) = o.pipes.as_ref().unwrap().signals();
            assert!(started.try_recv().is_err(), "signalled before anything was started");
            let ends = take_ends(&o).unwrap().unwrap();
            let (stdin, _stdin_end) = tokio::io::duplex(1024);
            let (_stdout_end, stdout) = tokio::io::duplex(1024);
            let mut carried = Carrying::start(&tokio::runtime::Handle::current(), ends, stdin, stdout);
            started.await.expect("the launch was not signalled");
            carried.ended(confirmed);
            carried.finish(false);
            assert_eq!(over.await.is_ok(), confirmed);
        }
    })
    .await;
}

#[tokio::test]
async fn a_program_that_ends_by_itself_is_signalled_as_ended() {
    let Some(tier) = tier("a_program_that_ends_by_itself_is_signalled_as_ended") else { return };
    limited(async {
        let (_d, ws) = ws();
        let (o, _input, _output) = connected(LONG);
        let (started, over) = o.pipes.as_ref().unwrap().signals();
        let out = finished(start(tier, ws, script("exit 0", "exit 0"), o)).await;
        assert!(!out.timed_out && !out.cancelled, "{:?}", out);
        started.await.expect("the launch was not signalled");
        over.await.expect("the end was not signalled");
    })
    .await;
}

#[tokio::test]
async fn a_refused_run_sends_neither_signal() {
    limited(async {
        let (_d, ws) = ws();
        let marker = ws.join("ran");
        let (o, _input, _output) = connected(LONG);
        let (started, over) = o.pipes.as_ref().unwrap().signals();
        let r = start(SandboxTier::PolicyOnlyFallback, ws, mkdir(&marker), o).await.unwrap();
        assert!(r.is_err(), "{:?}", r);
        assert!(started.await.is_err() && over.await.is_err());
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn output_still_held_open_after_the_end_is_closed() {
    limited(async {
        let (mut holder, from) = tokio::io::duplex(1024);
        let (to, mut caller) = tokio::io::duplex(1024);
        let (ended, told) = tokio::sync::oneshot::channel();
        tokio::spawn(carry_output(from, to, told));
        holder.write_all(b"last").await.unwrap();
        ended.send(()).unwrap();
        assert_eq!(rest(&mut caller).await, b"last");
        drop(holder);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn output_written_without_end_after_the_end_is_limited() {
    limited(async {
        let (mut holder, from) = tokio::io::duplex(8192);
        let (to, mut caller) = tokio::io::duplex(8192);
        let (ended, told) = tokio::sync::oneshot::channel();
        tokio::spawn(carry_output(from, to, told));
        tokio::spawn(async move { while holder.write_all(&[7u8; 8192]).await.is_ok() {} });
        ended.send(()).unwrap();
        let mut got = 0;
        let mut chunk = vec![0u8; 8192];
        loop {
            let n = caller.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            got += n;
            assert!(got <= AFTER_END_BYTES + 1024 * 1024, "the stream did not end");
        }
        assert!(got >= AFTER_END_BYTES, "{got}");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_does_not_read_makes_the_program_wait() {
    limited(async {
        let (mut program, from) = tokio::io::duplex(1024);
        let (to, caller) = tokio::io::duplex(1024);
        let (_ended, told) = tokio::sync::oneshot::channel();
        tokio::spawn(carry_output(from, to, told));
        let much = vec![0u8; 1024 * 1024];
        let written = tokio::time::timeout(Duration::from_secs(5), program.write_all(&much)).await;
        assert!(written.is_err(), "more was taken than the streams hold");
        // With the caller gone, the program's write fails.
        drop(caller);
        assert!(program.write_all(&much).await.is_err());
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_run_that_is_stopped_closes_both_streams() {
    limited(async {
        let (o, mut input, mut output) = connected(LONG);
        let ends = take_ends(&o).unwrap().unwrap();
        // The program's side stays open throughout.
        let (stdin, _stdin_end) = tokio::io::duplex(1024);
        let (_stdout_end, stdout) = tokio::io::duplex(1024);
        let carried = Carrying::start(&tokio::runtime::Handle::current(), ends, stdin, stdout);
        let stopped = tokio::time::Instant::now();
        carried.finish(true);
        assert!(rest(&mut output).await.is_empty());
        input_is_closed(&mut input).await;
        // At once: the wait after a normal end is not for a stopped run.
        assert_eq!(stopped.elapsed(), Duration::ZERO);
    })
    .await;
}
