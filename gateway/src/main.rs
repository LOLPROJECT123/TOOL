mod agents;
mod auth;
mod api;
mod artifacts;
mod autocompact;
mod balances;
mod benchmark;
mod blackboard;
mod btw;
mod chat_branch;
mod chat_queue;
mod commands;
mod composer;
mod config;
mod context_view;
mod db;
mod decide;
mod detect;
mod durable;
mod egress;
mod engine_conformance;
mod engine_host;
mod engine_measure;
mod ensemble;
mod failure_mining;
mod fleet;
mod hands;
mod harness_engine;
mod images;
mod inbox;
mod library;
mod local_engines;
mod memory;
mod messaging;
mod lora_adapters;
mod model_downloads;
mod model_integrity;
mod model_picker;
mod notices;
mod offline;
mod packages;
mod page_rules;
mod phone_net;
mod plan_usage;
mod policy;
mod pr_feedback;
mod pricing;
mod principal;
mod privacy;
mod projects;
mod providers;
mod router;
mod runtime;
mod sandbox;
mod scheduled;
mod search;
mod skill_packs;
mod spend;
mod stops;
mod superbot;
mod temp_chat;
#[cfg(test)]
mod test_folders;
mod tools;
mod trace_log;
mod usage_meter;
mod usage_report;
mod voice;
mod workspace_collab;
mod worktrees;

use crate::agents::AgentState;
use crate::api::{build_router, settle_turns_cut_off_by_restart, AppState};
use crate::blackboard::BlackboardState;
use crate::config::GatewayConfig;
use crate::db::Database;
use crate::durable::DurableStore;
use crate::fleet::FleetState;
use crate::harness_engine::EngineRuntimeState;
use crate::local_engines::EcosystemState;
use crate::messaging::MessagingState;
use crate::offline::OfflineState;
use crate::pricing::PricingRegistry;
use crate::providers::SecretVault;
use crate::runtime::WarmPool;
use crate::superbot::SuperBotStore;
use crate::workspace_collab::CollabStore;
use std::sync::{Arc, RwLock};
use tracing_subscriber::{fmt, EnvFilter};

/// Pairing link for the web UI. The code is in the URL fragment, so the
/// browser never sends it in a request line, Referer or server log.
fn pair_url(bind: &str, code: &str) -> String {
    format!("http://{}/#pair={}", bind, code)
}

