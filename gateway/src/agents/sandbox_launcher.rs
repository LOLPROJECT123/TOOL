//! Starts an outside agent program for the run manager (#31), in the OS
//! sandbox and never without one.
//!
//! The program's standard error can hold the task's text. It is capped, never
//! stored, and only its size is logged.
#![cfg_attr(not(test), allow(dead_code))] // Nothing starts an agent until the routes exist.

use crate::agents::run_manager::{Ending, Launched, Launcher};
use crate::sandbox::{
    run_isolated_opts, LaunchOutput, Pipes, RunOptions, SandboxMode, SandboxTier,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

/// Added to the run's time limit. The channel keeps the limit itself; this is
/// a second bound, should the end it asks for not come.
const MARGIN: Duration = Duration::from_secs(30);
/// Standard error kept while the program runs.
const MOST_ERROR_BYTES: usize = 64 * 1024;
const NO_PROGRAM: &str = "Not run: the program was not found.";
const NOT_STARTED: &str = "Not run: the program was not started.";

/// One prepared program.
pub struct SandboxLauncher {
    pub tier: SandboxTier,
    pub mode: SandboxMode,
    pub workspace: PathBuf,
    /// A home folder the gateway made (`agent_home_dir`).
    pub home: PathBuf,
    /// The program, by its full path, then its arguments.
    pub argv: Vec<String>,
    /// The time limit of the run.
    pub limit: Duration,
}

/// Asks the run to stop when dropped, unless disarmed.
struct StopOnDrop(Option<Arc<AtomicBool>>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if let Some(cancel) = &self.0 {
            cancel.store(true, Ordering::SeqCst);
        }
    }
}

/// What the run manager is told. `code`: `None` when the run gave no result;
/// `confirmed`: the sandbox signalled that all of it has ended.
fn ending(code: Option<Option<i32>>, confirmed: bool) -> Ending {
    match code {
        Some(code) if confirmed => Ending::Exited(code),
        _ => Ending::Unconfirmed,
    }
}

impl SandboxLauncher {
    /// `launch`. `over` is told, once the run has returned and whoever is still
    /// waiting, whether it was stopped. For tests.
    async fn launch_telling(self, over: Option<oneshot::Sender<bool>>) -> Result<Launched, String> {
        // The sandbox starts a launcher of its own first, which would count
        // as started, so a program that is not there is refused here.
        let program = self.argv.first().map(Path::new);
        if !program.is_some_and(|program| program.is_absolute() && program.is_file()) {
            return Err(NO_PROGRAM.into());
        }
        let (pipes, input, output) = Pipes::new();
        let (started, confirmed) = pipes.signals();
        let mut opts = RunOptions::new(self.limit.saturating_add(MARGIN));
        opts.require_confinement = true;
        opts.exact_args = true;
        opts.home = Some(self.home);
        opts.max_output = MOST_ERROR_BYTES;
        opts.pipes = Some(pipes);
        let cancel = opts.cancel.clone();
        // Until the program is handed over: dropping this future ends it.
        let mut starting = StopOnDrop(Some(cancel.clone()));
        let (tier, mode, workspace, argv) = (self.tier, self.mode, self.workspace, self.argv);
        let run = tokio::spawn(async move {
            let parts: Vec<&str> = argv.iter().map(String::as_str).collect();
            let result = run_isolated_opts(&tier, &mode, &workspace, &parts, &opts).await;
            if let Some(over) = over {
                let _ = over.send(result.as_ref().is_ok_and(|out| out.cancelled));
            }
            result
        });
        let run = match started.await {
            Ok(()) => Some(run),
            Err(_) => match run.await {
                Ok(Err(why)) => return Err(why),
                Ok(Ok(_)) => return Err(NOT_STARTED.into()),
                // The run panicked: not known to have started nothing.
                Err(_) => None,
            },
        };
        let (end, asked) = oneshot::channel::<()>();
        tokio::spawn(async move {
            // Sent or dropped, it asks for the end.
            let _ = asked.await;
            cancel.store(true, Ordering::SeqCst);
        });
        starting.0 = None;
        Ok(Launched {
            output: Box::new(output),
            input: Box::new(input),
            end,
            ended: Box::pin(ended(run, confirmed)),
        })
    }
}

async fn ended(
    run: Option<tokio::task::JoinHandle<Result<LaunchOutput, String>>>,
    mut confirmed: oneshot::Receiver<()>,
) -> Ending {
    let result = match run {
        Some(run) => run.await.ok().and_then(Result::ok),
        None => None,
    };
    if let Some(out) = &result {
        tracing::debug!(
            error_bytes = out.stderr.len(),
            "An outside agent's program has ended."
        );
    }
    // The signal is sent, if at all, before the run returns.
    ending(
        result.map(|out| out.exit_code),
        confirmed.try_recv().is_ok(),
    )
}

impl Launcher for SandboxLauncher {
    async fn launch(self) -> Result<Launched, String> {
        self.launch_telling(None).await
    }
}

#[cfg(test)]
mod tests;