/// `harnessd pair`: print a new one-time pairing link (works while the
/// gateway is running; both use the same database).
fn run_pair_command() -> anyhow::Result<()> {
    let cfg = GatewayConfig::default();
    let db = Database::open(&cfg.db_path)?;
    let (code, _) = principal::mint_pairing_code(&db)?;
    println!("Open this link on this computer to sign in to Harness as the owner.");
    println!("It works once, within {} minutes:", principal::PAIRING_TTL_SECS / 60);
    println!("  {}", pair_url(&cfg.bind_addr(), &code));
    println!("(Using the Vite dev server? Open http://127.0.0.1:5173/#pair={} instead.)", code);
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    plan_usage::forward_if_requested();
    sandbox::device_probe::run_child_if_requested();
    if std::env::args().nth(1).as_deref() == Some("pair") {
        return run_pair_command();
    }
    fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .json()
        .init();

    let cfg = GatewayConfig::default();
    // The auth token may come from <data_dir>/auth-token rather than the
    // environment; register it so it is redacted from everything persisted.
    sandbox::register_secret_value(&cfg.auth_token);
    // Before any tool can run: undo sandbox permissions left by a previous
    // gateway process that did not shut down cleanly.
    sandbox::init_sandbox_cleanup(&cfg.data_dir);
    // Copies of the device checker left by a gateway that was killed.
    sandbox::device_probe::remove_leftovers_in_background();
    let db = Database::open(&cfg.db_path).map_err(|e| anyhow::anyhow!("TOOL didn't start: {e:#}"))?;
    // Chat runs live in memory (#55); a row still `running` is from a
    // gateway that stopped mid-reply.
    match db.fail_stale_running_sessions() {
        Ok(n) if n > 0 => tracing::warn!(sessions = n, "Marked chat runs interrupted by the last shutdown as failed"),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "Could not sweep stale running sessions"),
    }
    let durable = DurableStore::open(&cfg.db_path)?;
    let superbot = SuperBotStore::open(&cfg.db_path)?;
    let collab = CollabStore::open(&cfg.db_path)?;
    let pricing = PricingRegistry::new_with_defaults();
    // Pricing sync is opt-in (HARNESS_PRICING_SYNC=1): no phone-home on
    // startup by default. The builtin offline catalog is the fallback, and
    // POST /api/pricing/sync remains an explicit, authenticated user action.
    if cfg.pricing_sync_enabled {
        let pricing_bg = pricing.clone();
        let db_bg = db.clone();
        tokio::spawn(async move {
            tracing::info!(destination = "openrouter.ai", "Pricing sync enabled by operator; fetching live catalog (egress)");
            match pricing_bg.sync_unless_airplane(&db_bg).await {
                Ok(n) => tracing::info!(models = n, "Synced live model pricing catalog from OpenRouter"),
                Err(e) => tracing::warn!(error = %e, "Live pricing catalog sync skipped (offline fallback active)"),
            }
        });
    }

    let state = AppState {
        config: cfg.clone(),
        vault: SecretVault::default().noting_in(db.clone()),
        db,
        warm_pool: WarmPool::new(2),
        discovery: Arc::new(RwLock::new(None)),
        pricing,
        fleet: FleetState::default(),
        agents: AgentState::default(),
        messaging: MessagingState::default(),
        blackboard: BlackboardState::default(),
        offline: OfflineState::default(),
        engine: EngineRuntimeState::default(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, &cfg.auth_token)?,
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
        durable,
        superbot,
        ecosystem: EcosystemState::default(),
        collab,
    };

    let addr = cfg.bind_addr();
    // The root token is never printed. Scripts read it from the file; the
    // web UI pairs with a one-time code instead, printed here only on first
    // run (no browser signed in as the owner yet).
    let pair_code = principal::startup_pairing_code(&state.db)?;
    let bg_procs = state.bg_procs.clone();
    // #73: background commands of agents whose token expired (or was
    // revoked outside this process) are stopped within a few seconds.
    bg_procs.spawn_reaper(state.db.clone(), crate::sandbox::lifecycle::REAP_EVERY);
    settle_turns_cut_off_by_restart(&state);
    let db = state.db.clone();
    let council_db = state.db.clone();
    let (vault, discovery) = (state.vault.clone(), state.discovery.clone());
    let app = build_router(state);
    if cfg.auth_token_source == "generated" {
        eprintln!(
            "harnessd: created the owner token for scripts in {} (readable only by you; it is not shown here).",
            cfg.data_dir.join("auth-token").display()
        );
    }
    match pair_code {
        Some((code, _)) => eprintln!(
            "harnessd: to sign in from your browser, open {}  (works once, for {} minutes; run `harnessd pair` for a new link)",
            pair_url(&addr, &code),
            principal::PAIRING_TTL_SECS / 60
        ),
        None => eprintln!(
            "harnessd: a browser is already signed in as the owner. To sign in another browser, or again after losing the sign-in, run `harnessd pair`."
        ),
    }
    tracing::info!(
        bind = %addr,
        db = %cfg.db_path.display(),
        telemetry = cfg.telemetry_enabled,
        "harnessd gateway started (loopback-only)"
    );

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    // Saved keys are looked for only where that cannot make the system ask.
    vault.look_in_background(discovery);
    // Only now: a second start that cannot take the port changes nothing.
    if let Err(e) = router::strategist::fail_interrupted_steps(&db) {
        tracing::warn!(error = %e, "Could not sweep cut-off strategist steps");
    }
    // Only now, so a second start that fails on the port does not touch them. A
    // second gateway on another port with the same data folder does mark the
    // first one's reviews; each is still saved when it ends.
    ensemble::council_gate::mark_interrupted_at_start(&council_db);
    // The same for outside agents' runs that an earlier start left running.
    if let Err(e) = agents::runs::mark_interrupted_at_start(&council_db) {
        tracing::warn!(error = %e, "Could not mark the cut-off runs of outside agents");
    }
    voice::recording::sweep(&cfg.data_dir);
    scheduled::tick::start(db);
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(async {
            asked_to_stop().await;
            // Before the open connections are waited for, which may take long.
            stop_hands().await;
        })
        .await?;
    stop_hands().await;
    // Stop background commands and let them record their outcome in
    // GateLog. (If the gateway is killed instead, Windows ends them with
    // their job object and bwrap with --die-with-parent.)
    bg_procs.shutdown(std::time::Duration::from_secs(5)).await;
    engine_host::shutdown().await;
    Ok(())
}

/// Ctrl+C, or on Windows also the console window closing.
async fn asked_to_stop() {
    #[cfg(windows)]
    if let Ok(mut closed) = tokio::signal::windows::ctrl_close() {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = closed.recv() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// Ends computer control, if a session of it runs.
async fn stop_hands() {
    if tokio::task::spawn_blocking(hands::shutdown).await.is_err() {
        tracing::warn!("computer control: ending it failed");
    }
}
