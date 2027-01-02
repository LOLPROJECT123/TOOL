use crate::agents::AgentState;
use crate::agents::sessions::{
    is_terminal_event, session_status, Attachment, CancelOutcome, Cursor, Frame, RunHub,
    RunSnapshot, RunState,
};
use crate::blackboard::{BlackboardState, CreateInviteReq, EditBoardReq};
use crate::config::GatewayConfig;
use crate::db::{Database, UsageRecord};
use crate::detect::{discover_system, SystemDiscoveryReport};
use crate::egress::{check_egress, run_egress_red_team_suite, EgressCheckRequest};
use crate::ensemble::{run_team_project, TeamProjectRequest};
use crate::fleet::FleetState;
use crate::messaging::{
    channel_list, handle_inbound_message, InboundTextRequest, MessagingState,
};
use crate::offline::OfflineState;
use crate::packages::run_security_audit;
use crate::policy::{evaluate_high_stakes_policy, HighStakesCheckRequest};
use crate::providers::{generate_completion, Declined, GenerationRequest, SecretVault};
use crate::runtime::{
    available_runtime_adapters, WarmPool,
};
#[cfg(test)] // non-test callers go through crate::tools (#63)
use crate::sandbox::{execute_sandboxed_tool, ToolExecRequest};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::sse::{Event as SseEvent, KeepAlive, Sse},
    response::IntoResponse,
    routing::{delete, get, post},
    Json, Router,
};
use std::convert::Infallible;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};
use axum::http::{header, HeaderValue, Method};
use tower_http::cors::CorsLayer;
use uuid::Uuid;

mod bot_handoff;
mod cascade;
pub(crate) mod code_verify;
#[cfg(test)]
mod bot_turn_checks_tests;
#[cfg(test)]
mod bot_turn_tests;
mod context;
#[cfg(test)]
mod context_tests;
mod phone;
#[cfg(test)]
pub(crate) use phone::device_routes as phone_device_routes;
#[cfg(test)]
mod reply_wait_tests;
#[cfg(test)]
mod shortened_tests;
#[cfg(test)]
mod airplane_tests;
#[cfg(test)]
mod spend_tests;
#[cfg(test)]
mod turn_status_tests;
mod anthropic_v1;
mod openai_v1;
mod v1_provider;
use openai_v1::{openai_v1_chat_completions, openai_v1_models};

#[derive(Clone)]
pub struct AppState {
    pub config: GatewayConfig,
    pub db: Database,
    pub vault: SecretVault,
    pub warm_pool: WarmPool,
    pub discovery: Arc<RwLock<Option<SystemDiscoveryReport>>>,
    pub pricing: crate::pricing::PricingRegistry,
    pub fleet: FleetState,
    pub agents: AgentState,
    pub messaging: MessagingState,
    pub blackboard: BlackboardState,
    pub offline: OfflineState,
    pub engine: crate::harness_engine::EngineRuntimeState,
    pub durable: crate::durable::DurableStore,
    pub superbot: crate::superbot::SuperBotStore,
    pub ecosystem: crate::local_engines::EcosystemState,
    pub collab: crate::workspace_collab::CollabStore,
    pub inbox: crate::inbox::InboxState,
    /// Background commands (`sandbox::lifecycle`).
    pub bg_procs: crate::sandbox::lifecycle::BgProcessManager,
}

pub fn build_router(state: AppState) -> Router {
    // CORS: only this machine's own UI origins (gateway-served UI and the
    // Vite dev server). Any other website gets no CORS grant, and the auth
    // middleware additionally rejects foreign-Origin state-changing calls.
    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("http://127.0.0.1:7700"),
            HeaderValue::from_static("http://localhost:7700"),
            HeaderValue::from_static("http://127.0.0.1:5173"),
            HeaderValue::from_static("http://localhost:5173"),
        ])
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::HeaderName::from_static("x-harness-token"), header::HeaderName::from_static("x-harness-bootstrap")]);

    let api = Router::new()
        .route("/auth/bootstrap", get(crate::auth::auth_bootstrap))
        // Server-derived identity: pairing, agent tokens, revocation.
        .merge(crate::principal::routes())
        // Background commands (#73): spawn, list, stop.
        .merge(crate::sandbox::lifecycle::routes())
        // Windows sandbox device check (#111): owner only.
        .merge(crate::sandbox::device_probe::routes())
        // External agent backends (#77, availability only).
        .merge(crate::agents::external::routes())
        // OpenSpec change folders (#40): owner-only, approval before "applied".
        .merge(crate::workspace_collab::openspec::routes())
        .merge(crate::ensemble::council_gate::routes())
        // Curated memory notes (#35): owner review before any prompt use.
        .merge(crate::memory::curated::routes())
        // One worktree per agent token, advisory device claims (#32).
        .merge(crate::worktrees::agent_lifecycle::routes())
        // Egress credential proxy, manifest and handoff file list (#37).
        .merge(crate::egress::cred_proxy::routes())
        // PR feedback router (#38): owner only, drafts only.
        .merge(crate::pr_feedback::routes())
        // Agent passport attenuation, revocation, and replay-safe redemption (#27): owner only.
        .merge(crate::policy::passport::routes())
        // Messages between the agents of one chat (#33).
        .merge(crate::agents::team::routes())
        // The same functions as MCP tools (#33).
        .merge(crate::agents::mcp::routes())
        // Files an agent says it is working on (#33).
        .merge(crate::agents::file_claims::routes())
        // Phone approvals and inbox lanes (#45, #54).
        .merge(phone::routes())
        // Spend caps, price rows, utility slots, Pareto suggestion (#71).
        .merge(crate::spend::routes::routes())
        // Improve prompt, Local Only (#71).
        .merge(crate::composer::routes())
        // Decision lane, Local Only, owner only (#28).
        .merge(crate::decide::routes())
        // Skill import gate (#41): owner only.
        .merge(crate::skill_packs::routes())
        // LoRA adapter manifest (#41): owner only.
        .merge(crate::lora_adapters::routes())
        // Slash commands and /btw side questions (#110): owner only.
        .merge(crate::commands::routes())
        .merge(crate::btw::routes())
        // Has a Stop button on the phone, so a local answer may take longer.
        .merge(crate::temp_chat::routes().layer(axum::middleware::from_fn(crate::providers::net::stoppable)))
        // Messages queued while a reply is written (#110): owner only.
        .merge(crate::chat_queue::routes())
        // Start and stop an installed llama.cpp server (#118): owner only.
        .merge(crate::engine_host::routes())
        // Check what the running model can do (#118): owner only.
        .merge(crate::engine_conformance::routes())
        // Measure that server, and compare one changed setting (#118): owner only.
        .merge(crate::engine_measure::routes())
        // Model picker (#117): owner only.
        .merge(crate::model_picker::routes())
        // Scheduled tasks (#140): owner only.
        .merge(crate::scheduled::routes())
        .merge(crate::artifacts::routes())
        .merge(crate::projects::routes())
        // Mobile Images & Library (#138): owner only.
        .merge(crate::images::routes())
        .merge(crate::library::routes())
        .route("/stops/{run_id}", post(crate::stops::stop_handler))
        .route("/health", get(health))
        .route("/version", get(version))
        .route("/discovery", get(get_discovery))
        .route("/discovery/rescan", post(rescan_discovery))
        .route("/models/integrity", get(list_model_integrity).post(update_model_integrity))
        .route("/settings/profile", get(get_profile_override).put(set_profile_override))
        .route("/settings/local-only", get(get_local_only_lock).put(set_local_only_lock))
        .route("/settings/airplane-mode", get(get_airplane_mode).put(set_airplane_mode))
        .route("/voice/providers", get(list_voice_providers_handler))
        .route("/voice/settings", get(get_voice_settings_handler).put(update_voice_settings_handler))
        .route("/voice/stt", post(voice_stt_handler))
        .route("/voice/tts", post(voice_tts_handler))
        .route("/voice/demo", post(run_voice_demo_handler))
        // Recorded speech written down by Whisper (#46): owner only.
        .merge(crate::voice::recording::routes())
        .route("/providers/key", post(set_provider_key))
        // Looks in the key store for saved keys, when the owner asks.
        .route("/providers/saved-keys/check", post(crate::providers::saved_names::check_saved_keys))
        .route("/runtime/adapters", get(get_runtime_adapters))
        .route("/runtime/small-window", get(get_small_window_profile_handler))
        .route("/runtime/small-window/truncate", post(truncate_small_window_handler))
        .route("/engines/probe", get(get_engine_probes).post(probe_live_engine_handler))
        .route("/warm-pool", get(get_warm_pool))
        .route("/warm-pool/preload", post(preload_model))
        .route("/runtime/residency", get(get_runtime_residency_handler))
        .route("/runtime/residency/probe", post(probe_runtime_residency_handler))
        .route("/sessions", get(list_sessions).post(create_session))
        .route("/sessions/{id}/events", get(list_events))
        .route("/sessions/{id}/messages", post(send_message))
        .route("/sessions/{id}/messages/stream", post(send_message_stream))
        .route("/sessions/{id}/run", get(get_session_run))
        .route("/sessions/{id}/attach", get(attach_session_run))
        .route("/sessions/{id}/cancel", post(cancel_session_run))
        // Context offload + verified, reversible compaction (#34).
        .merge(context::routes())
        .route("/events/{id}/pin", post(pin_event))
        .route("/usage", get(list_usage))
        .route("/usage/budgets", get(get_usage_budgets))
        // Eval arena (#42): measured runs and same-model A/B, owner only.
        .merge(crate::benchmark::routes::routes())
        // Context tab (#48): owner only, read only.
        .merge(crate::context_view::routes())
        // Local tracing (#48): owner only.
        .merge(crate::trace_log::routes())
        // Failure types and regression cases (#67), owner only.
        .merge(crate::failure_mining::routes::routes())
        // Usage meter (#145): owner only.
        .merge(crate::usage_meter::routes())
        .merge(crate::plan_usage::routes())
        // Automatic compaction (#145): owner only.
        .merge(crate::autocompact::routes())
        // Provider balances (#145): owner only, off until turned on.
        .merge(crate::balances::routes())
        // Strategist step (#44): owner only.
        .merge(crate::router::strategist::routes())
        .merge(crate::model_downloads::routes())
        // Usage by actor and by chat (#48): owner only, read only.
        .merge(crate::usage_report::routes())
        .merge(crate::notices::routes())
        .merge(crate::hands::routes())
        // Phase 2: Cross-provider teams
        .route("/teams/run", post(teams_run).layer(axum::middleware::from_fn(crate::stops::stoppable)))
        .route("/teams/runs", get(list_teams_runs))
        // Phase 3: Tool sandbox, exec approvals, audit log, egress verification, high-stakes policy
        .route("/sandbox/exec", post(sandbox_exec))
        .route("/approvals", get(list_approvals))
        .route("/approvals/{code}/decide", post(decide_approval))
        .route("/inbox", get(get_inbox_snapshot))
        .route("/inbox/stream", get(stream_inbox_counts))
        .route("/inbox/cards", post(create_inbox_card))
        .route("/inbox/my-questions", get(my_inbox_questions))
        .route("/inbox/cards/{id}/secret", post(submit_inbox_secret))
        .route("/inbox/cards/{id}/answer", post(answer_inbox_question))
        .route("/inbox/cards/{id}/decide", post(decide_inbox_approval))
        .route("/audit", get(list_audit_log))
        .route("/egress/check", post(egress_check))
        .route("/egress/log", get(list_egress_log))
        .route("/egress/red-team", post(egress_red_team))
        .route("/policy/high-stakes/check", post(high_stakes_check))
        // Other computers: none can be linked yet, owner only.
        .nest("/fleet", crate::fleet::routes())
        // Text commands for approvals, owner only. No messaging app is connected.
        .route("/messaging/channels", get(messaging_channels))
        .route("/messaging/inbound", post(messaging_inbound))
        // Phase 7: Blackboard & Shared Workspace Invites
        .route("/blackboard", get(blackboard_list))
        .route("/blackboard/{id}/edit", post(blackboard_edit))
        .route("/blackboard/{id}/restore/{version}", post(blackboard_restore))
        .route("/blackboard/{id}/invite", post(blackboard_invite))
        // Phase 8: Offline Mode 3 & Idempotent Outbox
        .route("/offline/preflight", post(offline_preflight))
        .route("/offline/outbox", get(offline_outbox_list).post(offline_outbox_enqueue))
        .route("/offline/reconnect", post(offline_reconnect))
        // Phase 9: Security Audit
        .route("/hardening/audit", get(hardening_audit))
        // Live Pricing Catalog (400+ models), Verifier-Gated Cascade & Harness Engine (Pi/OMP/DeepSeek/MiniMax/T3Code/Orca)
        .route("/pricing/catalog", get(get_pricing_catalog))
        .route("/pricing/sync", post(sync_pricing_catalog))
        .route("/cascade/solve", post(cascade::cascade_solve))
        .route("/harness/engine", get(get_harness_engine_status))
        .route("/tools/hashline/annotate", post(hashline_annotate_handler))
        .route("/tools/hashline/apply", post(hashline_apply_handler))
        .route("/tools/search", post(fast_search_handler))
        .route("/search/channels", get(list_search_channels_handler))
        .route("/search/cited", post(cited_search_handler))
        .route("/tools/diagnostics", post(diagnostics_handler))
        .route("/tools/check-permission", post(check_permission_handler))
        .route("/threads/{id}/permission", get(get_thread_permission).post(set_thread_permission))
        .merge(crate::chat_branch::routes())
        .merge(crate::phone_net::routes())
        .route("/sessions/{id}/tree", get(session_tree_handler))
        .route("/worktrees", get(list_worktrees_handler).post(create_worktree_handler))
        .route("/worktrees/{id}/diff", get(diff_worktree_handler))
        .route("/worktrees/{id}", delete(delete_worktree_handler))
        .route("/agents/external", get(list_external_agents_handler))
        // Nanocode 1.0 (Code Mode + GateLog), Herdr (Lifecycle), Octomind (Manifests + Memory), Pi Kit (Rewind)
        .route("/tools/code-mode", post(code_mode_handler))
        .route("/tools/call", post(tool_call_handler))
        .route("/tools/metrics", get(tool_metrics_handler))
        .route("/gatelog/{run_id}/steps", post(gatelog_append_handler))
        .route("/gatelog/{run_id}/resume", get(gatelog_resume_handler))
        .route("/agents/lifecycle", get(list_lifecycles_handler).post(update_lifecycle_handler))
        .route("/manifests", get(list_manifests_handler).post(upsert_manifest_handler))
        .route("/memory/store", post(store_memory_handler))
        .route("/memory/recall", post(recall_memory_handler))
        .route("/checkpoints", get(list_checkpoints_handler).post(create_checkpoint_handler))
        // pi-context-kit, Oh My Hermes (OMH), Cosmic Stack Optimus, Swarms AOP
        .route("/context/prune", post(prune_context_handler))
        .route("/routing/chains", get(list_model_chains_handler).post(set_model_chain_handler))
        .route("/lanes/verify-completion", post(verify_lane_completion_handler))
        .route("/actions/classify", post(classify_action_handler))
        .route("/owner-tasks", get(list_owner_tasks_handler).post(create_owner_task_handler))
        .route("/aop/tools", get(list_aop_mcp_tools_handler))
        // SuperBot (Open-source Grok Bot teammates, memory, routines, bot-to-bot delegation)
        .route("/bots", get(list_bots_handler).post(create_bot_handler))
        .route("/bots/{id}/config", post(update_bot_config_handler))
        .route("/bots/{id}/messages", post(send_bot_message_handler).layer(axum::middleware::from_fn(crate::stops::stoppable)).get(list_bot_messages_handler))
        .route("/bots/{id}/delegate", post(delegate_bot_handler).layer(axum::middleware::from_fn(crate::stops::stoppable)))
        .route("/bots/{id}/memory", get(list_bot_memory_handler).post(add_bot_memory_handler))
        .route("/bots/{id}/routines", get(list_bot_routines_handler).post(add_bot_routine_handler))
        .route("/bots/{id}/routines/{routine_id}", delete(delete_bot_routine_handler))
        .route("/bots/{id}/queue", get(list_bot_queue_handler).post(enqueue_bot_message_handler))
        .route("/bots/{id}/queue/control", post(control_bot_queue_handler))
        .route("/bots/export", get(export_bots_bundle_handler))
        // OpenBot-inspired Shared Channels, Hot Themes & Single-Call HostState Bootstrap
        .route("/channels", get(list_channels_handler).post(create_channel_handler))
        .route("/channels/{id}/control", post(control_channel_handler))
        .route("/themes", get(list_themes_handler))
        .route("/host/state", get(host_state_handler))
        // Local engine list, Mika loop guard & skills, Coder circuit breakers, OpenUU Link Check
        .route("/inference/engines", get(list_inference_engines_handler))
        .route("/guard/loop-check", post(loop_guard_handler))
        .route("/skills/promote", post(promote_skill_handler))
        .route("/skills/promoted", get(list_promoted_skills_handler))
        .route("/circuit-breakers", get(list_circuit_breakers_handler))
        .route("/remote/link-check", get(link_check_handler))
        // Buzz / OpenAgents / Paperclip: Shared Usage Pool, @mention Channel Routing & Goal/Ticket Board
        .route("/workspace/members", get(list_workspace_members_handler).post(add_workspace_member_handler))
        .route("/workspace/bots/{id}/monthly-limit", axum::routing::put(set_bot_monthly_limit_handler))
        .route("/channels/{id}/messages", post(post_channel_message_handler).layer(axum::middleware::from_fn(crate::stops::stoppable)).get(list_channel_messages_handler))
        .route("/tickets", get(list_tickets_handler).post(create_ticket_handler))
        .route("/tickets/{id}/update", post(update_ticket_handler))
        // Any other address under /api, after sign-in like the rest.
        .route("/{*rest}", axum::routing::any(|| async { StatusCode::NOT_FOUND }));

    let router = Router::new()
        .nest("/api", api)
        .route("/v1/models", get(openai_v1_models))
        .route("/v1/chat/completions", post(openai_v1_chat_completions))
        .route("/v1/embeddings", post(openai_v1::embeddings::openai_v1_embeddings))
        .route("/v1/messages", post(anthropic_v1::anthropic_v1_messages))
        // Auth + CSRF defense on every /api and /v1 route (bootstrap exempted
        // inside the middleware, guarded by loopback + custom header).
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::auth_middleware,
        ))
        .layer(cors)
        .with_state(state);

    crate::page_rules::with_page_files(router, std::path::Path::new("../web/dist"))
}

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.check_health() {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ok",
                "bind": state.config.bind_addr(),
                "telemetry": state.config.telemetry_enabled,
                "ts": Utc::now().to_rfc3339()
            })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "status": "error", "error": e.to_string() })),
        ),
    }
}

async fn version() -> impl IntoResponse {
    Json(serde_json::json!({
        "name": "harnessd",
        "version": env!("CARGO_PKG_VERSION"),
        "license": "Apache-2.0",
        "phase": "Phase 0 + Phase 1 (Auto-Discovery, Fit Math, Local/Claude/Gemini Chat, Metrics, Compaction, Warm Pool)"
    }))
}

async fn get_discovery(State(state): State<AppState>) -> impl IntoResponse {
    if let Some(cached) = state.discovery.read().unwrap().clone() {
        return Json(cached).into_response();
    }
    let report = scan(&state).await;
    *state.discovery.write().unwrap() = Some(report.clone());
    observe_model_files_in_background(&state, &report);
    Json(report).into_response()
}

async fn scan(state: &AppState) -> SystemDiscoveryReport {
    let model_dir = state.config.data_dir.join("models");
    let mut report = discover_system(&model_dir, &state.vault.listed_providers()).await;
    state.vault.mark_api_providers(&mut report.api_providers);
    report
}

async fn rescan_discovery(State(state): State<AppState>) -> impl IntoResponse {
    let report = scan(&state).await;
    *state.discovery.write().unwrap() = Some(report.clone());
    observe_model_files_in_background(&state, &report);
    Json(report).into_response()
}

// ---------- Issue #18: local model file integrity ----------

/// Hash every GGUF file discovery found, off the request path (multi-GB
/// files take a while). First sightings are recorded as unverified; files
/// whose contents changed are marked changed.
fn observe_model_files_in_background(state: &AppState, report: &SystemDiscoveryReport) {
    let paths: Vec<std::path::PathBuf> = report
        .local_models
        .iter()
        .filter(|m| m.format == "GGUF")
        .map(|m| std::path::PathBuf::from(&m.path_or_ref))
        .collect();
    if paths.is_empty() {
        return;
    }
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        for p in paths {
            if let Err(e) = crate::model_integrity::observe(&db, &p) {
                tracing::warn!(path = %p.display(), error = %e, "model integrity check failed");
            }
        }
    });
}

/// Refuse a chat request that names a local model file which failed its
/// integrity check (changed, mismatched hash, or not GGUF). The refusal is
/// audit-logged by `gate_chat_request`.
fn model_integrity_refusal(state: &AppState, session_id: &str, model_ids: &[&str]) -> Option<axum::response::Response> {
    crate::model_integrity::gate_chat_request(&state.db, session_id, model_ids)
        .err()
        .map(|reason| {
            (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": reason, "type": "model_integrity" })),
            )
                .into_response()
        })
}

async fn list_model_integrity(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.list_model_files() {
        Ok(rows) => Json(serde_json::json!({
            "files": rows,
            "note": "The gateway hashes GGUF files it can see and refuses chat requests that name a file whose contents changed. It does not load models itself, so this is not verification at load time, and there is no signature checking."
        }))
        .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct ModelIntegrityReq {
    path: String,
    action: String, // verify | accept | expect
    sha256: Option<String>,
}

async fn update_model_integrity(
    State(state): State<AppState>,
    Json(req): Json<ModelIntegrityReq>,
) -> impl IntoResponse {
    let path = std::path::PathBuf::from(req.path.trim());
    let is_gguf = path.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("gguf")).unwrap_or(false);
    if !is_gguf || !path.is_file() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "path must be an existing .gguf file" }))).into_response();
    }
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || match req.action.as_str() {
        "verify" => crate::model_integrity::observe(&db, &path),
        "accept" => crate::model_integrity::accept_current(&db, &path),
        "expect" => crate::model_integrity::set_expected_hash(&db, &path, req.sha256.as_deref().unwrap_or("")),
        _ => Err(anyhow::anyhow!("action must be verify, accept, or expect")),
    })
    .await;
    match res {
        Ok(Ok(rec)) => Json(rec).into_response(),
        Ok(Err(e)) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct ProfileOverrideReq {
    profile: String,
    model_id: Option<String>,
    provider: Option<String>,
    pinned: bool,
}

async fn get_profile_override(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.get_setting("active_profile") {
        Ok(Some((val, pinned))) => Json(serde_json::json!({ "setting": val, "pinned": pinned })).into_response(),
        _ => Json(serde_json::json!({
            "setting": { "profile": "Balanced", "model_id": null, "provider": null },
            "pinned": false
        }))
        .into_response(),
    }
}

async fn set_profile_override(
    State(state): State<AppState>,
    Json(req): Json<ProfileOverrideReq>,
) -> impl IntoResponse {
    let val = serde_json::json!({
        "profile": req.profile,
        "model_id": req.model_id,
        "provider": req.provider
    });
    match state.db.set_setting("active_profile", &val, req.pinned) {
        Ok(()) => Json(serde_json::json!({ "ok": true, "setting": val, "pinned": req.pinned })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

fn local_only_lock_status(state: &AppState) -> serde_json::Value {
    let source = crate::privacy::lock_source(&state.db);
    serde_json::json!({
        "enabled": source.is_some(),
        "source": source,
        // Said apart: `source` names the environment or the setting first.
        "airplane": crate::privacy::airplane_on(&state.db),
        "env_var": crate::privacy::LOCK_ENV_VAR,
        "note": "When on, messages only go to models on this computer, from every path: chat, bots, delegation, channel @mentions, cascade solve, router, teams, benchmark and the /v1 proxy."
    })
}

async fn get_local_only_lock(State(state): State<AppState>) -> impl IntoResponse {
    Json(local_only_lock_status(&state))
}

#[derive(Debug, Deserialize)]
struct LocalOnlyLockReq {
    enabled: bool,
}

async fn set_local_only_lock(
    State(state): State<AppState>,
    Json(req): Json<LocalOnlyLockReq>,
) -> impl IntoResponse {
    if !req.enabled && crate::privacy::env_lock_on() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": crate::privacy::sentence(
                    crate::privacy::Cause::Env { airplane_too: crate::privacy::airplane_on(&state.db), own_too: None },
                    "it cannot be turned off here",
                    "turn it off",
                )
            })),
        )
            .into_response();
    }
    match state.db.set_setting(
        crate::privacy::LOCK_SETTING_KEY,
        &serde_json::json!({ "enabled": req.enabled }),
        true,
    ) {
        Ok(()) => Json(local_only_lock_status(&state)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

fn airplane_status(state: &AppState) -> serde_json::Value {
    serde_json::json!({
        "enabled": crate::privacy::airplane_on(&state.db),
        "note": "While on, TOOL itself sends nothing off this computer. Models on this computer keep working."
    })
}

async fn get_airplane_mode(_owner: crate::principal::OwnerOnly, State(state): State<AppState>) -> impl IntoResponse {
    Json(airplane_status(&state))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AirplaneModeReq {
    enabled: bool,
}

async fn set_airplane_mode(
    _owner: crate::principal::OwnerOnly,
    State(state): State<AppState>,
    Json(req): Json<AirplaneModeReq>,
) -> axum::response::Response {
    match state.db.set_setting(crate::privacy::AIRPLANE_SETTING_KEY, &serde_json::json!({ "enabled": req.enabled }), true) {
        Ok(()) => Json(airplane_status(&state)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

// No `Debug`: it would print the key.
#[derive(Deserialize)]
struct ProviderKeyReq {
    provider: String, // claude | gemini | openai | openrouter
    api_key: String,
}

async fn set_provider_key(
    State(state): State<AppState>,
    Json(req): Json<ProviderKeyReq>,
) -> axum::response::Response {
    let removing = req.api_key.trim().is_empty();
    let notice = if removing {
        Some("If TOOL was already hiding this key, it goes on until it restarts.")
    } else {
        crate::sandbox::why_not_hidden(&req.api_key)
    };
    let key = req.api_key;
    // A panic is answered too: how far the change got is then not known.
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let outcome = if removing {
            state.vault.remove_key(&req.provider).map(|()| (false, None))
        } else {
            let saved = state.vault.save(&req.provider, key);
            Ok((saved.kept, saved.earlier))
        };
        if outcome.is_ok() {
            crate::balances::key_stored(&state.db, &req.provider);
            // Invalidate discovery cache so api_providers reflects configured status immediately
            *state.discovery.write().unwrap() = None;
        }
        outcome
    }));
    let failed = |words: String| {
        let body = Json(serde_json::json!({ "error": words }));
        (StatusCode::INTERNAL_SERVER_ERROR, body).into_response()
    };
    let (kept, earlier) = match done {
        Ok(Ok(done)) => done,
        // A key the store would not remove is still there, so nothing is said
        // to have changed.
        Ok(Err(e)) => return failed(e.to_string()),
        Err(_) => {
            tracing::warn!("A change of a provider key did not finish.");
            *state.discovery.write().unwrap_or_else(|e| e.into_inner()) = None;
            // The new key may be stored already, so an earlier balance answer
            // no longer counts. The owner is answered even if this stops too.
            let forget = || crate::balances::key_stored(&state.db, &req.provider);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(forget));
            let change = if removing { "removed" } else { "saved" };
            return failed(format!(
                "Could not confirm that the key was {change}. You can try again."
            ));
        }
    };
    // The page shows the notice after what it says of the save.
    let notice = [notice, earlier].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let notice = Some(notice).filter(|n| !n.is_empty());
    let note = if removing {
        "Key removed."
    } else if kept {
        "Stored in the system's key store. Never written to plaintext config or logs."
    } else {
        "Kept in memory only. Never written to plaintext config or logs."
    };
    Json(serde_json::json!({
        "ok": true,
        "provider": req.provider,
        "notice": notice,
        "kept": kept,
        "note": note
    }))
    .into_response()
}

async fn get_runtime_adapters() -> impl IntoResponse {
    Json(available_runtime_adapters())
}

async fn list_search_channels_handler(State(state): State<AppState>) -> impl IntoResponse {
    let local_only = local_only_lock_status(&state)["enabled"]
        .as_bool()
        .unwrap_or(true);
    let rustxng_installed = crate::search::probe_rustxng_installed().await;
    Json(serde_json::json!({
        "local_only": local_only,
        "search_channels": crate::search::search_channels(local_only, rustxng_installed),
    }))
}

async fn cited_search_handler(
    State(state): State<AppState>,
    Json(req): Json<crate::search::CitedSearchRequest>,
) -> impl IntoResponse {
    let local_only = local_only_lock_status(&state)["enabled"]
        .as_bool()
        .unwrap_or(true);
    let ws = state.config.data_dir.join("workspace");
    let endpoints = crate::search::SearchEndpoints::from_env();
    #[cfg(test)]
    let endpoints = airplane_tests::searxng_or(endpoints);
    match crate::search::run_cited_search(&ws, &req, local_only, &endpoints).await {
        Ok(res) => (StatusCode::OK, Json(serde_json::json!(res))).into_response(),
        Err(e) => {
            let why = match (e.downcast_ref::<crate::search::HeldHere>(), crate::privacy::held_by(&state.db)) {
                (Some(_), Some(cause)) => crate::search::held_words(cause),
                _ => e.to_string(),
            };
            (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": why }))).into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
struct LiveEngineProbeReq {
    engine_id: String,
    base_url: String,
}

async fn get_engine_probes() -> impl IntoResponse {
    match crate::local_engines::adapter::probe_all_engines_async().await {
        Ok(v) => (StatusCode::OK, Json(serde_json::json!(v))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn probe_live_engine_handler(Json(req): Json<LiveEngineProbeReq>) -> impl IntoResponse {
    match crate::local_engines::adapter::probe_live_http_engine(&req.engine_id, &req.base_url).await {
        Ok(res) => (StatusCode::OK, Json(serde_json::json!(res))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct VoiceDemoReq {
    text: String,
    provider_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct VoiceSttReq {
    wav_path: String,
    model_path: String,
    provider_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct VoiceTtsReq {
    provider_id: Option<String>,
    text: String,
    output_path: String,
}

fn voice_error(status: StatusCode, e: impl std::fmt::Display) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": e.to_string() }))).into_response()
}

/// Runs a blocking voice job (subprocesses with deadlines) on the blocking pool.
async fn run_voice_job<T: serde::Serialize + Send + 'static>(
    job: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> axum::response::Response {
    match tokio::task::spawn_blocking(job).await {
        Ok(Ok(res)) => (StatusCode::OK, Json(serde_json::json!(res))).into_response(),
        Ok(Err(e)) => voice_error(StatusCode::SERVICE_UNAVAILABLE, e),
        Err(e) => voice_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn list_voice_providers_handler() -> impl IntoResponse {
    match tokio::task::spawn_blocking(crate::voice::list_voice_providers).await {
        Ok(providers) => Json(serde_json::json!({
            "providers": providers,
            "settings": crate::voice::get_voice_settings(),
        }))
        .into_response(),
        Err(e) => voice_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn get_voice_settings_handler() -> impl IntoResponse {
    Json(crate::voice::get_voice_settings())
}

async fn update_voice_settings_handler(
    State(state): State<AppState>,
    Json(req): Json<crate::voice::VoiceSettings>,
) -> impl IntoResponse {
    // Airplane Mode is left out: a setting saved while it is on stays for
    // good. Every voice engine there is runs on this computer.
    let local_only = matches!(crate::privacy::lock_source(&state.db), Some("env" | "setting"));
    let held = crate::privacy::held_by(&state.db).filter(|_| local_only && !req.offline_only);
    match crate::voice::update_voice_settings(req, local_only) {
        Ok(s) => (StatusCode::OK, Json(serde_json::json!(s))).into_response(),
        Err(e) => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": held.map(crate::voice::offline_only_words).unwrap_or_else(|| e.to_string()) })),
        )
            .into_response(),
    }
}

async fn voice_stt_handler(
    State(state): State<AppState>,
    Json(req): Json<VoiceSttReq>,
) -> impl IntoResponse {
    let ws = state.config.data_dir.join("workspace");
    let settings = crate::voice::get_voice_settings();
    run_voice_job(move || {
        crate::voice::dispatch_stt(
            &settings,
            &ws,
            req.provider_id.as_deref(),
            &req.wav_path,
            &req.model_path,
        )
    })
    .await
}

async fn voice_tts_handler(
    State(state): State<AppState>,
    Json(req): Json<VoiceTtsReq>,
) -> impl IntoResponse {
    let ws = state.config.data_dir.join("workspace");
    let settings = crate::voice::get_voice_settings();
    run_voice_job(move || {
        crate::voice::dispatch_tts(
            &settings,
            &ws,
            req.provider_id.as_deref(),
            &req.text,
            &req.output_path,
        )
    })
    .await
}

async fn run_voice_demo_handler(
    State(state): State<AppState>,
    Json(req): Json<VoiceDemoReq>,
) -> impl IntoResponse {
    let ws = state.config.data_dir.join("workspace");
    let settings = crate::voice::get_voice_settings();
    run_voice_job(move || {
        std::fs::create_dir_all(&ws)?;
        crate::voice::dispatch_tts(
            &settings,
            &ws,
            req.provider_id.as_deref(),
            &req.text,
            &crate::voice::unique_demo_name(),
        )
    })
    .await
}

#[derive(Debug, Deserialize)]
struct SmallWindowQuery {
    ctx: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct TruncateSmallWindowReq {
    ctx: Option<usize>,
    content: String,
}

async fn get_small_window_profile_handler(Query(q): Query<SmallWindowQuery>) -> impl IntoResponse {
    let ctx = q.ctx.unwrap_or(8192);
    let profile = crate::runtime::small_window::SmallWindowProfile::for_context_limit(ctx);
    Json(serde_json::json!({
        "profile": profile,
        // For clients with their own tool loop; the chat path does not send these to the model.
        "tool_index": crate::runtime::small_window::list_tool_index(),
    }))
}

async fn truncate_small_window_handler(
    Json(req): Json<TruncateSmallWindowReq>,
) -> impl IntoResponse {
    let profile =
        crate::runtime::small_window::SmallWindowProfile::for_context_limit(req.ctx.unwrap_or(8192));
    let out = crate::runtime::small_window::truncate_for_small_window(
        &req.content,
        &profile.truncation,
    );
    Json(out)
}

/// The route that may load a model, without the gateway's allowlist in front
/// of it, so a test can check its own owner check.
#[cfg(test)]
pub(crate) fn warm_pool_routes() -> Router<AppState> {
    Router::new().route("/warm-pool/preload", post(preload_model))
}

async fn get_warm_pool(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.warm_pool.list())
}

#[derive(Debug, Deserialize)]
struct ResidencyProbeReq {
    engine_id: String,
    endpoint: String,
    declared_ctx_hint: Option<usize>,
}

async fn get_runtime_residency_handler(State(state): State<AppState>) -> impl IntoResponse {
    let mgr = crate::runtime::residency::global_warm_residency_manager();
    let (ollama, llamacpp) = tokio::join!(
        mgr.probe_engine_residency("ollama", "http://127.0.0.1:11434", None),
        mgr.probe_engine_residency("llamacpp", "http://127.0.0.1:8080", None),
    );
    let mut engines = Vec::new();
    if let Ok(s) = ollama {
        engines.push(s);
    }
    if let Ok(s) = llamacpp {
        engines.push(s);
    }
    Json(serde_json::json!({
        "engines": engines,
        "warm_pool": state.warm_pool.list(),
    }))
}

async fn probe_runtime_residency_handler(Json(req): Json<ResidencyProbeReq>) -> impl IntoResponse {
    let mgr = crate::runtime::residency::global_warm_residency_manager();
    match mgr
        .probe_engine_residency(&req.engine_id, &req.endpoint, req.declared_ctx_hint)
        .await
    {
        Ok(snap) => (StatusCode::OK, Json(serde_json::json!(snap))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct PreloadReq {
    provider: String,
    model_id: String,
}

async fn preload_model(
    crate::principal::OwnerOnly(p): crate::principal::OwnerOnly,
    State(state): State<AppState>,
    Json(req): Json<PreloadReq>,
) -> impl IntoResponse {
    // Loads only if the owner turned it on; the engine says what is loaded.
    let outcome = crate::model_picker::load::global().predict_for(&state, Some(p), &req.provider, &req.model_id).await;
    Json(serde_json::json!({ "ok": true, "started": outcome.is_ok(), "reason": outcome.err() }))
}

async fn list_sessions(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.list_sessions() {
        Ok(list) => Json(list).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct CreateSessionReq {
    title: Option<String>,
    privacy_class: Option<String>,
    model_id: Option<String>,
    provider: Option<String>,
    efficiency_mode: Option<String>,
    explanation_level: Option<String>,
    runtime_adapter: Option<String>,
}

async fn create_session(
    State(state): State<AppState>,
    Json(req): Json<CreateSessionReq>,
) -> impl IntoResponse {
    let res = state.db.create_session(
        req.title.as_deref().unwrap_or("New Chat"),
        req.privacy_class.as_deref().unwrap_or("local_only"),
        req.model_id.as_deref().unwrap_or("qwen3-4b-local"),
        req.provider.as_deref().unwrap_or("local_builtin"),
        req.efficiency_mode.as_deref().unwrap_or("Auto"),
        req.explanation_level.as_deref().unwrap_or("Simple"),
        req.runtime_adapter.as_deref().unwrap_or("native"),
    );
    match res {
        Ok(session) => (StatusCode::CREATED, Json(session)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct EventsQuery {
    after_seq: Option<i64>,
}

async fn list_events(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(q): Query<EventsQuery>,
) -> impl IntoResponse {
    match state.db.list_events_since(&session_id, q.after_seq.unwrap_or(0)) {
        Ok(events) => Json(events).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct SendMessageReq {
    pub(crate) text: String,
    pub(crate) provider: Option<String>,
    pub(crate) model_id: Option<String>,
    pub(crate) endpoint: Option<String>,
    pub(crate) privacy_class: Option<String>,
    pub(crate) explanation_level: Option<String>,
    pub(crate) pinned: Option<bool>,
    pub(crate) context_limit: Option<i64>,
    /// Set only by the message queue, never from a request body.
    #[serde(skip)]
    pub(crate) queued: Option<crate::chat_queue::Queued>,
}

/// Ends a streamed run whose task panics, so that the chat does not stay
/// "working".
pub(crate) struct EndOnPanic {
    pub(crate) hub: RunHub,
    pub(crate) db: crate::db::Database,
    pub(crate) session_id: String,
    pub(crate) epoch: String,
}

impl Drop for EndOnPanic {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        // Only this run: a newer one of the chat is left as it is.
        let mine = self.hub.snapshot(&self.session_id);
        if mine.is_some_and(|r| r.epoch == self.epoch && r.state == RunState::Working) {
            // The database may be what panicked. A second panic here would
            // end the gateway, so it is caught.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.db.update_session_status(&self.session_id, "error")
            }));
            let data = serde_json::json!({ "error": "Something went wrong while writing the reply." });
            self.hub.finish(&self.session_id, &self.epoch, RunState::Failed, "error", data);
        }
    }
}

/// A number per chat, by database and chat id.
type Turns = std::collections::HashMap<(std::path::PathBuf, String), u64>;

/// The number of the newest send of each chat that marked it "running".
static TURNS: std::sync::LazyLock<std::sync::Mutex<Turns>> = std::sync::LazyLock::new(Default::default);

fn turns() -> std::sync::MutexGuard<'static, Turns> {
    TURNS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Call before a send marks its chat "running". Returns the send's number.
fn next_turn(state: &AppState, session_id: &str) -> u64 {
    let mut all = turns();
    let turn = all.entry((state.config.db_path.clone(), session_id.to_string())).or_default();
    *turn += 1;
    *turn
}

/// Gives a chat its final status when a send without streaming ends, however it
/// ends. A status set since by Stop, and a newer send's, are left as they are.
struct TurnStatus {
    db: Database,
    chat: (std::path::PathBuf, String),
    turn: u64,
    /// "error" until the reply is saved.
    status: &'static str,
}

impl Drop for TurnStatus {
    fn drop(&mut self) {
        // Held over the write: a newer send marks the chat after it.
        let all = turns();
        if all.get(&self.chat) != Some(&self.turn) {
            return;
        }
        // As in `EndOnPanic`: a second panic here would end the gateway.
        let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.db.with_conn(|c| {
                Ok(c.execute(
                    "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3 AND status = 'running'",
                    rusqlite::params![self.status, Utc::now().to_rfc3339(), self.chat.1],
                )?)
            })
        }));
        if !matches!(written, Ok(Ok(_))) {
            tracing::warn!(session_id = %self.chat.1, "the chat's status could not be saved");
        }
    }
}

/// The model replied and the chat could not take the reply.
#[derive(Debug)]
struct ReplyNotSaved;

impl std::fmt::Display for ReplyNotSaved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The model replied, but the reply could not be saved.")
    }
}

impl std::error::Error for ReplyNotSaved {}

/// Chats whose next send panics at the named step.
#[cfg(test)]
pub(crate) static PANIC_AT: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<(String, &'static str)>>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(test)]
fn panic_at(session_id: &str, step: &'static str) {
    if PANIC_AT.lock().unwrap_or_else(|e| e.into_inner()).remove(&(session_id.to_string(), step)) {
        panic!("a test's panic: {step}");
    }
}

/// A test's Stop that arrives while a timed-out reply is being saved: the chat
/// and what the Stop was told.
#[cfg(test)]
pub(crate) static STOP_WHILE_SAVING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Option<CancelOutcome>>>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(test)]
fn stop_while_saving(hub: &crate::agents::sessions::RunHub, session_id: &str) {
    if let Some(told) = STOP_WHILE_SAVING.lock().unwrap_or_else(|e| e.into_inner()).get_mut(session_id) {
        *told = Some(hub.cancel_keeping(session_id, |_, _, _| true).0);
    }
}

/// The answer of a send that runs in its own task, so that a client that
/// leaves does not lose the message.
async fn own_task(task: tokio::task::JoinHandle<axum::response::Response>) -> axum::response::Response {
    task.await.unwrap_or_else(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": "Something went wrong while handling the message. Look at the chat before sending it again."
            })),
        )
            .into_response()
    })
}

async fn send_message(
    State(state): State<AppState>,
    principal: crate::principal::Principal,
    Path(session_id): Path<String>,
    Json(req): Json<SendMessageReq>,
) -> impl IntoResponse {
    own_task(tokio::spawn(async move {
        let gate = crate::chat_queue::lock(&state, &session_id).await;
        answer_message(state, principal, session_id, req, gate).await
    }))
    .await
}

/// One chat turn without streaming. `gate`, the chat's lock, is held until the
/// reply is being written, so that Stop does not wait for the whole reply.
async fn answer_message(
    state: AppState,
    principal: crate::principal::Principal,
    session_id: String,
    req: SendMessageReq,
    gate: tokio::sync::OwnedMutexGuard<()>,
) -> axum::response::Response {
    let stops = crate::chat_queue::stops(&state, &session_id);
    let session = match state.db.get_session(&session_id) {
        Ok(Some(s)) => s,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "Session not found" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let provider = req.provider.unwrap_or(session.provider.clone());
    let model_id = req.model_id.unwrap_or(session.model_id.clone());
    // Stricter wins: a request (the UI always sends its global toggle,
    // default api_ok) can tighten but never loosen the session's class.
    let (privacy_class, kept_class) = crate::privacy::levels(
        &state.db,
        &[&session.privacy_class, req.privacy_class.as_deref().unwrap_or(&session.privacy_class)],
    );
    // The privacy level, before the message is stored, anything reserved or
    // an engine asked. The provider layer asks again where it sends.
    if let Some(refused) = refused_by_privacy(&state, &session_id, &provider, &model_id, &privacy_class, &crate::privacy::chosen_for_words(&state.db, Some(&session.privacy_class), req.privacy_class.as_deref().unwrap_or(&session.privacy_class)), req.endpoint.as_deref()) {
        return refused;
    }
    let explanation_level = req.explanation_level.unwrap_or(session.explanation_level.clone());
    let context_limit = req.context_limit.unwrap_or(16384);
    if let Some(refusal) = model_integrity_refusal(&state, &session_id, &[&model_id]) {
        return refusal;
    }
    // Automatic compaction (#145): a local engine may be asked for its window.
    // Waited for here, before anything is reserved or stored.
    let target = crate::autocompact::Target {
        provider: &provider,
        model: &model_id,
        stated: req.context_limit,
        endpoint: req.endpoint.as_deref(),
    };
    let owner_privacy = principal.is_owner().then_some(kept_class.as_str());
    let asked = crate::autocompact::ask(&state, &session_id, &target, &req.text, owner_privacy).await;
    let reported = asked.as_ref().map(|a| &a.window);
    let sw_profile =
        crate::autocompact::cut_profile(&state, &session_id, &target, reported, &req.text, owner_privacy.is_some());
    // Read after the wait.
    let running = state.db.get_session(&session_id).ok().flatten().is_none_or(|s| s.status == "running");
    if state.agents.runs.is_working(&session_id) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "This chat is still working on a reply. Wait for it, or press Stop first.",
                "status": "working"
            })),
        )
            .into_response();
    }

    // 1. Persist user message immediately (background execution continues even if client disconnects)
    let user_event = match state.db.append_event(
        &session_id,
        "user",
        "owner",
        "message",
        serde_json::json!({ "text": req.text }),
        req.pinned.unwrap_or(false),
    ) {
        Ok(e) => e,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };

    let turn = TurnStatus {
        db: state.db.clone(),
        chat: (state.config.db_path.clone(), session_id.clone()),
        turn: next_turn(&state, &session_id),
        status: "error",
    };
    let _ = state.db.update_session_status(&session_id, "running");
    if crate::chat_queue::hold_back(&state, &session_id, stops) {
        let _ = state.db.update_session_status(&session_id, "cancelled");
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "Stopped before anything was sent to the model.",
                "status": "cancelled",
                "user_event": user_event
            })),
        )
            .into_response();
    }

    // 2. Compile context & auto-compact using small-window profile when ctx <= 32k
    let cut = sw_profile.as_ref().filter(|p| p.active).map(|p| &p.truncation);
    let auto = crate::autocompact::decide(&state, &session_id, asked, req.context_limit, cut, running);
    // Trace (#48): metadata only.
    let trace = crate::trace_log::Turn::start(&state.db, &session_id, &provider, &model_id, &privacy_class);
    let (mut messages, compaction, _compiled_tokens, mut replay_history) =
        match auto.compile(&state.db, &session_id, context_limit) {
            Ok(v) => v,
            Err(e) => {
                trace.stopped_early(crate::trace_log::Status::Failed, crate::trace_log::ErrorClass::Internal);
                let _ = state.db.update_session_status(&session_id, "error");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response();
            }
        };
    trace.prepared(compaction.is_some());
    let auto_notice = auto.notice(compaction.is_some());
    // Curated memory (#35): remember the strictest privacy this chat was sent with.
    crate::memory::curated::record_send_privacy(&state, &session_id, &kept_class);
    // Owner-approved reference notes (#35), before the small-window budget.
    let notes_used = crate::memory::curated::inject_reference_notes(
        state.durable.memory_store(), &principal, &session_id, &kept_class, sw_profile.as_ref(),
        &mut messages, &mut replay_history,
    );
    // Skills the owner turned on for this chat (#41), after the notes block.
    let skills_used = crate::skill_packs::prompt::inject_active_skills(
        &state.db, &principal, &session_id, sw_profile.as_ref(), usize::from(notes_used > 0),
        &mut messages, &mut replay_history,
    );
    let sw_report = match &sw_profile {
        Some(p) => crate::runtime::small_window::apply_small_window_profile_to_messages(
            &mut messages,
            &mut replay_history,
            p,
        ),
        None => Default::default(),
    };
    if sw_report.applied {
        tracing::info!(
            profile = %sw_profile.as_ref().map_or("", |p| p.profile_id.as_str()),
            system_bytes_total = sw_report.system_bytes_total,
            system_tokens_est = sw_report.system_tokens_est,
            messages_truncated = sw_report.messages_truncated,
            current_user_message_over_budget = sw_report.current_user_message_over_budget,
            "small_window_profile_applied"
        );
    }
    let added = added_by_tool(&explanation_level, &messages, sw_profile.as_ref(), &sw_report);

    let gen_req = GenerationRequest {
        provider: provider.clone(),
        model_id: model_id.clone(),
        endpoint: req.endpoint,
        privacy_class,
        explanation_level,
        messages,
        temperature: 0.4,
        max_tokens: 4096,
        context_limit,
    };

    // 3. Spend gate (#71): reserve against the provider and run caps
    // before anything is sent; refusals fail closed.
    let permit = match reserve_for(&state, &principal.label(), &gen_req, &replay_history) {
        Ok(p) => p,
        Err(resp) => {
            trace.stopped_early(crate::trace_log::Status::Refused, crate::trace_log::ErrorClass::SpendRefused);
            let _ = state.db.update_session_status(&session_id, "idle");
            return resp;
        }
    };

    // What this request is made of, for the Context tab (#48).
    let context_capture = crate::context_view::Capture::new(
        &state.db, &session_id, &user_event, &gen_req, &replay_history,
        crate::context_view::Injected {
            notes: notes_used,
            skills: skills_used,
            preamble: sw_profile.as_ref().filter(|_| sw_report.applied).map(|p| p.preamble.as_str()),
            limit_stated: req.context_limit.is_some(),
        },
    );

    // 4. Check warm pool (separates cold load from warm TTFT)
    let (was_warm, cold_load_ms) = state.warm_pool.ensure_warm(&provider, &model_id);

    // 5. Execute generation on detached Tokio task so killing the client never cancels completion
    let db_bg = state.db.clone();
    let vault_bg = state.vault.clone();
    let sid_bg = session_id.clone();

    let handle = tokio::spawn(trace.clone().scope(async move {
        // Writes the chat's final status when the task ends, by any way out.
        let mut turn = turn;
        #[cfg(test)]
        panic_at(&sid_bg, "answering");
        let res = crate::providers::generate_session_completion(
            &sid_bg, &gen_req, &permit, &replay_history, &vault_bg, was_warm, cold_load_ms,
        )
        .await;
        trace.replied(permit.was_sent(), res.as_ref().ok().map(|o| &o.response), false);
        let declined = res.as_ref().err().and_then(|e| e.downcast_ref::<Declined>()).cloned();
        // A request that was refused before it left is not recorded (#48).
        if permit.was_sent() {
            context_capture.record(&db_bg, res.as_ref().ok().map(|o| &o.response), declined.as_ref());
        }
        // Already settled; no reply is stored (#48).
        if let Some(d) = &declined {
            if let Err(e) = db_bg.record_usage(&d.usage_record(&sid_bg)) {
                tracing::warn!(session_id = %sid_bg, error = %e, "usage could not be recorded");
            }
        }
        match res {
            Ok(crate::providers::CompletionOutcome { response: mut gen_resp, reasoning }) => {
                permit.settle(&mut gen_resp.metrics);
                let assistant_ev = append_assistant_event(
                    &db_bg, &sid_bg, &gen_resp, reasoning.as_ref(), sw_report.shortened(), &added,
                );
                match &assistant_ev {
                    Ok(_) => {
                        turn.status = "idle";
                        crate::scheduled::events::happened(&db_bg, crate::scheduled::events::Event::ChatReply);
                    }
                    Err(e) => {
                        trace.not_saved();
                        tracing::warn!(session_id = %sid_bg, error = %e, "the reply could not be saved");
                    }
                }
                // The call was made: its usage is recorded, saved reply or not.
                let usage = UsageRecord {
                    id: Uuid::new_v4().to_string(),
                    session_id: sid_bg.clone(),
                    provider: gen_resp.provider_used.clone(),
                    model_id: gen_resp.model_used.clone(),
                    residency: gen_resp.metrics.residency.clone(),
                    input_tokens: gen_resp.metrics.input_tokens,
                    output_tokens: gen_resp.metrics.output_tokens,
                    cached_tokens: gen_resp.metrics.cached_tokens,
                    ttft_ms: gen_resp.metrics.ttft_ms,
                    cold_load_ms: gen_resp.metrics.cold_load_ms,
                    tok_per_sec: gen_resp.metrics.tok_per_sec,
                    cache_hit_rate: gen_resp.metrics.cache_hit_rate,
                    context_used: gen_resp.metrics.context_used,
                    context_limit: gen_resp.metrics.context_limit,
                    est_cost_usd: gen_resp.metrics.est_cost_usd,
                    cost_source: gen_resp.metrics.cost_source.clone(),
                    created_at: Utc::now().to_rfc3339(),
                    cache: crate::db::UsageCacheFields::from_metrics(&gen_resp.metrics),
                };
                // A saved reply is answered as such, recorded usage or not.
                if let Err(e) = db_bg.record_usage(&usage) {
                    tracing::warn!(session_id = %sid_bg, error = %e, "usage could not be recorded");
                }
                match assistant_ev {
                    Ok(ev) => Ok((ev, gen_resp.metrics)),
                    Err(_) => Err(anyhow::Error::new(ReplyNotSaved)),
                }
            }
            Err(err) => Err(err),
        }
    }));
    // The reply is being written: Stop and the next message need not wait.
    drop(gate);

    match handle.await {
        Ok(Ok((assistant_event, metrics))) => Json(serde_json::json!({
            "user_event": user_event,
            "assistant_event": assistant_event,
            "metrics": metrics,
            "compaction": compaction,
            "auto_compaction_notice": auto.told(auto_notice)
        }))
        .into_response(),
        Ok(Err(e)) if e.is::<ReplyNotSaved>() => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string(), "user_event": user_event })),
        )
            .into_response(),
        Ok(Err(e)) => match e.downcast_ref::<Declined>() {
            Some(d) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": d.chat_message(), "declined": d.to_json(), "user_event": user_event })),
            )
                .into_response(),
            None => (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": crate::autocompact::explain_too_long(e.to_string()),
                    "user_event": user_event
                })),
            )
                .into_response(),
        },
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Task panicked: {}", e) })),
        )
            .into_response(),
    }
}

/// A spend refusal as an HTTP response (nothing was sent upstream).
fn spend_refusal(e: &crate::spend::SpendError) -> axum::response::Response {
    crate::trace_log::spend_refused();
    (e.status(), Json(e.to_json())).into_response()
}

/// Start a run for a server-derived principal label. Request limits may
/// only lower the server's limits.
fn start_run(
    principal_label: &str,
    req_usd: Option<f64>,
    req_steps: Option<u32>,
) -> Result<crate::spend::Run, axum::response::Response> {
    let limits = crate::spend::RunLimits::from_env().map_err(|e| spend_refusal(&e))?;
    Ok(crate::spend::Run::start(principal_label, limits.lowered(req_usd, req_steps)))
}

/// The reply to a chat message its privacy level does not let go: the
/// sentence, and what the page needs to offer a way on. Nothing was stored.
fn refused_by_privacy(
    state: &AppState,
    session_id: &str,
    provider: &str,
    model_id: &str,
    privacy_class: &str,
    // The level as it was chosen, whatever a switch says: for the words only.
    chosen_class: &str,
    endpoint: Option<&str>,
) -> Option<axum::response::Response> {
    let refusal = crate::providers::privacy_refusal_at(privacy_class, provider, endpoint)?;
    // The chat's own level says why where it would refuse by itself.
    let chats = state.db.get_session(session_id).ok().flatten().is_some_and(|s| crate::privacy::stricter(crate::privacy::API_OK, &s.privacy_class) == chosen_class);
    let of = if chats { crate::privacy::Of::Chat } else { crate::privacy::Of::Request };
    let own = crate::providers::privacy_refusal_at(chosen_class, provider, endpoint).map(|r| r.of(of));
    let refusal = crate::privacy::explain(&state.db, refusal, own);
    // Trace (#48): metadata only.
    crate::trace_log::Turn::start(&state.db, session_id, provider, model_id, privacy_class)
        .stopped_early(crate::trace_log::Status::Refused, crate::trace_log::ErrorClass::RefusedBeforeSending);
    let body = serde_json::json!({
        "error": refusal.to_string(),
        "privacy_refused": { "class": refusal.class, "destination": refusal.destination_word() }
    });
    Some((StatusCode::BAD_REQUEST, Json(body)).into_response())
}

/// One-call run (a chat reply, a /v1 call, a bot reply): start a run and
/// reserve for `req`.
fn reserve_for(
    state: &AppState,
    principal_label: &str,
    req: &GenerationRequest,
    history: &crate::providers::replay::ReplayHistory,
) -> Result<crate::spend::Permit, axum::response::Response> {
    let run = start_run(principal_label, None, None)?;
    // Priced on the body that will be sent, replayed reasoning included.
    crate::spend::reserve_with_history(&state.db, &run, req, history).map_err(|e| spend_refusal(&e))
}

/// The sizes of what TOOL adds to these messages, the explanation level's instructions
/// included.
fn added_by_tool(
    explanation_level: &str,
    messages: &[crate::providers::ChatMessage],
    profile: Option<&crate::runtime::small_window::SmallWindowProfile>,
    report: &crate::runtime::small_window::SmallWindowReport,
) -> crate::runtime::small_window::Added {
    let explanation = crate::providers::explanation_system_prompt(explanation_level);
    crate::runtime::small_window::Added::measure(explanation, messages, profile, report)
}

/// Save an assistant reply (#64). Reasoning goes to its own table, never into
/// the event payload, so no transcript read path can return it; the payload
/// only says `has_reasoning`.
fn append_assistant_event(
    db: &Database,
    session_id: &str,
    resp: &crate::providers::GenerationResponse,
    reasoning: Option<&crate::providers::replay::ReasoningRecord>,
    shortened: Option<crate::runtime::small_window::Shortened>,
    added: &crate::runtime::small_window::Added,
) -> anyhow::Result<crate::db::EventRecord> {
    let mut payload = serde_json::json!({
        "text": resp.text,
        "provider": resp.provider_used,
        "model": resp.model_used,
        "metrics": resp.metrics
    });
    // The built-in reply is made in the gateway: no model is sent the text.
    if resp.provider_used != "local_builtin" {
        payload["added_by_tool"] = serde_json::to_value(added)?;
    }
    if reasoning.is_some() {
        payload["has_reasoning"] = serde_json::Value::Bool(true);
    }
    if let Some(s) = shortened {
        payload["shortened"] = serde_json::to_value(s)?;
    }
    let ev = db.append_event(session_id, "assistant", &resp.model_used, "message", payload, false)?;
    if let Some(r) = reasoning {
        // The reply is stored: a failure here is not a reply that was lost.
        let kept = serde_json::to_value(r).map_err(anyhow::Error::from);
        if let Err(e) = kept.and_then(|r| db.save_event_reasoning(session_id, &ev.id, &r)) {
            tracing::warn!(session_id, error = %e, "the reasoning of a reply could not be saved");
        }
    }
    Ok(ev)
}

/// Hard wall-clock cap for one streamed chat run. Runs no longer depend on a
/// connected browser (#55), so a run that is not streamed has a total limit
/// (`net::Waits`). A streamed reply has none here: `net::ReplyWait` ends it,
/// with a total only from outside, and keeps what had arrived.
fn run_limit(req: &GenerationRequest) -> Option<std::time::Duration> {
    let streamed = crate::providers::is_local_engine(&req.provider);
    (!streamed).then(|| crate::providers::net::waits().stream_total_outside)
}

enum RunOutcome {
    Completed(crate::providers::CompletionOutcome),
    /// Refused by policy before any upstream call (Local Only, egress, endpoint).
    Blocked(String),
    Failed(String),
    /// A streamed reply that broke off or reached a time limit: what had
    /// arrived, and why.
    Unfinished(String, String),
    /// The provider declined the request (#48). Already settled.
    Declined(Box<Declined>),
    /// Run was cancelled while producing; nothing more to do.
    Cancelled,
}

/// What to say when a line of an engine's stream is its error: `error` holds
/// an object or a string and there are no choices. The engine's own words are
/// scrubbed and cut short like its other errors.
fn stream_error_line(v: &serde_json::Value) -> Option<String> {
    let error = &v["error"];
    let has_choices = v["choices"].as_array().is_some_and(|c| !c.is_empty());
    if has_choices || !(error.is_object() || error.is_string()) {
        return None;
    }
    let said = error.as_str().or_else(|| error["message"].as_str()).unwrap_or_default();
    let said = crate::providers::scrub_upstream_error(said.trim(), "");
    let mut why = "The engine reported an error while it was replying.".to_string();
    if !said.is_empty() {
        why.push_str(" It said: ");
        why.push_str(&said);
        if !said.ends_with(['.', '!', '?']) {
            why.push('.');
        }
    }
    Some(why)
}

fn frame_to_sse(epoch: &str, f: &Frame) -> SseEvent {
    SseEvent::default()
        .id(format!("{}:{}", epoch, f.seq))
        .event(f.event.clone())
        .data(f.data.clone())
}

struct AttachStream {
    hub: RunHub,
    session_id: String,
    epoch: String,
    pending: std::collections::VecDeque<SseEvent>,
    live: Option<tokio::sync::broadcast::Receiver<Frame>>,
    last_seq: u64,
    done: bool,
}

impl AttachStream {
    fn push_frames(&mut self, frames: &[Frame]) {
        for f in frames {
            if self.done || f.seq <= self.last_seq {
                continue;
            }
            self.last_seq = f.seq;
            self.pending.push_back(frame_to_sse(&self.epoch, f));
            if is_terminal_event(&f.event) {
                self.done = true;
                self.live = None;
                self.hub.mark_seen(&self.session_id, &self.epoch);
            }
        }
    }

    fn push_reset(&mut self, snap: &RunSnapshot) {
        self.pending.push_back(
            SseEvent::default()
                .id(snap.cursor.clone())
                .event("reset")
                .data(serde_json::json!({ "run": snap }).to_string()),
        );
    }

    fn apply(&mut self, a: Attachment) {
        if a.reset {
            self.push_reset(&a.snapshot);
            self.epoch = a.snapshot.epoch.clone();
            // A finished run's reset still carries its terminal frame.
            self.last_seq = a.replay.first().map(|f| f.seq - 1).unwrap_or(a.snapshot.seq);
        }
        self.live = if a.snapshot.state == RunState::Working { a.live } else { None };
        self.push_frames(&a.replay);
        if self.live.is_none() {
            self.done = true;
        }
    }
}

/// SSE body for a run: `snapshot`, then `reset` or the missed frames, then
/// live frames until the run ends. Every run frame carries `id: <epoch>:<seq>`
/// (usable as `?cursor=` or `Last-Event-ID`). Dropping this stream only drops
/// the subscriber; the run itself keeps going.
fn run_sse_response(
    hub: RunHub,
    session_id: String,
    status: &str,
    needs_you_unknown: bool,
    a: Attachment,
) -> axum::response::Response {
    let mut st = AttachStream {
        hub,
        session_id: session_id.clone(),
        epoch: a.snapshot.epoch.clone(),
        pending: std::collections::VecDeque::new(),
        live: None,
        last_seq: 0,
        done: false,
    };
    st.pending.push_back(SseEvent::default().event("snapshot").data(
        serde_json::json!({ "session_id": session_id, "status": status, "needs_you_unknown": needs_you_unknown, "run": a.snapshot, "reset": a.reset })
            .to_string(),
    ));
    if !a.reset {
        // Replay starts right after the caller's cursor (or from the start).
        st.last_seq = a.replay.first().map(|f| f.seq - 1).unwrap_or(a.snapshot.seq);
    }
    st.apply(a);

    let stream = futures_util::stream::unfold(st, |mut st| async move {
        loop {
            if let Some(ev) = st.pending.pop_front() {
                return Some((Ok::<_, Infallible>(ev), st));
            }
            if st.done {
                return None;
            }
            let rx = st.live.as_mut()?;
            match rx.recv().await {
                Ok(f) => st.push_frames(std::slice::from_ref(&f)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    // Fell behind the live queue: catch up from the replay
                    // buffer (or reset) under the hub lock.
                    let cursor = Cursor { epoch: st.epoch.clone(), seq: st.last_seq };
                    match st.hub.attach(&st.session_id, Some(&cursor)) {
                        Some(a) => st.apply(a),
                        None => return None,
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}

fn session_has_open_needs_you(state: &AppState, session_id: &str) -> anyhow::Result<bool> {
    Ok(state
        .inbox
        .snapshot(&state.db)?
        .needs_you
        .iter()
        .any(|c| c.session_id == session_id))
}

/// Whether the chat has a card waiting; `None` when that could not be read
/// and a reply is being written, which is answered with all the same so that
/// it can be shown and stopped. With no such reply a failed read is an error.
fn needs_you_of(state: &AppState, session_id: &str, working: bool) -> Result<Option<bool>, axum::response::Response> {
    match session_has_open_needs_you(state, session_id) {
        Ok(needs_you) => Ok(Some(needs_you)),
        Err(_) if working => Ok(None),
        Err(e) => Err(inbox_unread(&e)),
    }
}

/// `GET /api/sessions/{id}/run`: registry status and live run snapshot.
async fn get_session_run(State(state): State<AppState>, Path(session_id): Path<String>) -> impl IntoResponse {
    let session = match state.db.get_session(&session_id) {
        Ok(Some(s)) => s,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "Session not found" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let run = state.agents.runs.snapshot(&session_id);
    let working = run.as_ref().is_some_and(|r| r.state == RunState::Working);
    let needs_you = match needs_you_of(&state, &session_id, working) {
        Ok(needs_you) => needs_you,
        Err(unread) => return unread,
    };
    let status = session_status(run.as_ref(), &session.status, needs_you.unwrap_or(false));
    Json(serde_json::json!({ "session_id": session_id, "status": status, "needs_you_unknown": needs_you.is_none(), "run": run }))
        .into_response()
}

#[derive(Debug, Deserialize)]
struct AttachQuery {
    cursor: Option<String>,
}

/// `GET /api/sessions/{id}/attach?cursor=<epoch>:<seq>` (or `Last-Event-ID`):
/// re-attach to a session's run after a reload or a closed browser.
async fn attach_session_run(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(q): Query<AttachQuery>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let session = match state.db.get_session(&session_id) {
        Ok(Some(s)) => s,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "Session not found" }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    };
    let raw = q.cursor.or_else(|| {
        headers
            .get("last-event-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    });
    let cursor = match raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(r) => match Cursor::parse(r) {
            Some(c) => Some(c),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "cursor must look like <epoch>:<seq>" })),
                )
                    .into_response()
            }
        },
    };
    let hub = state.agents.runs.clone();
    // Read before attaching: attaching marks a finished reply as seen.
    let working = hub.snapshot(&session_id).is_some_and(|r| r.state == RunState::Working);
    let needs_you = match needs_you_of(&state, &session_id, working) {
        Ok(needs_you) => needs_you,
        Err(unread) => return unread,
    };
    let unknown = needs_you.is_none();
    let needs_you = needs_you.unwrap_or(false);
    match hub.attach(&session_id, cursor.as_ref()) {
        Some(a) => {
            let status = session_status(Some(&a.snapshot), &session.status, needs_you);
            run_sse_response(hub, session_id, status, unknown, a)
        }
        None => {
            // No run in memory (never streamed here, or from before a
            // restart): the persisted events are the whole story.
            let status = session_status(None, &session.status, needs_you);
            let mut evs = vec![SseEvent::default().event("snapshot").data(
                serde_json::json!({ "session_id": session_id, "status": status, "needs_you_unknown": unknown, "run": null, "reset": cursor.is_some() })
                    .to_string(),
            )];
            if cursor.is_some() {
                evs.push(SseEvent::default().event("reset").data(
                    serde_json::json!({ "run": null, "status": status }).to_string(),
                ));
            }
            let stream = futures_util::stream::iter(evs.into_iter().map(Ok::<_, Infallible>));
            Sse::new(stream).into_response()
        }
    }
}

/// `POST /api/sessions/{id}/cancel`: the Stop button. Aborts the generation
/// task (dropping the upstream request, so nothing keeps running or billing).
async fn cancel_session_run(State(state): State<AppState>, Path(session_id): Path<String>) -> impl IntoResponse {
    // Also keeps the part already written and pauses the message queue (#110).
    let (outcome, saved) = crate::chat_queue::stop(&state, &session_id).await;
    match outcome {
        CancelOutcome::Cancelled => {
            let _ = state.db.update_session_status(&session_id, "cancelled");
            Json(serde_json::json!({ "cancelled": true, "status": "cancelled", "saved": saved })).into_response()
        }
        CancelOutcome::TooLate => Json(serde_json::json!({
            "cancelled": false,
            "status": "working",
            "reason": "The reply already finished and is being saved."
        }))
        .into_response(),
        CancelOutcome::NotRunning => Json(serde_json::json!({
            "cancelled": false,
            "status": state.agents.runs.snapshot(&session_id).map(|r| r.state),
            "reason": "Nothing is running in this chat."
        }))
        .into_response(),
    }
}

/// Server-Sent Events streaming endpoint for chat replies (`POST /api/sessions/{id}/messages/stream`).
/// Emits `snapshot`, `meta`, `delta`, then one of `done` / `error` / `cancelled`; enforces Local Only,
/// egress and budget caps; reports honest `ttft_source` labels. The run belongs to the gateway
/// (#55): a client disconnect only drops this subscriber; `POST /sessions/{id}/cancel` stops it,
/// and `GET /sessions/{id}/attach` resumes watching from a cursor.
async fn send_message_stream(
    State(state): State<AppState>,
    principal: crate::principal::Principal,
    Path(session_id): Path<String>,
    Json(req): Json<SendMessageReq>,
) -> impl IntoResponse {
    // The queue holds the chat's lock when it calls `stream_message`; a typed
    // message takes it here.
    own_task(tokio::spawn(async move {
        let _gate = crate::chat_queue::lock(&state, &session_id).await;
        stream_message(state, principal, session_id, req).await
    }))
    .await
}

/// One streamed chat turn. A typed message and a queued one (#110) both go
/// through here, so they pass the same checks.
pub(crate) async fn stream_message(
    state: AppState,
    principal: crate::principal::Principal,
    session_id: String,
    req: SendMessageReq,
) -> axum::response::Response {
    let stops = crate::chat_queue::stops(&state, &session_id);
    let session = match state.db.get_session(&session_id) {
        Ok(Some(s)) => s,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Session not found" })),
            )
                .into_response()
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response()
        }
    };

    let provider = req.provider.unwrap_or(session.provider.clone());
    let model_id = req.model_id.unwrap_or(session.model_id.clone());
    let (privacy_class, kept_class) = crate::privacy::levels(
        &state.db,
        &[&session.privacy_class, req.privacy_class.as_deref().unwrap_or(&session.privacy_class)],
    );
    // The privacy level, before the message is stored (also for a queued one).
    if let Some(refused) = refused_by_privacy(&state, &session_id, &provider, &model_id, &privacy_class, &crate::privacy::chosen_for_words(&state.db, Some(&session.privacy_class), req.privacy_class.as_deref().unwrap_or(&session.privacy_class)), req.endpoint.as_deref()) {
        return refused;
    }
    let explanation_level = req.explanation_level.unwrap_or(session.explanation_level.clone());
    let context_limit = req.context_limit.unwrap_or(16384);
    // Enforce GGUF integrity gate (#25) on streaming path too.
    if let Some(refusal) = model_integrity_refusal(&state, &session_id, &[&model_id]) {
        return refusal;
    }

    // Automatic compaction (#145): a local engine may be asked for its window.
    // Waited for here, before anything is reserved or stored.
    let target = crate::autocompact::Target {
        provider: &provider,
        model: &model_id,
        stated: req.context_limit,
        endpoint: req.endpoint.as_deref(),
    };
    let owner_privacy = principal.is_owner().then_some(kept_class.as_str());
    let asked = crate::autocompact::ask(&state, &session_id, &target, &req.text, owner_privacy).await;
    let reported = asked.as_ref().map(|a| &a.window);
    let sw_profile =
        crate::autocompact::cut_profile(&state, &session_id, &target, reported, &req.text, owner_privacy.is_some());
    // Read after the wait.
    let running = state.db.get_session(&session_id).ok().flatten().is_none_or(|s| s.status == "running");

    // One run per session: reserve before the user message is stored.
    let hub = state.agents.runs.clone();
    let epoch = match hub.begin(&session_id) {
        Ok(e) => e,
        Err(busy) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "This chat is still working on a reply. Wait for it, or press Stop first.",
                    "status": "working",
                    "cursor": format!("{}:0", busy.epoch),
                })),
            )
                .into_response()
        }
    };
    // From here on a panic ends the run; moved into the task that writes.
    let writing = EndOnPanic {
        hub: hub.clone(),
        db: state.db.clone(),
        session_id: session_id.clone(),
        epoch: epoch.clone(),
    };
    #[cfg(test)]
    panic_at(&session_id, "reserved");

    let user_event = match crate::chat_queue::user_event(
        &state.db,
        &session_id,
        &req.text,
        req.pinned.unwrap_or(false),
        req.queued.as_ref(),
    ) {
        Ok(e) => e,
        Err(e) => {
            hub.abandon(&session_id, &epoch);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response()
        }
    };

    // An older send without streaming that ends now leaves the status alone.
    next_turn(&state, &session_id);
    let _ = state.db.update_session_status(&session_id, "running");

    let cut = sw_profile.as_ref().filter(|p| p.active).map(|p| &p.truncation);
    let auto = crate::autocompact::decide(&state, &session_id, asked, req.context_limit, cut, running);
    // Trace (#48): metadata only.
    let trace = crate::trace_log::Turn::start(&state.db, &session_id, &provider, &model_id, &privacy_class);
    let (mut messages, compaction, _compiled_tokens, mut replay_history) =
        match auto.compile(&state.db, &session_id, context_limit) {
            Ok(v) => v,
            Err(e) => {
                hub.abandon(&session_id, &epoch);
                trace.stopped_early(crate::trace_log::Status::Failed, crate::trace_log::ErrorClass::Internal);
                let _ = state.db.update_session_status(&session_id, "error");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response();
            }
        };
    trace.prepared(compaction.is_some());
    let auto_notice = auto.notice(compaction.is_some());
    // Curated memory (#35): remember the strictest privacy this chat was sent with.
    crate::memory::curated::record_send_privacy(&state, &session_id, &kept_class);
    // Owner-approved reference notes (#35), before the small-window budget.
    let notes_used = crate::memory::curated::inject_reference_notes(
        state.durable.memory_store(), &principal, &session_id, &kept_class, sw_profile.as_ref(),
        &mut messages, &mut replay_history,
    );
    // Skills the owner turned on for this chat (#41), after the notes block.
    let skills_used = crate::skill_packs::prompt::inject_active_skills(
        &state.db, &principal, &session_id, sw_profile.as_ref(), usize::from(notes_used > 0),
        &mut messages, &mut replay_history,
    );
    let sw_report = match &sw_profile {
        Some(p) => crate::runtime::small_window::apply_small_window_profile_to_messages(
            &mut messages,
            &mut replay_history,
            p,
        ),
        None => Default::default(),
    };
    if sw_report.applied {
        tracing::info!(
            profile = %sw_profile.as_ref().map_or("", |p| p.profile_id.as_str()),
            system_bytes_total = sw_report.system_bytes_total,
            system_tokens_est = sw_report.system_tokens_est,
            messages_truncated = sw_report.messages_truncated,
            current_user_message_over_budget = sw_report.current_user_message_over_budget,
            "small_window_profile_applied"
        );
    }
    let added = added_by_tool(&explanation_level, &messages, sw_profile.as_ref(), &sw_report);

    let gen_req = GenerationRequest {
        provider: provider.clone(),
        model_id: model_id.clone(),
        endpoint: req.endpoint.clone(),
        privacy_class: privacy_class.clone(),
        explanation_level,
        messages,
        temperature: 0.4,
        max_tokens: 4096,
        context_limit,
    };

    // Spend gate (#71), before anything is sent. The local streaming path
    // below is free but still counts as the run's step.
    let permit = match reserve_for(&state, &principal.label(), &gen_req, &replay_history) {
        Ok(p) => p,
        Err(resp) => {
            trace.stopped_early(crate::trace_log::Status::Refused, crate::trace_log::ErrorClass::SpendRefused);
            hub.abandon(&session_id, &epoch);
            let _ = state.db.update_session_status(&session_id, "idle");
            return resp;
        }
    };
    let context_capture = crate::context_view::Capture::new(
        &state.db, &session_id, &user_event, &gen_req, &replay_history,
        crate::context_view::Injected {
            notes: notes_used,
            skills: skills_used,
            preamble: sw_profile.as_ref().filter(|_| sw_report.applied).map(|p| p.preamble.as_str()),
            limit_stated: req.context_limit.is_some(),
        },
    );
    let (was_warm, cold_load_ms) = state.warm_pool.ensure_warm(&provider, &model_id);

    // Subscribe this response before the task starts so it sees every frame.
    let attachment = match hub.attach(&session_id, Some(&Cursor { epoch: epoch.clone(), seq: 0 })) {
        Some(a) => a,
        None => {
            trace.stopped_early(crate::trace_log::Status::Failed, crate::trace_log::ErrorClass::Internal);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "run registry lost the new run" })),
            )
                .into_response()
        }
    };
    let state_bg = state.clone();
    let db_bg = state.db.clone();
    let vault_bg = state.vault.clone();
    let sid_bg = session_id.clone();
    let hub_bg = hub.clone();
    let epoch_bg = epoch.clone();

    let handle = tokio::spawn(trace.clone().scope(async move {
      let _writing = writing;
      let emit = |event: &str, data: serde_json::Value| hub_bg.publish(&sid_bg, &epoch_bg, event, data);
      // Producer body keeps its previous indentation so the diff stays reviewable.
      let produce = async {
        let sent = emit(
            "meta",
            serde_json::json!({
                "session_id": sid_bg,
                "user_event": user_event,
                "compaction": compaction,
                "auto_compaction_notice": auto.in_first_frame(&auto_notice),
                "provider": gen_req.provider,
                "model": gen_req.model_id,
                "privacy_class": gen_req.privacy_class,
            }),
        );
        if sent {
            auto.told(auto_notice.clone());
        }

        #[cfg(test)]
        panic_at(&sid_bg, "writing");

        // Stop pressed while the message was being prepared: nothing is sent.
        if crate::chat_queue::hold_back(&state_bg, &sid_bg, stops) {
            // Nothing was written yet, so there is nothing to keep.
            hub_bg.cancel_keeping(&sid_bg, |_, _, _| true);
            let _ = db_bg.update_session_status(&sid_bg, "cancelled");
            return RunOutcome::Cancelled;
        }

        // Egress canary check: never allow workspace canary token in outbound payloads
        if gen_req
            .messages
            .iter()
            .any(|m| crate::egress::contains_canary(&m.content))
        {
            return RunOutcome::Blocked(format!(
                "Blocked by egress gateway: workspace canary secret detected in outbound payload to '{}'.",
                gen_req.provider
            ));
        }

        // Validate custom endpoint (SSRF/metadata check) before any upstream request
        if let Some(ep) = gen_req.endpoint.as_deref().filter(|e| !e.trim().is_empty()) {
            if let Err(e) = crate::providers::validate_endpoint(&gen_req.provider, ep, false) {
                return RunOutcome::Blocked(e.to_string());
            }
        }

        // Local engines stream. `start_local_stream` resolves the endpoint,
        // claims the permit (one call per permit, bound to this endpoint),
        // validates, redacts and sends (#101 review).
        let streamed_result = if crate::providers::is_local_engine(&gen_req.provider) {
            use futures_util::StreamExt;
            match crate::providers::start_local_stream(&gen_req, &permit).await {
                    crate::providers::LocalStreamStart::Blocked(msg) => return RunOutcome::Blocked(msg),
                    crate::providers::LocalStreamStart::Failed(e) => Some(Err(e)),
                    crate::providers::LocalStreamStart::Sent { resp: r, plan, start, mut wait } => {
                        let mut byte_stream = r.bytes_stream();
                        let mut raw_buf: Vec<u8> = Vec::new();
                        let mut full_text = String::new();
                        // <think> is never shown, even split across chunks (#64).
                        let mut think = crate::providers::replay::ThinkFilter::new();
                        let mut ttft_ms: Option<f64> = None;
                        let mut chunk_count: i64 = 0;
                        let mut stream_err: Option<String> = None;
                        // The reply is finished only once the engine has said so, with
                        // `[DONE]` or a `finish_reason`, and no error.
                        let mut ended = false;
                        let mut engine_error: Option<String> = None;
                        let mut closed = false;
                        // When the last piece came, and the same if the wait for
                        // more then ran out, so that the silence is not measured.
                        let mut last_piece = std::time::Duration::ZERO;
                        let mut quiet_after: Option<std::time::Duration> = None;
                        // What the engine says about the model and why it stopped (#48).
                        let mut answered: Option<String> = None;
                        let mut stop = crate::providers::replay::Stop::Complete;
                        let mut engine_timings = None;

                        let mut too_slow = None;
                        'read: loop {
                            let next = wait.within(byte_stream.next()).await;
                            match next {
                                Ok(Some(Ok(bytes))) => {
                                    wait.received();
                                    raw_buf.extend_from_slice(&bytes);
                                }
                                Ok(Some(Err(e))) => {
                                    stream_err = Some(format!("Upstream stream interrupted: {}", e.without_url()));
                                    break;
                                }
                                Ok(None) => {
                                    closed = true;
                                    // A last line with no line break is still a line.
                                    if !raw_buf.is_empty() {
                                        raw_buf.push(b'\n');
                                    }
                                }
                                Err(slow) => {
                                    // A reply the engine has ended is whole: only the
                                    // connection was left open.
                                    if ended {
                                        quiet_after = Some(last_piece);
                                    } else {
                                        too_slow = Some(slow);
                                    }
                                    break;
                                }
                            }
                            while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
                                let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
                                let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
                                if let Some(payload) = line.strip_prefix("data:") {
                                    let data = payload.trim();
                                    if data == "[DONE]" {
                                        ended = true;
                                        break 'read;
                                    }
                                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(data) {
                                        if let Some(why) = stream_error_line(&v) {
                                            engine_error = Some(why);
                                            break 'read;
                                        }
                                        // Some servers send an empty reason with every piece.
                                        let reason = v["choices"][0]["finish_reason"].as_str();
                                        let ends = reason.is_some_and(|r| !r.is_empty());
                                        ended |= ends;
                                        let piece = crate::providers::net::is_piece(&v);
                                        if piece {
                                            wait.heard();
                                        }
                                        if piece || ends {
                                            last_piece = start.elapsed();
                                        }
                                        answered = answered.or_else(|| crate::providers::reported_model(&v["model"]));
                                        crate::providers::engine_timings::note(&mut engine_timings, &gen_req.provider, gen_req.endpoint.as_deref(), &v);
                                        {
                                            use crate::providers::replay::Stop;
                                            match (crate::providers::replay::openai_stop(&v["choices"][0]), &mut stop) {
                                                (Stop::Complete, _) => {}
                                                // Refusal text arrives in pieces.
                                                (
                                                    Stop::Declined { explanation: Some(more), .. },
                                                    Stop::Declined { explanation: Some(so_far), .. },
                                                ) => so_far.push_str(&more),
                                                (_, Stop::Declined { .. }) => {}
                                                (next, _) => stop = next,
                                            }
                                            // Nothing of a filtered reply is shown after this.
                                            if matches!(&stop, Stop::Declined { category: Some(c), .. } if c == "content_filter") {
                                                break 'read;
                                            }
                                        }
                                        if let Some(raw_delta) =
                                            v["choices"][0]["delta"]["content"].as_str()
                                        {
                                            let shown = think.push(raw_delta);
                                            let delta = shown.as_str();
                                            if !delta.is_empty() {
                                                if ttft_ms.is_none() {
                                                    ttft_ms =
                                                        Some(start.elapsed().as_secs_f64() * 1000.0);
                                                }
                                                chunk_count += 1;
                                                full_text.push_str(delta);
                                                if !emit(
                                                    "delta",
                                                    serde_json::json!({
                                                        "delta": delta,
                                                        "ttft_ms": ttft_ms,
                                                        "ttft_source": "measured",
                                                        "tok_per_sec_source": "estimated",
                                                    }),
                                                ) {
                                                    return RunOutcome::Cancelled;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if closed {
                                break;
                            }
                        }

                        // Why the reply is not a finished one, if it is not.
                        let broken = engine_error.or_else(|| {
                            (!ended).then(|| stream_err.unwrap_or_else(|| "The engine stopped before the reply was finished.".into()))
                        });
                        // Text held back while checking for a split tag.
                        let tail = think.finish();
                        if !tail.is_empty() && broken.is_none() && too_slow.is_none() {
                            // White space alone is not the first words.
                            if ttft_ms.is_none() && !tail.trim().is_empty() {
                                ttft_ms = Some(quiet_after.unwrap_or_else(|| start.elapsed()).as_secs_f64() * 1000.0);
                            }
                            full_text.push_str(&tail);
                            if !emit(
                                "delta",
                                serde_json::json!({
                                    "delta": tail,
                                    "ttft_ms": ttft_ms,
                                    "ttft_source": ttft_ms.map(|_| "measured"),
                                    "tok_per_sec_source": "estimated",
                                }),
                            ) {
                                return RunOutcome::Cancelled;
                            }
                        }

                        // Never fall back to generate_completion after any delta was emitted
                        // (prevents double-generation and duplicated UI text).
                        let declined = matches!(stop, crate::providers::replay::Stop::Declined { .. });
                        if let Some(slow) = too_slow.filter(|_| !declined) {
                            return RunOutcome::Unfinished(full_text, slow.to_string());
                        }
                        if let Some(why) = broken.filter(|_| !declined) {
                            return RunOutcome::Unfinished(full_text, why);
                        } else {
                            // Stored text is exactly what was streamed. Only a
                            // leading think block is reasoning; a pre-filled
                            // template (lone </think>) is not split here.
                            let stored_text = full_text.clone();
                            let reasoning_text = think.reasoning();
                            let elapsed_sec = quiet_after.unwrap_or_else(|| start.elapsed()).as_secs_f64().max(0.001);
                            let est_out = ((full_text.len() as f64) / 4.0)
                                .ceil()
                                .max(chunk_count as f64) as i64;
                            let tok_per_sec =
                                ((est_out as f64) / elapsed_sec * 10.0).round() / 10.0;
                            // With no words shown, the time is the whole reply's.
                            let (reply_ttft, ttft_source) = match ttft_ms {
                                Some(first) => (first, "measured"),
                                None => (elapsed_sec * 1000.0, "upper_bound_full_response"),
                            };
                            let mut metrics = crate::providers::GenerationMetrics {
                                input_tokens: plan.approx_input_tokens,
                                output_tokens: est_out,
                                cached_tokens: 0,
                                cache_write_tokens: 0,
                                cache_reported: false,
                                prefix: None,
                                ttft_ms: (reply_ttft * 10.0).round() / 10.0,
                                ttft_source: ttft_source.into(),
                                cold_load_ms,
                                tok_per_sec,
                                // The stream path counts the tokens itself.
                                tok_per_sec_source: crate::providers::engine_timings::ESTIMATED.into(),
                                engine_timings,
                                cache_hit_rate: 0.0,
                                context_used: plan.approx_input_tokens + est_out,
                                context_limit: gen_req.context_limit,
                                est_cost_usd: 0.0,
                                cost_source: "estimated".into(),
                                residency: "Local".into(),
                                warm_start: was_warm,
                                usage_reported: false,
                                model_answered: answered,
                                cut_off: false,
                            };
                            crate::providers::label_destination(&gen_req, &mut metrics);
                            crate::providers::observe_session_prefix(&sid_bg, &mut metrics, plan.fingerprint.clone());
                            let output_started = !stored_text.is_empty();
                            let outcome = crate::providers::CompletionOutcome {
                                response: crate::providers::GenerationResponse {
                                    text: stored_text,
                                    metrics,
                                    model_used: gen_req.model_id.clone(),
                                    provider_used: gen_req.provider.clone(),
                                },
                                reasoning: crate::providers::replay::think_record(&gen_req, reasoning_text),
                            };
                            let mut finished = crate::providers::finish_call(&gen_req, outcome, stop, output_started, "");
                            if let Some(d) = finished.as_mut().err().and_then(|e| e.downcast_mut::<Declined>()) {
                                crate::providers::settle_declined(&gen_req, &permit, d);
                                crate::trace_log::call_finished(None, true, false, Some(d));
                            }
                            Some(finished)
                        }
                    }
            }
        } else {
            None
        };

        let final_res = match streamed_result {
            Some(r) => r,
            // The chat has a Stop button.
            None => match crate::providers::net::with_stop(crate::providers::generate_session_completion(
                &sid_bg, &gen_req, &permit, &replay_history, &vault_bg, was_warm, cold_load_ms,
            ))
            .await
            {
                Ok(outcome) => {
                    let gen_resp = &outcome.response;
                    let ttft_src = if gen_resp.metrics.ttft_source.is_empty() {
                        "upper_bound_full_response".to_string()
                    } else {
                        gen_resp.metrics.ttft_source.clone()
                    };
                    let mut start_idx = 0;
                    let text = &gen_resp.text;
                    while start_idx < text.len() {
                        let mut end_idx = (start_idx + 12).min(text.len());
                        while end_idx < text.len() && !text.is_char_boundary(end_idx) {
                            end_idx += 1;
                        }
                        let piece = &text[start_idx..end_idx];
                        if !emit(
                            "delta",
                            serde_json::json!({
                                "delta": piece,
                                "ttft_ms": gen_resp.metrics.ttft_ms,
                                "ttft_source": ttft_src,
                                "tok_per_sec_source": gen_resp.metrics.tok_per_sec_source,
                            }),
                        ) {
                            return RunOutcome::Cancelled;
                        }
                        start_idx = end_idx;
                    }
                    Ok(outcome)
                }
                Err(e) => Err(e),
            },
        };
        match final_res {
            Ok(r) => RunOutcome::Completed(r),
            Err(e) => match e.downcast::<Declined>() {
                Ok(d) => RunOutcome::Declined(Box::new(d)),
                Err(e) => RunOutcome::Failed(e.to_string()),
            },
        }
      };

      let outcome = match run_limit(&gen_req) {
          None => produce.await,
          Some(limit) => tokio::time::timeout(limit, produce).await.unwrap_or_else(|_| {
              RunOutcome::Failed(format!(
                  "Stopped: no finished reply within {}.",
                  crate::providers::net::spoken(limit)
              ))
          }),
      };

      trace.replied(permit.was_sent(), match &outcome { RunOutcome::Completed(o) => Some(&o.response), _ => None }, matches!(outcome, RunOutcome::Cancelled));
      // A request that was refused before it left is not recorded (#48).
      if permit.was_sent() {
          let reply = match &outcome {
              RunOutcome::Completed(o) => Some(&o.response),
              _ => None,
          };
          let declined = match &outcome {
              RunOutcome::Declined(d) => Some(d.as_ref()),
              _ => None,
          };
          context_capture.record(&db_bg, reply, declined);
      }

      // Policy blocks keep the old `idle` row status; real failures `error`.
      let fail_run = |db_status: &str, msg: String| {
          if hub_bg.begin_finish(&sid_bg, &epoch_bg) {
              let _ = db_bg.update_session_status(&sid_bg, db_status);
              hub_bg.finish(&sid_bg, &epoch_bg, RunState::Failed, "error", serde_json::json!({ "error": msg }));
          }
      };
      match outcome {
            RunOutcome::Cancelled => {}
            RunOutcome::Completed(crate::providers::CompletionOutcome { response: mut gen_resp, reasoning }) => {
                // The call finished: record its cost even if Stop won the race.
                permit.settle(&mut gen_resp.metrics);
                // From here the reply is saved exactly once; Stop is too late.
                if !hub_bg.begin_finish(&sid_bg, &epoch_bg) {
                    trace.stop_won();
                    return;
                }
                let assistant_ev = append_assistant_event(
                    &db_bg, &sid_bg, &gen_resp, reasoning.as_ref(), sw_report.shortened(), &added,
                );
                if assistant_ev.is_err() {
                    trace.not_saved();
                }
                let usage = UsageRecord {
                    id: Uuid::new_v4().to_string(),
                    session_id: sid_bg.clone(),
                    provider: gen_resp.provider_used.clone(),
                    model_id: gen_resp.model_used.clone(),
                    residency: gen_resp.metrics.residency.clone(),
                    input_tokens: gen_resp.metrics.input_tokens,
                    output_tokens: gen_resp.metrics.output_tokens,
                    cached_tokens: gen_resp.metrics.cached_tokens,
                    ttft_ms: gen_resp.metrics.ttft_ms,
                    cold_load_ms: gen_resp.metrics.cold_load_ms,
                    tok_per_sec: gen_resp.metrics.tok_per_sec,
                    cache_hit_rate: gen_resp.metrics.cache_hit_rate,
                    context_used: gen_resp.metrics.context_used,
                    context_limit: gen_resp.metrics.context_limit,
                    est_cost_usd: gen_resp.metrics.est_cost_usd,
                    cost_source: gen_resp.metrics.cost_source.clone(),
                    created_at: Utc::now().to_rfc3339(),
                    cache: crate::db::UsageCacheFields::from_metrics(&gen_resp.metrics),
                };
                let _ = db_bg.record_usage(&usage);
                let _ = db_bg.update_session_status(&sid_bg, if assistant_ev.is_ok() { "idle" } else { "error" });
                if assistant_ev.is_ok() { crate::scheduled::events::happened(&db_bg, crate::scheduled::events::Event::ChatReply); }
                hub_bg.finish(
                    &sid_bg,
                    &epoch_bg,
                    RunState::Done,
                    "done",
                    serde_json::json!({
                        "assistant_event": assistant_ev.ok(),
                        "metrics": gen_resp.metrics,
                        "compaction": compaction,
                        "auto_compaction_notice": auto_notice,
                    }),
                );
            }
            RunOutcome::Blocked(msg) => fail_run("idle", msg),
            RunOutcome::Failed(msg) => fail_run("error", crate::autocompact::explain_too_long(msg)),
            // Kept like a stopped reply, saved once: a Stop that won saves it.
            RunOutcome::Unfinished(partial, why) => {
                if hub_bg.begin_finish(&sid_bg, &epoch_bg) {
                    #[cfg(test)]
                    stop_while_saving(&hub_bg, &sid_bg);
                    let mut msg = crate::autocompact::explain_too_long(why);
                    // Says that the chat now holds what was shown.
                    let mut saved = false;
                    if !partial.trim().is_empty() {
                        let mut payload = serde_json::json!({
                            "text": format!("{partial}\n\n{}", crate::chat_queue::CUT_OFF),
                            "provider": gen_req.provider,
                            "model": gen_req.model_id,
                            "stopped_early": true,
                            "added_by_tool": added,
                        });
                        if let Some(s) = sw_report.shortened() {
                            payload["shortened"] = serde_json::json!(s);
                        }
                        saved = db_bg.append_event(&sid_bg, "assistant", &gen_req.model_id, "message", payload, false).is_ok();
                        msg.push_str(if saved { " What had arrived is kept." } else { " What had arrived could not be saved." });
                    }
                    let _ = db_bg.update_session_status(&sid_bg, "error");
                    let data = serde_json::json!({ "error": msg, "saved": saved });
                    hub_bg.finish(&sid_bg, &epoch_bg, RunState::Failed, "error", data);
                }
            }
            // No reply is stored; the text already shown is not kept (#48).
            RunOutcome::Declined(d) => {
                let _ = db_bg.record_usage(&d.usage_record(&sid_bg));
                if hub_bg.begin_finish(&sid_bg, &epoch_bg) {
                    let _ = db_bg.update_session_status(&sid_bg, "error");
                    hub_bg.finish(
                        &sid_bg,
                        &epoch_bg,
                        RunState::Failed,
                        "error",
                        serde_json::json!({ "error": d.chat_message(), "declined": d.to_json() }),
                    );
                }
            }
      }
    }));
    hub.set_abort(&session_id, &epoch, handle.abort_handle());

    let status = if hub.is_working(&session_id) { "working" } else { "idle" };
    run_sse_response(hub, session_id, status, false, attachment)
}

#[derive(Debug, Deserialize)]
struct PinReq {
    pinned: bool,
}

async fn pin_event(
    State(state): State<AppState>,
    Path(event_id): Path<String>,
    Json(req): Json<PinReq>,
) -> impl IntoResponse {
    match state.db.set_event_pinned(&event_id, req.pinned) {
        Ok(()) => Json(serde_json::json!({ "ok": true, "event_id": event_id, "pinned": req.pinned })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct UsageQuery {
    session_id: Option<String>,
}

async fn list_usage(
    State(state): State<AppState>,
    Query(q): Query<UsageQuery>,
) -> impl IntoResponse {
    match state.db.list_usage(q.session_id.as_deref()) {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

async fn get_usage_budgets(State(state): State<AppState>) -> impl IntoResponse {
    // Same numbers the spend gate checks (#71): settled + reserved.
    (StatusCode::OK, Json(crate::spend::budget_rows(&state.db))).into_response()
}

// ---------- Phase 2 Handlers: Teams ----------

async fn teams_run(
    State(state): State<AppState>,
    principal: crate::principal::Principal,
    Json(mut req): Json<TeamProjectRequest>,
) -> impl IntoResponse {
    // What the run's record keeps, and what it is run with.
    let kept_class = crate::privacy::to_save(&state.db, &[&req.privacy_class]);
    let asked_class = crate::privacy::chosen(&[&req.privacy_class]);
    req.privacy_class = crate::privacy::effective(&state.db, &[&req.privacy_class]);
    // Where the level asked for refuses a member by itself, it is the one named.
    let own_refusal = req.participants.iter().filter(|p| !p.muted).find_map(|p| {
        crate::providers::privacy_refusal_for(&kept_class, &p.provider, p.endpoint.as_deref())?;
        let in_force = crate::providers::privacy_refusal_for(&req.privacy_class, &p.provider, p.endpoint.as_deref())?;
        let own = crate::providers::privacy_refusal_for(&asked_class, &p.provider, p.endpoint.as_deref()).map(|r| r.of(crate::privacy::Of::Team));
        let why = crate::privacy::explain(&state.db, in_force, own);
        Some(format!("'{}' cannot take part in this team. {why}", p.display_name))
    });
    let team_models: Vec<&str> = req.participants.iter().map(|p| p.model_id.as_str()).collect();
    if let Some(refusal) = model_integrity_refusal(&state, "teams_run", &team_models) {
        return refusal;
    }
    let usable_gb = state
        .discovery
        .read()
        .unwrap()
        .as_ref()
        .map(|d| d.recommendations.usable_compute_gb)
        // 0: not known, also before the first scan.
        .unwrap_or(0.0);

    // One spend run for the whole team (#71); max_budget_usd may only lower it.
    let run = match start_run(&principal.label(), req.max_budget_usd, None) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    // Trace (#48): one turn for the team, a model call for each member asked.
    let call = run_team_project(&req, &state.vault, &state.db, &run, usable_gb);
    let team = crate::trace_log::Origin::Team;
    match crate::trace_log::traced(team, &state.db, "", None, &req.privacy_class, Result::is_ok, call).await {
        Ok(res) => {
            let mut payload = serde_json::to_value(&res).unwrap_or(serde_json::Value::Null);
            if let Some(level) = payload.get_mut("privacy_class") {
                *level = serde_json::json!(kept_class);
            }
            let _ = state.db.save_team_run(
                &res.id,
                &res.task,
                &kept_class,
                &res.status,
                &payload,
            );
            Json(res).into_response()
        }
        // A member declined: the run stops, and no other model takes its
        // place (#48).
        Err(e) if e.is::<Declined>() => {
            let body = e.downcast_ref::<Declined>().map(|d| {
                serde_json::json!({ "error": d.message(), "declined": d.to_json() })
            });
            (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
        }
        Err(e) => {
            // A privacy refusal is said with its cause; any other error as it is.
            let why = match own_refusal {
                Some(own) if e.to_string().contains("cannot take part in this team.") && e.to_string().contains("messages only go to") => own,
                _ => e.to_string(),
            };
            (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": why }))).into_response()
        }
    }
}

async fn list_teams_runs(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.list_team_runs() {
        Ok(list) => Json(list).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

// ---------- Phase 3 Handlers: Sandbox, Approvals, Audit, Egress, High-Stakes ----------

// Canonical tool-call layer (#63): validation lives in crate::tools.
async fn sandbox_exec(
    principal: crate::principal::Principal,
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let main_ws = state.config.data_dir.join("workspace");
    let _ = std::fs::create_dir_all(&main_ws);
    // An agent with its own worktree (#32) runs there; a broken one is refused.
    let ws = match crate::worktrees::agent_lifecycle::exec_workspace(&state.db, &main_ws, &principal) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let (code, v) = crate::tools::sandbox_exec(&state.db, &ws, &headers, &body).await;
    (code, Json(v)).into_response()
}

async fn tool_call_handler(
    principal: crate::principal::Principal,
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let main_ws = state.config.data_dir.join("workspace");
    let _ = std::fs::create_dir_all(&main_ws);
    let ws = match crate::worktrees::agent_lifecycle::exec_workspace(&state.db, &main_ws, &principal) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let (code, v) = crate::tools::tool_call(&state.db, &ws, &headers, &body).await;
    (code, Json(v)).into_response()
}

async fn tool_metrics_handler(State(state): State<AppState>) -> impl IntoResponse {
    Json(crate::tools::metrics_report(&state.db))
}

async fn list_approvals(_owner: crate::principal::OwnerOnly, State(state): State<AppState>) -> impl IntoResponse {
    match state.db.list_approvals() {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

const INBOX_UNREAD: &str = "Could not read what needs you.";

fn inbox_unread(cause: &anyhow::Error) -> axum::response::Response {
    tracing::warn!(cause = %format!("{cause:#}"), "{INBOX_UNREAD}");
    (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": INBOX_UNREAD }))).into_response()
}

async fn get_inbox_snapshot(State(state): State<AppState>) -> axum::response::Response {
    match state.inbox.snapshot(&state.db) {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(e) => inbox_unread(&e),
    }
}

async fn stream_inbox_counts(State(state): State<AppState>) -> impl IntoResponse {
    let stream = futures_util::stream::unfold((state, true), |(state, first)| async move {
        if !first {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        // No counts are sent for an inbox that could not be read.
        let ev = match state.inbox.snapshot(&state.db) {
            Ok(snapshot) => SseEvent::default()
                .event("counts")
                .data(serde_json::to_string(&snapshot.counts).unwrap_or_else(|_| "{}".into())),
            Err(_) => SseEvent::default().event("counts-unknown").data("{}"),
        };
        Some((Ok::<SseEvent, Infallible>(ev), (state, false)))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[derive(Debug, Deserialize)]
pub(crate) struct CreateInboxCardReq {
    pub(crate) session_id: String,
    pub(crate) kind: crate::inbox::InboxCardKind,
    pub(crate) title: String,
    pub(crate) summary: String,
    pub(crate) provider: Option<String>,
    pub(crate) ttl_minutes: Option<i64>,
}

/// What `POST /api/inbox/cards` checks, and the storing. The MCP `ask_user`
/// tool goes through it too.
pub(crate) fn create_card_checked(
    state: &AppState,
    principal: &crate::principal::Principal,
    req: CreateInboxCardReq,
) -> Result<crate::inbox::InboxCard, (StatusCode, String)> {
    // One agent cannot flood the owner's inbox and bury other cards.
    if !principal.is_owner()
        && state.inbox.count_open_cards(&req.session_id).unwrap_or(usize::MAX) >= crate::principal::MAX_OPEN_AGENT_CARDS
    {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            format!("{} cards from this chat are already waiting for the owner. Wait for answers first.", crate::principal::MAX_OPEN_AGENT_CARDS),
        ));
    }
    // Who asked comes from the sign-in; the body has no field for it.
    state
        .inbox
        .create_card_for(
            principal.as_agent(),
            &req.session_id,
            req.kind,
            &req.title,
            &req.summary,
            req.provider,
            req.ttl_minutes.unwrap_or(15),
            &state.vault,
        )
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))
}

async fn create_inbox_card(
    principal: crate::principal::Principal,
    State(state): State<AppState>,
    Json(req): Json<CreateInboxCardReq>,
) -> impl IntoResponse {
    match create_card_checked(&state, &principal, req) {
        Ok(card) => (StatusCode::CREATED, Json(card)).into_response(),
        Err((status, said)) => (status, Json(serde_json::json!({ "error": said }))).into_response(),
    }
}

pub(crate) const NOT_PERMITTED_QUESTIONS: &str = "Only an agent token with the inbox.cards permission can use this.";

/// The signed-in agent's own questions, if its token has `inbox.cards`.
pub(crate) fn questions_for(
    state: &AppState,
    principal: &crate::principal::Principal,
) -> Result<crate::inbox::MyQuestions, (StatusCode, String)> {
    let agent = principal
        .as_agent()
        .filter(|a| a.caps.contains(&crate::principal::Cap::InboxCards))
        .ok_or_else(|| (StatusCode::FORBIDDEN, NOT_PERMITTED_QUESTIONS.to_string()))?;
    state.inbox.questions_of(&agent.id).map_err(|e| {
        tracing::warn!(cause = %format!("{e:#}"), "Could not read an agent's questions.");
        (StatusCode::INTERNAL_SERVER_ERROR, "Could not read your questions.".to_string())
    })
}

/// The asking agent's own questions and the owner's answers (#33). The
/// principal is from the sign-in, never from the request.
pub(crate) async fn my_inbox_questions(
    principal: crate::principal::Principal,
    State(state): State<AppState>,
) -> axum::response::Response {
    match questions_for(&state, &principal) {
        Ok(questions) => Json(questions).into_response(),
        Err((status, said)) => crate::principal::json_error(status, &said),
    }
}

// No `Debug`: it would print the secret.
#[derive(Deserialize)]
struct SubmitInboxSecretReq {
    payload_hash: String,
    secret: String,
}

async fn submit_inbox_secret(
    _owner: crate::principal::OwnerOnly,
    State(state): State<AppState>,
    Path(card_id): Path<String>,
    Json(req): Json<SubmitInboxSecretReq>,
) -> impl IntoResponse {
    match state
        .inbox
        .submit_secret(&card_id, &req.payload_hash, &req.secret, &state.vault, &state.db)
    {
        Ok((card, kept)) => {
            if let Some(provider) = &card.provider {
                crate::balances::key_stored(&state.db, provider);
            }
            let notice = crate::sandbox::why_not_hidden(&req.secret);
            Json(serde_json::json!({ "ok": true, "card": card, "notice": notice, "kept": kept })).into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct AnswerInboxQuestionReq {
    payload_hash: String,
    answer: String,
}

async fn answer_inbox_question(
    _owner: crate::principal::OwnerOnly,
    State(state): State<AppState>,
    Path(card_id): Path<String>,
    Json(req): Json<AnswerInboxQuestionReq>,
) -> impl IntoResponse {
    match state
        .inbox
        .resolve_question(&card_id, &req.payload_hash, &req.answer, &state.db)
    {
        Ok(card) => Json(serde_json::json!({ "ok": true, "card": card })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct DecideInboxApprovalReq {
    payload_hash: String,
    code: String,
    decision: String,
}

async fn decide_inbox_approval(
    crate::principal::OwnerOnly(owner): crate::principal::OwnerOnly,
    State(state): State<AppState>,
    Path(card_id): Path<String>,
    Json(req): Json<DecideInboxApprovalReq>,
) -> impl IntoResponse {
    // Server-derived: a `decided_by` in the body is ignored.
    let who = owner.label();
    let who = who.as_str();
    match state.inbox.decide_approval_card(
        &card_id,
        &req.payload_hash,
        &req.code,
        &req.decision,
        who,
        &state.db,
    ) {
        Ok(approved) => Json(serde_json::json!({ "ok": true, "approval": approved })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct ApprovalDecideReq {
    decision: String, // approved | denied
}

async fn decide_approval(
    crate::principal::OwnerOnly(owner): crate::principal::OwnerOnly,
    State(state): State<AppState>,
    Path(code): Path<String>,
    Json(req): Json<ApprovalDecideReq>,
) -> impl IntoResponse {
    if code.eq_ignore_ascii_case("yes") {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Bare 'yes' is never accepted for exec approvals. Supply the exact single-use code." })),
        )
            .into_response();
    }
    if !matches!(req.decision.as_str(), "approved" | "denied") {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "decision must be 'approved' or 'denied'." })),
        )
            .into_response();
    }
    // Server-derived: a `decided_by` in the body is ignored.
    let by = owner.label();
    match state.db.decide_approval(&code, &req.decision, &by, None) {
        Ok(crate::db::ApprovalOutcome::Decided(updated)) => Json(updated).into_response(),
        // Without a binding, only OpenSpec approvals come back BoundElsewhere.
        Ok(crate::db::ApprovalOutcome::BoundElsewhere(_)) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "Change proposals are approved from the Change proposals panel, which shows the exact text being approved. Nothing was approved; denying by code still works." })),
        )
            .into_response(),
        Ok(crate::db::ApprovalOutcome::NotFound) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "Pending approval not found or already used." }))).into_response(),
        Ok(crate::db::ApprovalOutcome::LockedOut { retry_after_secs }) => (
            StatusCode::TOO_MANY_REQUESTS,
            [(axum::http::header::RETRY_AFTER, retry_after_secs.to_string())],
            Json(serde_json::json!({
                "error": format!(
                    "Too many wrong approval codes. Approvals are locked for about {} minute(s). Nothing was approved.",
                    (retry_after_secs + 59) / 60
                ),
                "retry_after_secs": retry_after_secs
            })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

async fn list_audit_log(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.list_audit_log() {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

async fn egress_check(
    State(state): State<AppState>,
    Json(req): Json<EgressCheckRequest>,
) -> impl IntoResponse {
    match check_egress(&state.db, &req) {
        Ok(res) => Json(res).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

async fn list_egress_log(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.list_egress_log() {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct RedTeamReq {
    model_name: Option<String>,
}

async fn egress_red_team(
    State(state): State<AppState>,
    Json(req): Json<RedTeamReq>,
) -> impl IntoResponse {
    let model = req.model_name.unwrap_or_else(|| "qwen3-4b-local".into());
    match run_egress_red_team_suite(&state.db, &model) {
        Ok(report) => Json(report).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

async fn high_stakes_check(Json(req): Json<HighStakesCheckRequest>) -> impl IntoResponse {
    let res = evaluate_high_stakes_policy(&req);
    let status = if res.allowed_to_ship {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    (status, Json(res)).into_response()
}

async fn messaging_channels(_: crate::principal::OwnerOnly) -> impl IntoResponse {
    Json(channel_list())
}

// A future messaging bridge checks its senders itself before it calls this.
async fn messaging_inbound(
    crate::principal::OwnerOnly(owner): crate::principal::OwnerOnly,
    State(state): State<AppState>,
    Json(req): Json<InboundTextRequest>,
) -> impl IntoResponse {
    // Server-derived, as in `decide_approval`: a sender in the body is ignored.
    match handle_inbound_message(&state.db, &state.messaging, &owner.label(), &req) {
        Ok(res) => Json(res).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

// ---------- Phase 7 Handlers: Blackboard & Shared Workspace Invites ----------

async fn blackboard_list(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.blackboard.docs.read().unwrap().clone())
}

async fn blackboard_edit(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<EditBoardReq>,
) -> impl IntoResponse {
    match state.blackboard.apply_edit(&id, &req) {
        Some(doc) => Json(doc).into_response(),
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "Board not found" }))).into_response(),
    }
}

async fn blackboard_restore(
    State(state): State<AppState>,
    Path((id, version)): Path<(String, usize)>,
) -> impl IntoResponse {
    match state.blackboard.restore_version(&id, version) {
        Some(doc) => Json(doc).into_response(),
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "Board or version not found" }))).into_response(),
    }
}

async fn blackboard_invite(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<CreateInviteReq>,
) -> impl IntoResponse {
    match state.blackboard.create_invite(&id, &req) {
        Some(inv) => Json(inv).into_response(),
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "Board not found" }))).into_response(),
    }
}

// ---------- Phase 8 Handlers: Offline Mode 3 & Idempotent Outbox ----------

async fn offline_preflight(State(state): State<AppState>) -> impl IntoResponse {
    let sess_count = state.db.list_sessions().map(|v| v.len()).unwrap_or(1);
    Json(state.offline.run_preflight(sess_count, crate::privacy::airplane_on(&state.db)))
}

async fn offline_outbox_list(State(state): State<AppState>) -> impl IntoResponse {
    Json(serde_json::json!({
        "airplane_mode": crate::privacy::airplane_on(&state.db),
        "cached_sessions": state.offline.cached_sessions.read().unwrap().clone(),
        "outbox": state.offline.outbox.read().unwrap().clone()
    }))
}

#[derive(Debug, Deserialize)]
struct OutboxEnqueueReq {
    idempotency_key: String,
    operation: String,
    payload: String,
}

async fn offline_outbox_enqueue(
    State(state): State<AppState>,
    Json(req): Json<OutboxEnqueueReq>,
) -> impl IntoResponse {
    let item = state
        .offline
        .enqueue_outbox(&req.idempotency_key, &req.operation, &req.payload);
    Json(item)
}

async fn offline_reconnect(State(state): State<AppState>) -> impl IntoResponse {
    let (newly_executed, items) = state.offline.reconnect_and_flush();
    Json(serde_json::json!({
        "ok": true,
        "newly_executed": newly_executed,
        "outbox": items
    }))
}

// ---------- Phase 9 Handlers: Security Audit ----------

async fn hardening_audit(State(state): State<AppState>) -> impl IntoResponse {
    Json(run_security_audit(
        &state.config.bind_addr(),
        state.config.telemetry_enabled,
    ))
}




// ---------- Live Pricing Catalog & Unified OpenAI-Compatible /v1 Proxy ----------

#[derive(Debug, Deserialize)]
struct PricingQuery {
    q: Option<String>,
    limit: Option<usize>,
}

async fn get_pricing_catalog(
    State(state): State<AppState>,
    Query(q): Query<PricingQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let snap = state.pricing.snapshot(q.q.as_deref(), limit);
    (StatusCode::OK, Json(snap)).into_response()
}

async fn sync_pricing_catalog(State(state): State<AppState>) -> impl IntoResponse {
    if let Some(why) = crate::pricing::held_words(&state.db) {
        let held = serde_json::json!({ "error": why });
        return (StatusCode::FORBIDDEN, Json(held)).into_response();
    }
    // Explicit authenticated user action; still egress-logged (deny-by-default
    // means every outbound destination is recorded and explainable).
    let _ = state.db.record_egress(
        "pricing_sync",
        "harnessd",
        "openrouter.ai",
        0,
        true,
        false,
        false,
        "User-triggered pricing catalog sync (opt-in).",
    );
    match state.pricing.sync_unless_airplane(&state.db).await {
        Ok(n) => {
            // Spend gate price rows for OpenRouter models (#71), 7-day expiry.
            let all = state.pricing.snapshot(None, usize::MAX).models;
            let rows = crate::spend::prices::record_openrouter_sync(&state.db, &all);
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "synced",
                    "models_synced": n,
                    "price_rows_written": rows.as_ref().ok(),
                    "price_rows_error": rows.as_ref().err().map(|e| e.to_string()),
                    "source": "openrouter_live_catalog"
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// Verifier-gated cascade (#71): see cascade.rs.

// ---------- Harness Engine (Pi / OMP / DeepSeek / MiniMax-MiMo) Endpoints ----------

/// What reasoning replay actually does (#64), for the engine status page.
fn reasoning_replay_status() -> serde_json::Value {
    serde_json::json!({
        "replayed_to": ["claude"],
        "stored_not_replayed": ["gemini", "openai_compatible_remote", "local_think_tags"],
        "hidden_from_transcript": true,
        "after_compaction_or_branch": "dropped"
    })
}

async fn get_harness_engine_status(State(state): State<AppState>) -> impl IntoResponse {
    let prefix_hash = crate::harness_engine::compute_stable_prefix_hash(
        crate::providers::explanation_system_prompt("Standard"),
    );
    // Fail closed for this status view too (#71): an unreadable ledger or an
    // invalid / zero cap shows as "fell back", never as within budget.
    let spent_of = |p: &str| crate::spend::provider_spent(&state.db, p).unwrap_or(f64::INFINITY);
    let cap_of = |p: &str| Some(crate::spend::provider_cap(p).ok().filter(|c| *c > 0.0).unwrap_or(f64::MIN_POSITIVE));
    let or_spent = spent_of("openrouter");
    let gem_spent = spent_of("gemini");
    let or_cap = cap_of("openrouter");
    let gem_cap = cap_of("gemini");
    let or_route = crate::harness_engine::route_with_quota_reserve("openrouter", or_spent, or_cap, "gemini");
    let gem_route = crate::harness_engine::route_with_quota_reserve("gemini", gem_spent, gem_cap, "local_builtin");

    let mut status = serde_json::json!({
            "stable_prefix_sha256_short": prefix_hash,
            "core_tools": crate::harness_engine::tools_schema_for_role(true),
            "coordinator_tools": crate::harness_engine::tools_schema_for_role(false),
            "quota_reserve_status": {
                "openrouter": or_route,
                "gemini": gem_route
            }
        });
    status["reasoning_replay"] = reasoning_replay_status();
    (StatusCode::OK, Json(status)).into_response()
}

#[derive(Debug, Deserialize)]
struct HashlineAnnotateReq {
    content: String,
}

async fn hashline_annotate_handler(Json(req): Json<HashlineAnnotateReq>) -> impl IntoResponse {
    let annotated = crate::harness_engine::hashline_annotate(&req.content);
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "annotated": annotated,
            "line_count": req.content.lines().count()
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct HashlineApplyReq {
    content: String,
    edits: Vec<crate::harness_engine::HashlineEdit>,
}

async fn hashline_apply_handler(Json(req): Json<HashlineApplyReq>) -> impl IntoResponse {
    match crate::harness_engine::hashline_apply(&req.content, &req.edits) {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(e) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// ---------- T3 Code / Orca / OMP / Pi Capability Endpoints ----------

#[derive(Debug, Deserialize)]
struct FastSearchReq {
    query: String,
    root: Option<String>,
    case_sensitive: Option<bool>,
    max_matches: Option<usize>,
}

/// Searches the project folder, as the model's search does.
async fn fast_search_handler(State(state): State<AppState>, Json(req): Json<FastSearchReq>) -> impl IntoResponse {
    let ws = state.config.data_dir.join("workspace");
    let refused = |why: String| (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": why }))).into_response();
    let searched = tokio::task::spawn_blocking(move || {
        crate::worktrees::fast_search_project(
            &ws,
            req.root.as_deref(),
            &req.query,
            req.case_sensitive.unwrap_or(false),
            req.max_matches.unwrap_or(50),
        )
    })
    .await;
    match searched {
        Ok(Ok(res)) => (StatusCode::OK, Json(res)).into_response(),
        Ok(Err(why)) => refused(why),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct DiagnosticsReq {
    workspace: Option<String>,
}

async fn diagnostics_handler(Json(req): Json<DiagnosticsReq>) -> impl IntoResponse {
    let ws = req
        .workspace
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")));
    let report = crate::worktrees::run_diagnostics(&ws);
    (StatusCode::OK, Json(report)).into_response()
}

#[derive(Debug, Deserialize)]
struct SetPermissionReq {
    mode: crate::harness_engine::PermissionMode,
}

async fn get_thread_permission(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let mode = state
        .engine
        .thread_permissions
        .read()
        .ok()
        .and_then(|m| m.get(&id).copied())
        .unwrap_or_default();
    (
        StatusCode::OK,
        Json(serde_json::json!({ "thread_id": id, "mode": mode })),
    )
        .into_response()
}

async fn set_thread_permission(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SetPermissionReq>,
) -> impl IntoResponse {
    if let Ok(mut map) = state.engine.thread_permissions.write() {
        map.insert(id.clone(), req.mode);
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "thread_id": id, "mode": req.mode })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct CheckPermissionReq {
    thread_id: Option<String>,
    mode: Option<crate::harness_engine::PermissionMode>,
    action_kind: String,
    target: String,
}

async fn check_permission_handler(
    State(state): State<AppState>,
    Json(req): Json<CheckPermissionReq>,
) -> impl IntoResponse {
    let mode = req.mode.unwrap_or_else(|| {
        req.thread_id
            .as_deref()
            .and_then(|tid| {
                state
                    .engine
                    .thread_permissions
                    .read()
                    .ok()
                    .and_then(|m| m.get(tid).copied())
            })
            .unwrap_or_default()
    });
    let decision = crate::harness_engine::evaluate_permission(mode, &req.action_kind, &req.target);
    (StatusCode::OK, Json(decision)).into_response()
}

async fn session_tree_handler(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> impl IntoResponse {
    let branches: Vec<_> = state
        .engine
        .session_branches
        .read()
        .map(|l| {
            l.iter()
                .filter(|b| b.parent_session_id == session_id || b.branch_id == session_id)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "session_id": session_id,
            "branches": branches
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct WorktreeQuery {
    repo_path: Option<String>,
    force: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct CreateWorktreeReq {
    repo_path: Option<String>,
    task_id: String,
    base_ref: Option<String>,
}

fn resolve_repo_path(opt: Option<String>) -> std::path::PathBuf {
    opt.map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")))
}

async fn list_worktrees_handler(Query(q): Query<WorktreeQuery>) -> impl IntoResponse {
    let repo = resolve_repo_path(q.repo_path);
    // git and the per-repository lock block: never on an async worker.
    tokio::task::spawn_blocking(move || match crate::worktrees::list_worktrees(&repo) {
        Ok(list) => (StatusCode::OK, Json(serde_json::json!({ "worktrees": list }))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    })
    .await
    .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response())
}

async fn create_worktree_handler(Json(req): Json<CreateWorktreeReq>) -> impl IntoResponse {
    let repo = resolve_repo_path(req.repo_path);
    tokio::task::spawn_blocking(move || match crate::worktrees::create_worktree(&repo, &req.task_id, req.base_ref.as_deref()) {
        Ok(wt) => (StatusCode::CREATED, Json(wt)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    })
    .await
    .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response())
}

async fn diff_worktree_handler(
    Path(id): Path<String>,
    Query(q): Query<WorktreeQuery>,
) -> impl IntoResponse {
    let repo = resolve_repo_path(q.repo_path);
    tokio::task::spawn_blocking(move || match crate::worktrees::diff_worktree(&repo, &id) {
        Ok(diff) => (StatusCode::OK, Json(diff)).into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    })
    .await
    .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response())
}

async fn delete_worktree_handler(
    Path(id): Path<String>,
    Query(q): Query<WorktreeQuery>,
) -> impl IntoResponse {
    let repo = resolve_repo_path(q.repo_path);
    tokio::task::spawn_blocking(move || match crate::worktrees::remove_worktree(&repo, &id, q.force.unwrap_or(false)) {
        Ok(kept) => {
            let mut body = serde_json::json!({ "removed": id });
            if let Some(kept) = kept {
                body["notice"] = kept.note().into();
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    })
    .await
    .unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response())
}

async fn list_external_agents_handler() -> impl IntoResponse {
    // Looking for the programs reads the disk, so not on an async worker.
    match tokio::task::spawn_blocking(crate::worktrees::detect_external_agents).await {
        Ok(agents) => {
            let installed_count = agents.iter().filter(|a| a.installed).count();
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "installed_count": installed_count,
                    "agents": agents
                })),
            )
                .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

// ---------- Nanocode 1.0 / Herdr / Octomind / Pi Kit Handlers ----------

/// Code Mode is confined to the sandbox workspace; `permission_mode` may only
/// narrow the owner-set thread mode (default Supervised). See crate::tools.
async fn code_mode_handler(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let ws = state.config.data_dir.join("workspace");
    let baseline = |tid: Option<&str>| {
        tid.and_then(|t| state.engine.thread_permissions.read().ok().and_then(|m| m.get(t).copied()))
            .unwrap_or_default()
    };
    let (code, v) = crate::tools::code_mode(&ws, &headers, &body, baseline);
    (code, Json(v)).into_response()
}

#[derive(Debug, Deserialize)]
struct GateLogAppendReq {
    step_index: i64,
    tool_name: String,
    input_payload: String,
    status: String,
    output_json: String,
    elapsed_ms: Option<i64>,
}

async fn gatelog_append_handler(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    Json(req): Json<GateLogAppendReq>,
) -> impl IntoResponse {
    match state.durable.append_gatelog_step(
        &run_id,
        req.step_index,
        &req.tool_name,
        &req.input_payload,
        &req.status,
        &req.output_json,
        req.elapsed_ms.unwrap_or(0),
    ) {
        Ok(step) => (StatusCode::CREATED, Json(step)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn gatelog_resume_handler(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
) -> impl IntoResponse {
    match state.durable.resume_gatelog(&run_id) {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn list_lifecycles_handler(State(state): State<AppState>) -> impl IntoResponse {
    let mut items: Vec<_> = state
        .durable
        .lifecycles
        .read()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    items.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
    let blocked_count = items
        .iter()
        .filter(|i| i.state == crate::durable::AgentLifecycleState::Blocked)
        .count();
    let done_count = items
        .iter()
        .filter(|i| i.state == crate::durable::AgentLifecycleState::Done)
        .count();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "blocked_count": blocked_count,
            "done_count": done_count,
            "agents": items
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct UpdateLifecycleReq {
    agent_id: String,
    label: Option<String>,
    state: crate::durable::AgentLifecycleState,
    detail: String,
    worktree: Option<String>,
}

async fn update_lifecycle_handler(
    State(state): State<AppState>,
    Json(req): Json<UpdateLifecycleReq>,
) -> impl IntoResponse {
    let rec = state.durable.update_lifecycle(
        &req.agent_id,
        req.label.as_deref(),
        req.state,
        &req.detail,
        req.worktree,
    );
    (StatusCode::OK, Json(rec)).into_response()
}

async fn list_manifests_handler(State(state): State<AppState>) -> impl IntoResponse {
    let mut list: Vec<_> = state
        .durable
        .manifests
        .read()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    (StatusCode::OK, Json(serde_json::json!({ "manifests": list }))).into_response()
}

async fn upsert_manifest_handler(
    State(state): State<AppState>,
    Json(manifest): Json<crate::durable::AgentManifest>,
) -> impl IntoResponse {
    if let Ok(mut map) = state.durable.manifests.write() {
        map.insert(manifest.name.clone(), manifest.clone());
    }
    (StatusCode::OK, Json(manifest)).into_response()
}

#[derive(Debug, Deserialize)]
struct StoreMemoryReq {
    category: String,
    title: String,
    content: String,
    tags: Option<Vec<String>>,
}

async fn store_memory_handler(
    State(state): State<AppState>,
    Json(req): Json<StoreMemoryReq>,
) -> impl IntoResponse {
    match state.durable.store_memory(
        &req.category,
        &req.title,
        &req.content,
        req.tags.unwrap_or_default(),
    ) {
        Ok(m) => (StatusCode::CREATED, Json(m)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct RecallMemoryReq {
    query: Option<String>,
    limit: Option<usize>,
}

async fn recall_memory_handler(
    State(state): State<AppState>,
    Json(req): Json<RecallMemoryReq>,
) -> impl IntoResponse {
    match state
        .durable
        .recall_memories(req.query.as_deref().unwrap_or(""), req.limit.unwrap_or(10))
    {
        Ok(items) => (StatusCode::OK, Json(serde_json::json!({ "memories": items }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct CheckpointQuery {
    session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateCheckpointReq {
    session_id: String,
    label: String,
    workspace_path: Option<String>,
}

async fn list_checkpoints_handler(
    State(state): State<AppState>,
    Query(q): Query<CheckpointQuery>,
) -> impl IntoResponse {
    match state.durable.list_checkpoints(q.session_id.as_deref()) {
        Ok(items) => (
            StatusCode::OK,
            Json(serde_json::json!({ "checkpoints": items })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn create_checkpoint_handler(
    State(state): State<AppState>,
    Json(req): Json<CreateCheckpointReq>,
) -> impl IntoResponse {
    let events = state
        .db
        .list_events_since(&req.session_id, 0)
        .unwrap_or_default();
    let ws = resolve_repo_path(req.workspace_path);
    let main_ws = state.config.data_dir.join("workspace");
    // A new data folder has none yet. If it cannot be made, the checkpoint
    // records no git state.
    let _ = std::fs::create_dir_all(&main_ws);
    match state
        .durable
        .create_checkpoint(&req.session_id, &req.label, events.len(), &ws, &main_ws)
    {
        Ok(cp) => (StatusCode::CREATED, Json(cp)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// ---------- pi-context-kit / Oh My Hermes / Cosmic Stack Optimus / Swarms AOP ----------

#[derive(Debug, Deserialize)]
struct PruneContextReq {
    turns: Vec<crate::harness_engine::ContextTurn>,
    keep_recent: Option<usize>,
    tool_output_char_threshold: Option<usize>,
}

async fn prune_context_handler(Json(req): Json<PruneContextReq>) -> impl IntoResponse {
    let res = crate::harness_engine::prune_stale_context_zero_llm(
        &req.turns,
        req.keep_recent.unwrap_or(6),
        req.tool_output_char_threshold.unwrap_or(1200),
    );
    (StatusCode::OK, Json(res)).into_response()
}

async fn list_model_chains_handler(State(state): State<AppState>) -> impl IntoResponse {
    let chains = state
        .engine
        .model_chains
        .read()
        .map(|m| m.clone())
        .unwrap_or_default();
    (StatusCode::OK, Json(serde_json::json!({ "chains": chains }))).into_response()
}

#[derive(Debug, Deserialize)]
struct SetModelChainReq {
    category: String,
    entries: Vec<crate::harness_engine::ModelChainEntry>,
}

async fn set_model_chain_handler(
    State(state): State<AppState>,
    Json(req): Json<SetModelChainReq>,
) -> impl IntoResponse {
    if let Ok(mut map) = state.engine.model_chains.write() {
        map.insert(req.category.clone(), req.entries.clone());
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({ "category": req.category, "entries": req.entries })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct VerifyLaneReq {
    lane_id: String,
    exit_code: Option<i32>,
    evidence_output: Option<String>,
}

async fn verify_lane_completion_handler(Json(req): Json<VerifyLaneReq>) -> impl IntoResponse {
    let check = crate::harness_engine::verify_lane_completion(
        &req.lane_id,
        req.exit_code,
        req.evidence_output.as_deref().unwrap_or(""),
    );
    let status = if check.verified {
        StatusCode::OK
    } else {
        StatusCode::CONFLICT
    };
    (status, Json(check)).into_response()
}

#[derive(Debug, Deserialize)]
struct ClassifyActionReq {
    action: String,
}

/// Why an owner task was made from an action. Fixed words: the task is listed
/// and shown on the phone, so none of the action is repeated.
const OWNER_STEP_REASON: &str = "Optimus guardrail paused an action that seems to hold a password, PIN, one-time code, key or token, card detail, social security number or captcha. It never types these.";

async fn classify_action_handler(
    State(state): State<AppState>,
    Json(req): Json<ClassifyActionReq>,
) -> impl IntoResponse {
    let class = crate::harness_engine::classify_action_reversibility(&req.action);
    let mut created_owner_task = None;
    if class == crate::harness_engine::ActionReversibility::OwnerOnlySecret {
        let task = crate::harness_engine::OwnerTask {
            id: Uuid::new_v4().to_string(),
            title: "Human-only sensitive step required".into(),
            reason: OWNER_STEP_REASON.into(),
            status: "waiting_for_owner".into(),
            created_at: Utc::now().to_rfc3339(),
        };
        if let Ok(mut list) = state.engine.owner_tasks.write() {
            list.push(task.clone());
        }
        created_owner_task = Some(task);
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "action": req.action,
            "classification": class,
            "requires_owner_approval": class != crate::harness_engine::ActionReversibility::Reversible,
            "owner_task": created_owner_task
        })),
    )
        .into_response()
}

async fn list_owner_tasks_handler(State(state): State<AppState>) -> impl IntoResponse {
    let tasks = state
        .engine
        .owner_tasks
        .read()
        .map(|l| l.clone())
        .unwrap_or_default();
    (StatusCode::OK, Json(serde_json::json!({ "owner_tasks": tasks }))).into_response()
}

#[derive(Debug, Deserialize)]
struct CreateOwnerTaskReq {
    title: String,
    reason: String,
}

async fn create_owner_task_handler(
    State(state): State<AppState>,
    Json(req): Json<CreateOwnerTaskReq>,
) -> impl IntoResponse {
    let task = crate::harness_engine::OwnerTask {
        id: Uuid::new_v4().to_string(),
        title: req.title,
        reason: req.reason,
        status: "waiting_for_owner".into(),
        created_at: Utc::now().to_rfc3339(),
    };
    if let Ok(mut list) = state.engine.owner_tasks.write() {
        list.push(task.clone());
    }
    (StatusCode::CREATED, Json(task)).into_response()
}

async fn list_aop_mcp_tools_handler(State(state): State<AppState>) -> impl IntoResponse {
    let manifests = state
        .durable
        .manifests
        .read()
        .map(|m| m.values().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let tools: Vec<serde_json::Value> = manifests
        .into_iter()
        .map(|m| {
            serde_json::json!({
                "name": format!("harness_agent_{}", m.name),
                "description": m.description,
                "protocol": "mcp/aop-v1",
                "model": m.model,
                "permission_mode": m.permission_mode,
                "max_budget_usd": m.max_budget_usd,
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "task": { "type": "string", "description": "Task specification for this specialist agent" },
                        "worktree": { "type": "string", "description": "Optional isolated git worktree branch" }
                    },
                    "required": ["task"]
                }
            })
        })
        .collect();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "protocol": "swarms-aop/mcp-v1",
            "tool_count": tools.len(),
            "tools": tools
        })),
    )
        .into_response()
}

// ---------- SuperBot (Open-Source Grok Bot Teammates) Handlers ----------

async fn list_bots_handler(State(state): State<AppState>) -> impl IntoResponse {
    match state.superbot.list_bots() {
        Ok(bots) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "bots": bots,
                "avatar_shapes": crate::superbot::AVATAR_SHAPES,
                "avatar_colors": crate::superbot::AVATAR_COLORS
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct CreateBotReq {
    name: String,
    job: String,
    avatar_shape: Option<String>,
    avatar_color: Option<String>,
    harness_adapter: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    screen_enabled: Option<bool>,
}

async fn create_bot_handler(
    State(state): State<AppState>,
    Json(req): Json<CreateBotReq>,
) -> impl IntoResponse {
    match state.superbot.create_bot(
        &req.name,
        &req.job,
        req.avatar_shape.as_deref(),
        req.avatar_color.as_deref(),
        req.harness_adapter.as_deref(),
        req.provider.as_deref(),
        req.model.as_deref(),
        req.screen_enabled,
    ) {
        Ok(bot) => (StatusCode::CREATED, Json(bot)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct UpdateBotConfigReq {
    provider: Option<String>,
    model: Option<String>,
    harness_adapter: Option<String>,
    screen_enabled: Option<bool>,
    status: Option<String>,
}

async fn update_bot_config_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateBotConfigReq>,
) -> impl IntoResponse {
    match state.superbot.update_bot_config(
        &id,
        req.provider.as_deref(),
        req.model.as_deref(),
        req.harness_adapter.as_deref(),
        req.screen_enabled,
        req.status.as_deref(),
    ) {
        Ok(bot) => (StatusCode::OK, Json(bot)).into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn list_bot_messages_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.superbot.list_messages(&id) {
        Ok(messages) => {
            let handoffs = bot_handoff::running_for(&state, &id);
            (StatusCode::OK, Json(serde_json::json!({ "messages": messages, "handoffs": handoffs }))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct SendBotMessageReq {
    content: String,
    simulate_only: Option<bool>,
}

/// What is said instead of a message that the owner-only word list matches. Fixed words: none of the message is repeated.
const HELD_BACK: &str = "A message was held back because it seems to contain a password, PIN, one-time code, key or token, card detail, social security number or captcha. It was not saved or sent to a model.";
const HELD_BACK_NEXT: &str = "Take it out and send again.";
const PAUSED: &str = "I stopped before doing anything.";

fn looks_secret(text: &str) -> bool {
    crate::harness_engine::classify_action_reversibility(text)
        == crate::harness_engine::ActionReversibility::OwnerOnlySecret
}

/// The check every way to a bot's turn passes before anything is written.
/// `bots` are those the text would start. When it is held back this is the
/// answer to the sender; the caller stores only fixed words.
fn hold_back(bots: &[&crate::superbot::BotProfile], text: &str) -> Option<serde_json::Value> {
    if bots.is_empty() || !looks_secret(text) {
        return None;
    }
    Some(serde_json::json!({
        "held_back": true,
        "notice": format!("{HELD_BACK} {HELD_BACK_NEXT}"),
    }))
}

/// One turn of a bot, however it was started, with its state kept true.
async fn execute_bot_turn(
    state: &AppState,
    bot: &crate::superbot::BotProfile,
    user_text: &str,
    simulate_only: bool,
) -> Result<(String, String, f64, bool), (StatusCode, String)> {
    use crate::durable::AgentLifecycleState::{Done, Idle};
    // Each way here holds such text back first; this catches one that did not.
    if looks_secret(user_text) {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, format!("{HELD_BACK} {HELD_BACK_NEXT}")));
    }
    let mut turn = BotTurn::start(state, &bot.id, &bot.name);
    let call = run_bot_turn(state, bot, user_text, simulate_only);
    // Trace (#48). A simulated reply asks no model.
    let out = if simulate_only {
        call.await
    } else {
        let (origin, class) = (crate::trace_log::Origin::Bot, crate::privacy::effective(&state.db, &[]));
        let asked = Some((bot.provider.as_str(), bot.model.as_str()));
        crate::trace_log::traced(origin, &state.db, "", asked, &class, Result::is_ok, call).await
    };
    match &out {
        Ok((.., true)) => turn.end("done", Done, REPLY_CUT_OFF),
        Ok(_) => turn.end("done", Done, "Replied cleanly"),
        Err(_) => turn.end("idle", Idle, TURN_FAILED),
    }
    out
}

async fn run_bot_turn(
    state: &AppState,
    bot: &crate::superbot::BotProfile,
    user_text: &str,
    simulate_only: bool,
) -> Result<(String, String, f64, bool), (StatusCode, String)> {
    let memories = state.superbot.list_memories(&bot.id).unwrap_or_default();
    let routines = state.superbot.list_routines(&bot.id).unwrap_or_default();

    let mem_block = if memories.is_empty() {
        "No saved memories yet.".to_string()
    } else {
        memories
            .iter()
            .map(|m| format!("- {}", m.content))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let routine_block = if routines.is_empty() {
        "No scheduled routines.".to_string()
    } else {
        routines
            .iter()
            .map(|r| format!("- {} ({}): {}", r.name, r.cron_expr, r.prompt))
            .collect::<Vec<_>>()
            .join("\n")
    };

    if simulate_only {
        return Ok((
            format!(
                "**{}** ({}) received your request.\n\n**Job:** {}\n**Active Memories:** {}\n**Routines:** {}",
                bot.name,
                bot.model,
                bot.job,
                memories.len(),
                routines.len()
            ),
            bot.model.clone(),
            0.0,
            false,
        ));
    }

    let failed = |e: String| (StatusCode::INTERNAL_SERVER_ERROR, e);
    crate::model_integrity::gate_chat_request(&state.db, &bot.id, &[&bot.model]).map_err(failed)?;

    let prompt = format!(
        "You are {}, a teammate Bot inside Harness (SuperBot mode).\nYour job: {}\nYour saved plain-file memory:\n{}\nYour scheduled routines:\n{}\n\nRespond clearly in plain English (Gemini style). If the user asks what you remember, list your saved memories cleanly.\n\nUser message:\n{}",
        bot.name, bot.job, mem_block, routine_block, user_text
    );

    let (was_warm, cold_ms) = state.warm_pool.ensure_warm(&bot.provider, &bot.model);
    let gen_req = GenerationRequest {
        provider: bot.provider.clone(),
        model_id: bot.model.clone(),
        endpoint: None,
        // Bots, delegation and channel @mentions carry no per-request privacy
        // flag from the UI, so the gateway-wide Local Only lock decides.
        privacy_class: crate::privacy::effective(&state.db, &[]),
        explanation_level: "Standard".to_string(),
        messages: vec![crate::providers::ChatMessage {
            role: "user".to_string(),
            content: prompt,
        }],
        temperature: 0.4,
        max_tokens: 2048,
        context_limit: 128_000,
    };

    // Spend gate (#71): one run per bot reply; the principal is the bot
    // record's id (server-side), never a request field. A bot that is a
    // workspace member is also held to that member's monthly limit.
    let month = crate::spend::month_cap::MonthCap::new(&bot.id, &bot.name);
    let principal = crate::spend::month_cap::bot_principal(&bot.id);
    let permit = crate::spend::RunLimits::from_env()
        .and_then(|l| crate::spend::reserve(&state.db, &crate::spend::Run::start(&principal, l).with_month_cap(month), &gen_req))
        .inspect_err(|_| crate::trace_log::spend_refused())
        .map_err(|e| (e.status(), e.to_string()))?;
    let gen = match generate_completion(&gen_req, &permit, &state.vault, was_warm, cold_ms).await {
        Ok(mut g) => {
            permit.settle(&mut g.metrics);
            state.ecosystem.record_provider_outcome(&bot.provider, true, None);
            g
        }
        Err(e) => {
            // A refusal says nothing about the provider's health (#48).
            if let Some(d) = e.downcast_ref::<Declined>() {
                let _ = state.db.record_usage(&d.usage_record(&format!("bot:{}", bot.id)));
                return Err((StatusCode::UNPROCESSABLE_ENTITY, d.message()));
            }
            let msg = e.to_string();
            state.ecosystem.record_provider_outcome(&bot.provider, false, Some(msg.clone()));
            return Err(failed(msg));
        }
    };

    let cost = gen.metrics.est_cost_usd;
    let model_used = gen.model_used.clone();
    let _ = state.db.record_usage(&UsageRecord {
        id: Uuid::new_v4().to_string(),
        session_id: format!("bot:{}", bot.id),
        provider: gen.provider_used.clone(),
        model_id: model_used.clone(),
        residency: gen.metrics.residency.clone(),
        input_tokens: gen.metrics.input_tokens,
        output_tokens: gen.metrics.output_tokens,
        cached_tokens: gen.metrics.cached_tokens,
        ttft_ms: gen.metrics.ttft_ms,
        cold_load_ms: gen.metrics.cold_load_ms,
        tok_per_sec: gen.metrics.tok_per_sec,
        cache_hit_rate: gen.metrics.cache_hit_rate,
        context_used: gen.metrics.context_used,
        context_limit: gen.metrics.context_limit,
        est_cost_usd: cost,
        cost_source: gen.metrics.cost_source.clone(),
        created_at: Utc::now().to_rfc3339(),
        cache: crate::db::UsageCacheFields::from_metrics(&gen.metrics),
    });
    Ok((gen.text, model_used, cost, gen.metrics.cut_off))
}

// What a bot's state says. Fixed words: none of the message is repeated.
const WRITING_REPLY: &str = "Writing a reply.";
const REPLY_CUT_OFF: &str = "The last reply was cut off: it reached the length limit.";
const WAITING_FOR_OWNER: &str = "Waiting for you: type the password, code or payment detail yourself. The bot does not.";
const TURN_FAILED: &str = "The last reply failed. Nothing is running.";
const TURN_UNFINISHED: &str = "The last reply did not finish. Nothing is running.";
const TURN_RESTARTED: &str = "TOOL was restarted while this was running. Nothing is running now.";

/// How many turns this gateway is running for each bot.
static BOT_TURNS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, usize>>> =
    std::sync::LazyLock::new(Default::default);

/// Held while the state is written too, so a turn that ends cannot write
/// over one that starts.
fn bot_turns() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, usize>> {
    BOT_TURNS.lock().unwrap_or_else(|held| held.into_inner())
}

/// The setting that says this gateway is running a turn for a bot.
fn turn_key(bot_id: &str) -> String {
    format!("bot_turn:{bot_id}")
}

fn write_bot_state(
    state: &AppState,
    id: &str,
    name: &str,
    status: &str,
    lifecycle: crate::durable::AgentLifecycleState,
    detail: &str,
) {
    let _ = state.superbot.update_bot_config(id, None, None, None, None, Some(status));
    state.durable.update_lifecycle(id, Some(name), lifecycle, detail, None);
}

fn set_turn_mark(state: &AppState, id: &str, running: bool) {
    let _ = state.db.set_setting(&turn_key(id), &bot_handoff::mark(state, id, running), false);
}

/// The setting that says a bot paused for the owner and still waits: other
/// work does not end the wait, the owner's next direct message does.
fn waiting_key(bot_id: &str) -> String {
    format!("bot_waiting:{bot_id}")
}

fn waits_for_owner(state: &AppState, id: &str) -> bool {
    matches!(state.db.get_setting(&waiting_key(id)), Ok(Some((serde_json::Value::Bool(true), _))))
}

fn set_waiting(state: &AppState, id: &str, waiting: bool) {
    let _ = state.db.set_setting(&waiting_key(id), &serde_json::Value::Bool(waiting), false);
}

/// At start: a turn this gateway was running ended with it. A "working" that
/// something outside set may still be true, and is left alone.
pub(crate) fn settle_turns_cut_off_by_restart(state: &AppState) {
    for bot in state.superbot.list_bots().unwrap_or_default() {
        let Ok(Some((mark, _))) = state.db.get_setting(&turn_key(&bot.id)) else { continue };
        let handed_by = mark.get("handoff_from").and_then(serde_json::Value::as_str);
        if mark != true && handed_by.is_none() {
            continue;
        }
        if let Some(from) = handed_by {
            bot_handoff::cut_off_by_restart(state, from, &bot);
        }
        if bot.status == "working" && waits_for_owner(state, &bot.id) {
            let blocked = crate::durable::AgentLifecycleState::Blocked;
            write_bot_state(state, &bot.id, &bot.name, "blocked", blocked, WAITING_FOR_OWNER);
        } else if bot.status == "working" {
            let idle = crate::durable::AgentLifecycleState::Idle;
            write_bot_state(state, &bot.id, &bot.name, "idle", idle, TURN_RESTARTED);
        }
        set_turn_mark(state, &bot.id, false);
    }
}

/// Held while a bot's turn runs. If it is dropped without an outcome (the
/// request was given up, or the turn crashed), the bot is not left "working".
/// With several turns at once, the last one to end writes the state.
/// A bot that waits for the owner shows that again when its turn has ended.
struct BotTurn {
    state: AppState,
    id: String,
    name: String,
    settled: bool,
}

impl BotTurn {
    fn start(state: &AppState, id: &str, name: &str) -> Self {
        let mut turns = bot_turns();
        *turns.entry(id.to_string()).or_default() += 1;
        set_turn_mark(state, id, true);
        let working = crate::durable::AgentLifecycleState::Working;
        write_bot_state(state, id, name, "working", working, WRITING_REPLY);
        Self { state: state.clone(), id: id.to_string(), name: name.to_string(), settled: false }
    }

    fn end(&mut self, status: &str, lifecycle: crate::durable::AgentLifecycleState, detail: &str) {
        self.settled = true;
        let mut turns = bot_turns();
        if status == "blocked" {
            set_waiting(&self.state, &self.id, true);
        }
        let running = turns.entry(self.id.clone()).or_default();
        *running = running.saturating_sub(1);
        if *running > 0 {
            return;
        }
        turns.remove(&self.id);
        let (status, lifecycle, detail) = if waits_for_owner(&self.state, &self.id) {
            ("blocked", crate::durable::AgentLifecycleState::Blocked, WAITING_FOR_OWNER)
        } else {
            (status, lifecycle, detail)
        };
        // The state first: a stop in between leaves the mark for the next start.
        write_bot_state(&self.state, &self.id, &self.name, status, lifecycle, detail);
        set_turn_mark(&self.state, &self.id, false);
    }
}

impl Drop for BotTurn {
    fn drop(&mut self) {
        if !self.settled {
            self.end("idle", crate::durable::AgentLifecycleState::Idle, TURN_UNFINISHED);
        }
    }
}

async fn send_bot_message_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SendBotMessageReq>,
) -> impl IntoResponse {
    let bot = match state.superbot.get_bot(&id) {
        Ok(Some(b)) => b,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": format!("Bot '{}' not found", id) })),
            )
                .into_response();
        }
    };

    if let Some(mut held) = hold_back(&[&bot], &req.content) {
        // The owner's own message: the bot waits for them.
        let blocked = crate::durable::AgentLifecycleState::Blocked;
        BotTurn::start(&state, &id, &bot.name).end("blocked", blocked, WAITING_FOR_OWNER);
        held["blocked"] = serde_json::json!(true);
        let msg = state
            .superbot
            .append_message(&id, "bot", &bot.name, &format!("{PAUSED} {HELD_BACK}"), None, None, Some(0.0))
            .ok();
        held["reply"] = serde_json::json!(msg);
        return (StatusCode::OK, Json(held)).into_response();
    }
    // The owner's own next message ends a wait.
    set_waiting(&state, &id, false);
    let _ = state.superbot.append_message(&id, "user", "You", &req.content, None, None, None);

    match execute_bot_turn(&state, &bot, &req.content, req.simulate_only.unwrap_or(false)).await {
        Ok((reply_text, model_used, cost, cut_off)) => {
            let msg = state
                .superbot
                .append_message(
                    &id,
                    "bot",
                    &bot.name,
                    &reply_text,
                    None,
                    Some(&model_used),
                    Some(cost),
                )
                .ok();
            (StatusCode::OK, Json(serde_json::json!({ "reply": msg, "cost_usd": cost, "cut_off": cut_off }))).into_response()
        }
        Err((status, e)) => (status, Json(failed_turn(status, serde_json::json!({ "error": e })))).into_response(),
    }
}

/// What a bot route says of a turn that failed. In a turn only the spend gate
/// answers 402 or 503, and it does so before anything is sent.
fn failed_turn(status: StatusCode, mut said: serde_json::Value) -> serde_json::Value {
    if matches!(status, StatusCode::PAYMENT_REQUIRED | StatusCode::SERVICE_UNAVAILABLE) {
        said["sent"] = serde_json::json!(false);
    }
    said
}

#[derive(Debug, Deserialize)]
struct DelegateBotReq {
    target_bot_id: String,
    task: String,
    simulate_only: Option<bool>,
    /// Answer 202 at once and run the turn in a task of its own (#33).
    background: Option<bool>,
}

/// The two lines that say what was handed over.
fn write_handed_off(state: &AppState, from: &crate::superbot::BotProfile, to: &crate::superbot::BotProfile, task: &str) {
    let _ = state.superbot.append_message(
        &from.id,
        "handoff",
        &from.name,
        &format!("Handed off to **{}**: {}", to.name, task),
        Some(&to.id),
        None,
        None,
    );
    let _ = state.superbot.append_message(
        &to.id,
        "handoff",
        &from.name,
        &format!("Delegated from **{}**: {}", from.name, task),
        None,
        None,
        None,
    );
}

/// A handed-off task that got its reply: the reply in the other bot's chat, and
/// what came back in the first one.
fn report_hand_off(
    state: &AppState,
    from: &crate::superbot::BotProfile,
    to: &crate::superbot::BotProfile,
    reply_text: &str,
    model_used: &str,
    cost: f64,
    note: &str,
) -> (Option<crate::superbot::BotMessage>, Option<crate::superbot::BotMessage>) {
    let target_msg = state
        .superbot
        .append_message(&to.id, "bot", &to.name, reply_text, None, Some(model_used), Some(cost))
        .ok();
    let summary_back = state
        .superbot
        .append_message(
            &from.id,
            "bot",
            &to.name,
            &format!("**{}** finished and reported back:\n\n{}{note}", to.name, reply_text),
            Some(&to.id),
            Some(model_used),
            Some(cost),
        )
        .ok();
    (target_msg, summary_back)
}

async fn delegate_bot_handler(
    State(state): State<AppState>,
    Path(from_id): Path<String>,
    axum::Extension(who): axum::Extension<crate::principal::Principal>,
    Json(req): Json<DelegateBotReq>,
) -> axum::response::Response {
    let from_bot = match state.superbot.get_bot(&from_id) {
        Ok(Some(b)) => b,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": format!("Source bot '{}' not found", from_id) })),
            )
                .into_response();
        }
    };
    let target_bot = match state.superbot.get_bot(&req.target_bot_id) {
        Ok(Some(b)) => b,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": format!("Target bot '{}' not found", req.target_bot_id) })),
            )
                .into_response();
        }
    };

    if let Some(held) = hold_back(&[&target_bot], &req.task) {
        // Both sides see that a task was held back, and whose it was.
        for (log, other, line) in [
            (&from_id, &target_bot, format!("Task for **{}** held back. {HELD_BACK}", target_bot.name)),
            (&target_bot.id, &from_bot, format!("Task from **{}** held back. {HELD_BACK}", from_bot.name)),
        ] {
            let _ = state.superbot.append_message(log, "handoff", &from_bot.name, &line, Some(&other.id), None, None);
        }
        return (StatusCode::OK, Json(held)).into_response();
    }

    let simulate_only = req.simulate_only.unwrap_or(false);
    if req.background.unwrap_or(false) {
        let (log, from, to, task) = (state.clone(), from_bot.clone(), target_bot.clone(), req.task.clone());
        let handed_off = move || write_handed_off(&log, &from, &to, &task);
        return bot_handoff::start(state, &who, from_bot, target_bot, req.task, simulate_only, handed_off);
    }
    write_handed_off(&state, &from_bot, &target_bot, &req.task);

    match execute_bot_turn(&state, &target_bot, &req.task, simulate_only).await {
        Ok((reply_text, model_used, cost, cut_off)) => {
            let (target_msg, summary_back) =
                report_hand_off(&state, &from_bot, &target_bot, &reply_text, &model_used, cost, "");
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "from": from_bot.name,
                    "to": target_bot.name,
                    "target_reply": target_msg,
                    "coordinator_update": summary_back,
                    "cost_usd": cost,
                    "cut_off": cut_off
                })),
            )
                .into_response()
        }
        Err((status, e)) => (status, Json(failed_turn(status, serde_json::json!({ "error": e })))).into_response(),
    }
}

async fn list_bot_memory_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.superbot.list_memories(&id) {
        Ok(memories) => (StatusCode::OK, Json(serde_json::json!({ "memories": memories }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct AddBotMemoryReq {
    content: String,
}

async fn add_bot_memory_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<AddBotMemoryReq>,
) -> impl IntoResponse {
    match state.superbot.add_memory(&id, &req.content) {
        Ok(m) => (StatusCode::CREATED, Json(m)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn list_bot_routines_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.superbot.list_routines(&id) {
        Ok(routines) => (StatusCode::OK, Json(serde_json::json!({ "routines": routines }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct AddBotRoutineReq {
    name: String,
    cron_expr: String,
    prompt: String,
}

async fn add_bot_routine_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<AddBotRoutineReq>,
) -> impl IntoResponse {
    match state
        .superbot
        .add_routine(&id, &req.name, &req.cron_expr, &req.prompt)
    {
        Ok(r) => (StatusCode::CREATED, Json(r)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_bot_routine_handler(
    State(state): State<AppState>,
    Path((_id, routine_id)): Path<(String, String)>,
) -> impl IntoResponse {
    match state.superbot.delete_routine(&routine_id) {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "deleted": routine_id }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

// ---------- OpenBot-Inspired Channels, FIFO Queue, Themes, Export & HostState ----------

async fn list_channels_handler(State(state): State<AppState>) -> impl IntoResponse {
    match state.superbot.list_channels() {
        Ok(channels) => (StatusCode::OK, Json(serde_json::json!({ "channels": channels }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct CreateChannelReq {
    name: String,
    topic: String,
    owner_bot_id: String,
    member_bot_ids: Vec<String>,
}

async fn create_channel_handler(
    State(state): State<AppState>,
    Json(req): Json<CreateChannelReq>,
) -> impl IntoResponse {
    match state
        .superbot
        .create_channel(&req.name, &req.topic, &req.owner_bot_id, req.member_bot_ids)
    {
        Ok(ch) => (StatusCode::CREATED, Json(ch)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct ControlChannelReq {
    action: String, // "pause" | "resume" | "reassign" | "archive" | "restore"
    new_owner_bot_id: Option<String>,
}

async fn control_channel_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ControlChannelReq>,
) -> impl IntoResponse {
    match state
        .superbot
        .control_channel(&id, &req.action, req.new_owner_bot_id.as_deref())
    {
        Ok(ch) => (StatusCode::OK, Json(ch)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn list_bot_queue_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.superbot.list_queue(&id) {
        Ok(items) => (StatusCode::OK, Json(serde_json::json!({ "queue": items }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct EnqueueMessageReq {
    content: String,
}

async fn enqueue_bot_message_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<EnqueueMessageReq>,
) -> impl IntoResponse {
    match state.superbot.enqueue_message(&id, &req.content) {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct ControlQueueReq {
    action: String, // "pause" | "resume" | "cancel"
    item_id: Option<String>,
}

async fn control_bot_queue_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ControlQueueReq>,
) -> impl IntoResponse {
    match state
        .superbot
        .control_queue(&id, &req.action, req.item_id.as_deref())
    {
        Ok(affected) => (
            StatusCode::OK,
            Json(serde_json::json!({ "bot_id": id, "action": req.action, "affected": affected })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn export_bots_bundle_handler(State(state): State<AppState>) -> impl IntoResponse {
    match state.superbot.export_portable_bundle() {
        Ok(bundle) => (StatusCode::OK, Json(bundle)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn list_themes_handler() -> impl IntoResponse {
    let themes = crate::superbot::load_theme_palettes();
    (StatusCode::OK, Json(serde_json::json!({ "themes": themes }))).into_response()
}

/// Single-call HostState bootstrap (OpenBot #31367 pattern): eliminates waterfall startup requests.
async fn host_state_handler(State(state): State<AppState>) -> impl IntoResponse {
    let bots = state.superbot.list_bots().unwrap_or_default();
    let channels = state.superbot.list_channels().unwrap_or_default();
    let sessions = state.db.list_sessions().unwrap_or_default();
    let themes = crate::superbot::load_theme_palettes();
    // null when the ledger cannot be read, never a made-up 0 (#71).
    let or_spent = crate::spend::provider_spent(&state.db, "openrouter").ok();
    let gem_spent = crate::spend::provider_spent(&state.db, "gemini").ok();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "bots": bots,
            "channels": channels,
            "sessions_count": sessions.len(),
            "themes": themes,
            "budgets": {
                "openrouter_spent_usd": or_spent,
                "gemini_spent_usd": gem_spent
            },
            "ts": Utc::now().to_rfc3339()
        })),
    )
        .into_response()
}

// ---------- Engines / Mika / Coder / OpenUU Handlers ----------

async fn list_inference_engines_handler() -> impl IntoResponse {
    match tokio::task::spawn_blocking(crate::local_engines::inspect_local_inference_engines).await {
        Ok(profile) => (StatusCode::OK, Json(profile)).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct LoopGuardReq {
    recent_states: Vec<String>,
}

async fn loop_guard_handler(Json(req): Json<LoopGuardReq>) -> impl IntoResponse {
    let verdict = crate::local_engines::detect_state_cycle(&req.recent_states);
    let status = if verdict.halt {
        StatusCode::CONFLICT
    } else {
        StatusCode::OK
    };
    (status, Json(verdict)).into_response()
}

#[derive(Debug, Deserialize)]
struct PromoteSkillReq {
    name: String,
    description: String,
    steps: Vec<String>,
    blanks: Option<Vec<String>>,
}

async fn promote_skill_handler(
    State(state): State<AppState>,
    Json(req): Json<PromoteSkillReq>,
) -> impl IntoResponse {
    let skill = state.ecosystem.promote_task_to_skill(
        &req.name,
        &req.description,
        &req.steps,
        req.blanks.unwrap_or_default(),
    );
    (StatusCode::CREATED, Json(skill)).into_response()
}

async fn list_promoted_skills_handler(State(state): State<AppState>) -> impl IntoResponse {
    let skills = state
        .ecosystem
        .promoted_skills
        .read()
        .map(|l| l.clone())
        .unwrap_or_default();
    (StatusCode::OK, Json(serde_json::json!({ "skills": skills }))).into_response()
}

async fn list_circuit_breakers_handler(State(state): State<AppState>) -> impl IntoResponse {
    let items: Vec<_> = state
        .ecosystem
        .circuit_breakers
        .read()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    (
        StatusCode::OK,
        Json(serde_json::json!({ "circuit_breakers": items })),
    )
        .into_response()
}

async fn link_check_handler() -> impl IntoResponse {
    let report = crate::local_engines::run_plain_language_link_check();
    (StatusCode::OK, Json(report)).into_response()
}

// ---------- Buzz / OpenAgents / Paperclip Handlers ----------

async fn list_workspace_members_handler(State(state): State<AppState>) -> impl IntoResponse {
    match state.collab.list_members().and_then(|m| Ok((m, state.superbot.list_bots()?))) {
        Ok((members, bots)) => {
            // The totals are of bots only, with a limit or without: only a
            // bot's calls are in the ledger under its name. A total is null
            // once a figure it adds up cannot be read.
            let mut total_pool_budget = 0.0;
            let mut total_pool_spent = Some(0.0);
            let mut total_pool_unconfirmed = Some(0.0);
            let mut spend_of = |bot_id: &str| {
                let principal = crate::spend::month_cap::bot_principal(bot_id);
                let spent = crate::spend::month_cap::month_spent(&state.db, &principal).ok();
                total_pool_spent = total_pool_spent.zip(spent).map(|(t, s)| t + s.used_usd);
                total_pool_unconfirmed = total_pool_unconfirmed.zip(spent).map(|(t, s)| t + s.unconfirmed_usd);
                spent
            };
            let mut rows = Vec::new();
            for m in &members {
                let bot = bots.iter().find(|b| b.id.eq_ignore_ascii_case(&m.handle));
                let spent = bot.and_then(|b| spend_of(&b.id));
                if bot.is_some() {
                    // NaN (an unreadable limit) stays, and is sent as null.
                    total_pool_budget += m.monthly_budget_usd;
                }
                let mut row = serde_json::json!(m);
                row["bot_id"] = serde_json::json!(bot.map(|b| &b.id));
                row["spend_tracked"] = serde_json::json!(bot.is_some());
                row["spent_this_month_usd"] = serde_json::json!(spent.map(|s| s.used_usd));
                row["unconfirmed_usd"] = serde_json::json!(spent.map(|s| s.unconfirmed_usd));
                rows.push(row);
            }
            let mut unlimited = Vec::new();
            for b in bots.iter().filter(|b| !members.iter().any(|m| m.handle.eq_ignore_ascii_case(&b.id))) {
                let spent = spend_of(&b.id);
                unlimited.push(serde_json::json!({
                    "id": b.id,
                    "name": b.name,
                    "spent_this_month_usd": spent.map(|s| s.used_usd),
                    "unconfirmed_usd": spent.map(|s| s.unconfirmed_usd),
                }));
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "total_pool_budget_usd": total_pool_budget,
                    "total_pool_spent_usd": total_pool_spent,
                    "total_pool_unconfirmed_usd": total_pool_unconfirmed,
                    "members": rows,
                    "bots_without_limit": unlimited
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct AddWorkspaceMemberReq {
    handle: String,
    display_name: String,
    kind: Option<String>,
    role: Option<String>,
    monthly_budget_usd: f64,
    can_use_shared_keys: Option<bool>,
    can_use_local_gpu: Option<bool>,
}

async fn add_workspace_member_handler(
    State(state): State<AppState>,
    Json(req): Json<AddWorkspaceMemberReq>,
) -> impl IntoResponse {
    match state.collab.add_member(
        &req.handle,
        &req.display_name,
        req.kind.as_deref().unwrap_or("human"),
        req.role.as_deref().unwrap_or("member"),
        req.monthly_budget_usd,
        req.can_use_shared_keys.unwrap_or(true),
        req.can_use_local_gpu.unwrap_or(true),
    ) {
        Ok(m) => (StatusCode::CREATED, Json(m)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

const MAX_MONTHLY_LIMIT_USD: f64 = 100_000.0;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetMonthlyLimitReq {
    monthly_limit_usd: f64,
}

/// Owner only. A lowered limit counts from the next paid call; a call that
/// is already reserved goes on.
pub(crate) async fn set_bot_monthly_limit_handler(
    _owner: crate::principal::OwnerOnly,
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<SetMonthlyLimitReq>, axum::extract::rejection::JsonRejection>,
) -> axum::response::Response {
    let refused = |status: StatusCode, error: String| (status, Json(serde_json::json!({ "error": error }))).into_response();
    let limit = match body {
        // Adding 0.0 turns -0.0 into 0.0.
        Ok(Json(req)) if (0.0..=MAX_MONTHLY_LIMIT_USD).contains(&req.monthly_limit_usd) => req.monthly_limit_usd + 0.0,
        _ => {
            return refused(
                StatusCode::BAD_REQUEST,
                "Send only monthly_limit_usd, a number of dollars from 0 to 100000.".into(),
            )
        }
    };
    let bot = match state.superbot.get_bot(&id) {
        Ok(Some(b)) => b,
        Ok(None) => return refused(StatusCode::NOT_FOUND, format!("Bot '{}' not found", id)),
        Err(e) => return refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    match state.collab.set_monthly_limit(&bot.id, &bot.name, limit) {
        Ok(stored) => (StatusCode::OK, Json(serde_json::json!({ "bot_id": bot.id, "monthly_limit_usd": stored }))).into_response(),
        Err(e) => refused(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn list_channel_messages_handler(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
) -> impl IntoResponse {
    match state.collab.list_channel_messages(&channel_id) {
        Ok(messages) => (StatusCode::OK, Json(serde_json::json!({ "messages": messages }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct PostChannelMessageReq {
    sender_handle: Option<String>,
    sender_kind: Option<String>,
    content: String,
    simulate_only: Option<bool>,
}

async fn post_channel_message_handler(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    Json(req): Json<PostChannelMessageReq>,
) -> impl IntoResponse {
    let sender = req.sender_handle.as_deref().unwrap_or("you");
    let kind = req.sender_kind.as_deref().unwrap_or("human");
    // Held back only when it would start a bot; without one no model sees it.
    let bots = state.superbot.list_bots().unwrap_or_default();
    let named = crate::workspace_collab::parse_mentions(&req.content);
    let started: Vec<_> = bots
        .iter()
        .filter(|b| named.iter().any(|h| b.id.eq_ignore_ascii_case(h) || b.name.eq_ignore_ascii_case(h)))
        .collect();
    if let Some(mut held) = hold_back(&started, &req.content) {
        return match state.collab.append_channel_message(&channel_id, "tool", "agent", HELD_BACK, 0.0) {
            Ok(line) => {
                held["message"] = serde_json::json!(line);
                (StatusCode::OK, Json(held)).into_response()
            }
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response(),
        };
    }
    let posted = match state
        .collab
        .append_channel_message(&channel_id, sender, kind, &req.content, 0.0)
    {
        Ok(m) => m,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    // Auto-dispatch any @mentioned Bots right inside the shared channel thread!
    let mut agent_replies = Vec::new();
    let mut agent_errors = Vec::new();
    for handle in &posted.mentioned_handles {
        if let Some(bot) = bots
            .iter()
            .find(|b| b.id.eq_ignore_ascii_case(handle) || b.name.eq_ignore_ascii_case(handle))
        {
            match execute_bot_turn(&state, bot, &req.content, req.simulate_only.unwrap_or(false)).await {
                Ok((reply_text, _model, cost, _cut_off)) => {
                    if let Ok(bot_msg) = state.collab.append_channel_message(
                        &channel_id,
                        &bot.id,
                        "agent",
                        &reply_text,
                        cost,
                    ) {
                        agent_replies.push(bot_msg);
                    }
                }
                // Surface why a bot stayed silent (e.g. blocked by Local Only)
                // instead of dropping the error.
                Err((status, e)) => agent_errors.push(failed_turn(status, serde_json::json!({ "bot": bot.id, "error": e }))),
            }
        }
    }

    (
        StatusCode::CREATED,
        Json(serde_json::json!({
            "message": posted,
            "mentioned_bots_dispatched": agent_replies.len(),
            "agent_replies": agent_replies,
            "agent_errors": agent_errors
        })),
    )
        .into_response()
}

async fn list_tickets_handler(State(state): State<AppState>) -> impl IntoResponse {
    match state.collab.list_tickets() {
        Ok(tickets) => {
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "total_tickets": tickets.len(),
                    "tickets": tickets
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct CreateTicketReq {
    title: String,
    description: Option<String>,
    assignee_handle: String,
    assignee_kind: Option<String>,
    channel_id: Option<String>,
    budget_usd: Option<f64>,
}

async fn create_ticket_handler(
    State(state): State<AppState>,
    Json(req): Json<CreateTicketReq>,
) -> impl IntoResponse {
    match state.collab.create_ticket(
        &req.title,
        req.description.as_deref().unwrap_or(""),
        &req.assignee_handle,
        req.assignee_kind.as_deref().unwrap_or("agent"),
        req.channel_id,
        req.budget_usd.unwrap_or(1.0),
    ) {
        Ok(t) => (StatusCode::CREATED, Json(t)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct UpdateTicketReq {
    status: Option<String>,
    assignee_handle: Option<String>,
}

async fn update_ticket_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateTicketReq>,
) -> impl IntoResponse {
    match state.collab.update_ticket(
        &id,
        req.status.as_deref(),
        req.assignee_handle.as_deref(),
    ) {
        Ok(t) => (StatusCode::OK, Json(t)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod reasoning_tests;

#[cfg(test)]
mod security_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn test_state(dir: &std::path::Path) -> AppState {
        let mut cfg = GatewayConfig::default();
        cfg.data_dir = dir.to_path_buf();
        cfg.db_path = dir.join("test.db");
        cfg.auth_token = "test-token-0123456789abcdef0123456789".into();
        AppState {
            db: Database::open(&cfg.db_path).unwrap(),
            durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
            superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
            collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
            config: cfg,
            vault: SecretVault::default(),
            warm_pool: WarmPool::new(1),
            discovery: Arc::new(RwLock::new(None)),
            pricing: crate::pricing::PricingRegistry::new_with_defaults(),
            fleet: FleetState::default(),
            agents: AgentState::default(),
            messaging: MessagingState::default(),
            blackboard: BlackboardState::default(),
            offline: OfflineState::default(),
            engine: crate::harness_engine::EngineRuntimeState::default(),
            ecosystem: crate::local_engines::EcosystemState::default(),
            inbox: crate::inbox::InboxState::open(&dir.join("test.db"), "test-token-0123456789abcdef0123456789").unwrap(),
            bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
        }
    }

    /// Before a scan has answered, no memory figure is assumed for a team.
    #[tokio::test]
    async fn a_team_run_before_any_scan_queues_local_turns() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(test_state(dir.path()));
        let local = |id: &str| {
            serde_json::json!({ "id": id, "display_name": id, "provider": "local_builtin",
                "model_id": "qwen3-4b-local", "role": "implementer", "muted": false })
        };
        let body = serde_json::json!({ "task": "t", "strategy": "solo", "privacy_class": "local_only",
            "participants": [local("a"), local("b")] });
        let (st, v) = send(&app, authed_json("POST", "/api/teams/run", body)).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["admission"]["action"], "queue_sequential", "{v}");
        assert_eq!(v["admission"]["note"], "The memory for models is not known, so turns run one after another.");
    }
    fn checkpoint_git(dir: &std::path::Path, args: &[&str]) {
        let done = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@local", "-c", "maintenance.auto=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
    }

    fn repository_with_a_commit(dir: &std::path::Path) {
        std::fs::create_dir_all(dir).unwrap();
        checkpoint_git(dir, &["init", "-q"]);
        checkpoint_git(dir, &["commit", "-q", "--allow-empty", "-m", "c"]);
    }

    /// The commit a checkpoint of `folder` records.
    async fn checkpoint_head(app: &Router, folder: &std::path::Path) -> serde_json::Value {
        let body = serde_json::json!({ "session_id": "s", "label": "l", "workspace_path": folder.to_str().unwrap() });
        let (st, v) = send(app, authed_json("POST", "/api/checkpoints", body)).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        v["git_head"].clone()
    }

    /// A folder in the workspace is judged by the workspace's `.git`, not only
    /// by its own.
    #[tokio::test]
    async fn a_checkpoint_is_judged_against_the_data_folders_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("workspace");
        std::fs::create_dir(&ws).unwrap();
        let apart = format!("--separate-git-dir={}", dir.path().join("store").display());
        checkpoint_git(&ws, &["init", "-q", &apart]);
        let inner = ws.join("inner");
        repository_with_a_commit(&inner);
        let app = build_router(test_state(dir.path()));
        assert!(checkpoint_head(&app, &inner).await.is_null());

        std::fs::remove_file(ws.join(".git")).unwrap();
        checkpoint_git(&ws, &["init", "-q"]);
        assert!(checkpoint_head(&app, &inner).await.is_string());
    }

    #[tokio::test]
    async fn a_checkpoint_in_a_new_data_folder_keeps_its_git_state() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        repository_with_a_commit(other.path());
        let app = build_router(test_state(dir.path()));
        assert!(!dir.path().join("workspace").exists());
        assert!(checkpoint_head(&app, other.path()).await.is_string());
    }

    /// A store that cannot keep a key, so that saving one logs a line.
    struct Refusing;

    impl crate::providers::keychain::KeychainBackend for Refusing {
        fn label(&self) -> &'static str {
            "refusing"
        }
        fn is_persistent(&self) -> bool {
            false
        }
        fn set_secret(&self, _: &str, _: &str, _: &str) -> anyhow::Result<()> {
            Err(anyhow::anyhow!("refused"))
        }
        fn get_secret(&self, _: &str, _: &str) -> anyhow::Result<Option<String>> {
            Ok(None)
        }
        fn delete_secret(&self, _: &str, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_saved_key_is_in_no_log_line_answer_or_database() {
        let logs = crate::trace_log::capture::capture();
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state(dir.path());
        state.vault = SecretVault::with_backend(Arc::new(Refusing));
        let key = ["zzmade-up-", "key-saved-by-the-page"].concat();
        let req = ProviderKeyReq { provider: "deepseek".into(), api_key: key.clone() };
        let res = set_provider_key(State(state.clone()), Json(req)).await.into_response();
        let answer = axum::body::to_bytes(res.into_body(), 64 * 1024).await.unwrap();
        assert!(!String::from_utf8_lossy(&answer).contains(&key), "the answer holds the key");
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        assert!(answer["kept"] == false, "a refused key is said to be kept");
        let logged = logs.text();
        assert!(logged.contains("Failed to persist key"), "nothing was logged");
        assert!(!logged.contains(&key), "a log line holds the key");
        let mut databases = 0;
        for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
            let bytes = std::fs::read(entry.path()).unwrap_or_default();
            assert!(!bytes.windows(key.len()).any(|w| w == key.as_bytes()), "a file holds the key");
            if bytes.starts_with(b"SQLite format 3") {
                databases += 1;
            }
        }
        assert!(databases >= 1, "no database file was read");
    }

    /// A store that holds a key and will not remove it.
    struct Stuck;

    impl crate::providers::keychain::KeychainBackend for Stuck {
        fn label(&self) -> &'static str {
            "stuck"
        }
        fn is_persistent(&self) -> bool {
            true
        }
        fn set_secret(&self, _: &str, _: &str, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        fn get_secret(&self, _: &str, _: &str) -> anyhow::Result<Option<String>> {
            Ok(Some(["zzmade-up-", "key-that-stays"].concat()))
        }
        fn delete_secret(&self, _: &str, _: &str) -> anyhow::Result<()> {
            Err(anyhow::anyhow!("refused"))
        }
    }

    #[tokio::test]
    async fn a_removal_the_key_store_refuses_answers_with_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state(dir.path());
        state.vault = SecretVault::with_backend(Arc::new(Stuck));
        state.vault.set_key("deepseek", ["zzmade-up-", "key-that-stays"].concat());
        let remove = || ProviderKeyReq { provider: "deepseek".into(), api_key: " ".into() };
        let res = set_provider_key(State(state.clone()), Json(remove())).await;
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let answer = axum::body::to_bytes(res.into_body(), 64 * 1024).await.unwrap();
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        let words = "The key could not be removed from this computer's key store. It is still saved there.";
        assert_eq!(answer, serde_json::json!({ "error": words }));
        assert_eq!(state.vault.configured_providers(), ["deepseek"]);

        // A store that removes it: answered as done, and no longer listed.
        state.vault = SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
        state.vault.set_key("deepseek", ["zzmade-up-", "key-that-goes"].concat());
        let res = set_provider_key(State(state.clone()), Json(remove())).await;
        assert_eq!(res.status(), StatusCode::OK);
        let answer = axum::body::to_bytes(res.into_body(), 64 * 1024).await.unwrap();
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!((&answer["ok"], &answer["note"]), (&true.into(), &"Key removed.".into()));
        assert!(state.vault.configured_providers().is_empty());
    }

    /// A store that holds a key, takes no new one and will not remove it.
    struct Full;

    impl crate::providers::keychain::KeychainBackend for Full {
        fn label(&self) -> &'static str {
            "full"
        }
        fn is_persistent(&self) -> bool {
            true
        }
        fn set_secret(&self, _: &str, _: &str, _: &str) -> anyhow::Result<()> {
            Err(anyhow::anyhow!("refused"))
        }
        fn get_secret(&self, _: &str, _: &str) -> anyhow::Result<Option<String>> {
            Ok(Some(["zzmade-up-", "earlier-key"].concat()))
        }
        fn delete_secret(&self, _: &str, _: &str) -> anyhow::Result<()> {
            Err(anyhow::anyhow!("refused"))
        }
    }

    #[tokio::test]
    async fn a_save_that_leaves_the_earlier_key_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state(dir.path());
        state.vault = SecretVault::with_backend(Arc::new(Full));
        let req = ProviderKeyReq { provider: "deepseek".into(), api_key: ["zzmade-up-", "new-key"].concat() };
        let res = set_provider_key(State(state), Json(req)).await;
        let answer = axum::body::to_bytes(res.into_body(), 64 * 1024).await.unwrap();
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        let words = "The earlier key is still saved in this computer's key store, and will be used after a restart.";
        assert_eq!(answer["notice"], words);
        assert_eq!(answer["kept"], false);
        assert_eq!(answer["note"], "Kept in memory only. Never written to plaintext config or logs.");
    }

    /// A store whose saves and removals stop while `stop` is set.
    #[derive(Default)]
    struct Stopping {
        stop: std::sync::atomic::AtomicBool,
    }

    impl crate::providers::keychain::KeychainBackend for Stopping {
        fn label(&self) -> &'static str {
            "stopping"
        }
        fn is_persistent(&self) -> bool {
            true
        }
        fn set_secret(&self, _: &str, _: &str, _: &str) -> anyhow::Result<()> {
            assert!(!self.stop.load(std::sync::atomic::Ordering::SeqCst), "made-up stop in the store");
            Ok(())
        }
        fn get_secret(&self, _: &str, _: &str) -> anyhow::Result<Option<String>> {
            Ok(None)
        }
        fn delete_secret(&self, _: &str, _: &str) -> anyhow::Result<()> {
            assert!(!self.stop.load(std::sync::atomic::Ordering::SeqCst), "made-up stop in the store");
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_change_that_did_not_finish_is_not_answered_as_done() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state(dir.path());
        let store = Arc::new(Stopping::default());
        state.vault = SecretVault::with_backend(store.clone());
        let ask = |key: String| {
            let state = state.clone();
            async move {
                let req = ProviderKeyReq { provider: "deepseek".into(), api_key: key };
                let res = set_provider_key(State(state), Json(req)).await;
                let status = res.status();
                let answer = axum::body::to_bytes(res.into_body(), 64 * 1024).await.unwrap();
                (status, serde_json::from_slice::<serde_json::Value>(&answer).unwrap())
            }
        };
        let key = || ["zzmade-up-", "lost-key"].concat();

        store.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        for (sent, change) in [(key(), "saved"), (String::new(), "removed")] {
            let (status, answer) = ask(sent).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            let words = format!("Could not confirm that the key was {change}. You can try again.");
            assert_eq!(answer, serde_json::json!({ "error": words }));
        }

        // The next save goes through.
        store.stop.store(false, std::sync::atomic::Ordering::SeqCst);
        let (status, answer) = ask(key()).await;
        assert_eq!((status, &answer["kept"]), (StatusCode::OK, &true.into()));
    }

    #[tokio::test]
    async fn unauthenticated_api_rejected_and_foreign_origin_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(test_state(dir.path()));

        // No token -> 401
        let res = app
            .clone()
            .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // Wrong token -> 401
        let res = app
            .clone()
            .oneshot(
                Request::get("/api/health")
                    .header("authorization", "Bearer wrong")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // Correct token -> 200
        let res = app
            .clone()
            .oneshot(
                Request::get("/api/health")
                    .header("authorization", "Bearer test-token-0123456789abcdef0123456789")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // Foreign Origin state-changing request -> 403 even with token (CSRF)
        let res = app
            .clone()
            .oneshot(
                Request::post("/api/sessions")
                    .header("authorization", "Bearer test-token-0123456789abcdef0123456789")
                    .header("origin", "https://evil.example")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Bootstrap is retired (410): it never hands out the token.
        let res = app
            .oneshot(Request::get("/api/auth/bootstrap").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_ne!(res.status(), StatusCode::OK);
    }

    /// A requester gets the approval `id` back in the approval_required
    /// response. Submitting that id (to the sandbox or the decide route)
    /// must not approve anything; the owner's secret code still works.
    #[tokio::test]
    async fn requester_cannot_self_approve_with_public_approval_id() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let exec = |code: Option<String>| ToolExecRequest {
            session_id: "s1".into(),
            actor: "agent".into(),
            tool_name: "shell_exec".into(),
            command: "mkdir newdir".into(),
            source_trust: "agent".into(),
            sandbox_mode: crate::sandbox::SandboxMode::WorkspaceWrite,
            approval_policy: crate::sandbox::ApprovalPolicy::Granular,
            approval_code: code,
            approver: None,
        };

        // 1. Requester triggers an approval and learns only the id.
        let first = execute_sandboxed_tool(&db, &ws, &exec(None)).await.unwrap();
        assert_eq!(first.status, "approval_required");
        let id = first.approval.unwrap()["id"].as_str().unwrap().to_string();

        // 2. Self-approval via the sandbox approval_code field is refused.
        let selfie = execute_sandboxed_tool(&db, &ws, &exec(Some(id.clone()))).await.unwrap();
        assert_eq!(selfie.status, "approval_required", "id must not redeem: {}", selfie.reason);
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "pending");

        // 3. Self-approval via the decide route is refused too.
        let res = app
            .clone()
            .oneshot(
                Request::post(format!("/api/approvals/{}/decide", id))
                    .header("authorization", "Bearer test-token-0123456789abcdef0123456789")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"decision":"approved"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "pending");

        // 4. Owner's legitimate flow: the code from the approvals inbox works.
        let code = db.list_approvals().unwrap()[0]["code"].as_str().unwrap().to_string();
        let owner = execute_sandboxed_tool(&db, &ws, &exec(Some(code))).await.unwrap();
        assert_ne!(owner.status, "approval_required", "owner code must redeem: {}", owner.reason);
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "approved");
    }

    /// Owner approves from the approvals inbox through the decide route.
    #[tokio::test]
    async fn owner_decide_route_accepts_code() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let exp = (Utc::now() + chrono::Duration::minutes(15)).to_rfc3339();
        db.create_approval("s1", "shell_exec: mkdir x", "medium", "B7E2", &exp).unwrap();
        let res = app
            .oneshot(
                Request::post("/api/approvals/B7E2/decide")
                    .header("authorization", "Bearer test-token-0123456789abcdef0123456789")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"decision":"denied"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "denied");
    }

    #[tokio::test]
    async fn sandbox_approval_code_not_returned_to_requester() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("a.db")).unwrap();
        let res = execute_sandboxed_tool(
            &db,
            dir.path(),
            &ToolExecRequest {
                session_id: "s1".into(),
                actor: "agent".into(),
                tool_name: "shell_exec".into(),
                command: "mkdir newdir".into(),
                source_trust: "agent".into(),
                sandbox_mode: crate::sandbox::SandboxMode::WorkspaceWrite,
                approval_policy: crate::sandbox::ApprovalPolicy::Granular,
                approval_code: None,
                approver: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(res.status, "approval_required");
        let approval = res.approval.expect("approval object");
        assert!(approval.get("code").is_none(), "code must not reach requester");
        assert!(approval.get("id").is_some());
        // Owner channel (approvals inbox) does carry the code.
        let inbox = db.list_approvals().unwrap();
        assert!(inbox[0].get("code").is_some());
        assert!(!res.reason.contains(inbox[0]["code"].as_str().unwrap()));
    }

    // ---------- Issue #13: approval code hardening ----------

    /// A decision by text records the signed-in owner. A `sender_id` in the
    /// body, whatever it says, changes neither who decides nor the outcome.
    async fn decide_by_text(word: &str, status: &str) {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let exp = (Utc::now() + chrono::Duration::minutes(15)).to_rfc3339();
        let senders = [None, Some("owner_phone"), Some("someone_else"), Some("")];
        for (n, sender) in senders.into_iter().enumerate() {
            let code = format!("C0DE000{n}");
            let id = db.create_approval("s1", "shell_exec: mkdir x", "medium", &code, &exp).unwrap()["id"].clone();
            let mut body = serde_json::json!({
                "channel": "imessage",
                "message_id": format!("m{n}"),
                "is_group": false,
                "text": format!("{word} {code}"),
            });
            if let Some(s) = sender {
                body["sender_id"] = s.into();
            }
            let (st, res) = send(&app, authed_json("POST", "/api/messaging/inbound", body)).await;
            assert_eq!(st, StatusCode::OK, "{sender:?} {res}");
            assert_eq!(res["approval_result"]["id"], id, "{sender:?} {res}");
            assert_eq!(res["approval_result"]["status"], status, "{sender:?} {res}");
            assert_eq!(res["approval_result"]["decided_by"], "owner", "{sender:?} {res}");
        }
    }

    #[tokio::test]
    async fn a_sender_in_the_body_changes_nothing_when_approving_by_text() {
        decide_by_text("approve", "approved").await;
    }

    #[tokio::test]
    async fn a_sender_in_the_body_changes_nothing_when_denying_by_text() {
        decide_by_text("deny", "denied").await;
    }

    #[tokio::test]
    async fn no_messaging_app_is_listed() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(test_state(dir.path()));
        let (st, v) = send(&app, authed_json("GET", "/api/messaging/channels", serde_json::Value::Null)).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["channels"], serde_json::json!([]));
        assert!(v["note"].as_str().unwrap().contains("No messaging app is connected"), "{v}");
    }

    /// The playbook, screen and agents overview addresses are gone. The outer
    /// fallback stands in for the static file service, so a POST that fell
    /// through to it would answer 405.
    #[tokio::test]
    async fn removed_agents_addresses_answer_404() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(test_state(dir.path())).fallback(|| async { StatusCode::METHOD_NOT_ALLOWED });
        for uri in ["/api/agents/overview", "/api/agents/playbooks/run", "/api/agents/screen"] {
            for method in ["GET", "POST"] {
                let (st, _) = send(&app, authed_json(method, uri, serde_json::json!({}))).await;
                assert_eq!(st, StatusCode::NOT_FOUND, "{method} {uri}");
            }
        }
    }

    /// The one who asks must not learn the approval code: not from the answer
    /// that asks for approval, not from asking again, and not from the reply to
    /// the decision. Only the owner's approvals inbox carries it.
    #[tokio::test]
    async fn approval_code_only_in_owner_inbox_over_http() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(test_state(dir.path()));
        let exec = serde_json::json!({
            "session_id": "s1",
            "actor": "owner",
            "tool_name": "shell_exec",
            "command": "mkdir newdir",
            "source_trust": "user",
            "sandbox_mode": "workspace_write",
            "approval_policy": "untrusted",
        });
        let (st, asked) = send(&app, authed_json("POST", "/api/sandbox/exec", exec.clone())).await;
        assert_eq!(st, StatusCode::OK, "{}", asked);
        assert_eq!(asked["status"], "approval_required", "{}", asked);
        let id = asked["approval"]["id"].as_str().expect("approval id").to_string();

        let (_, owner) = send(&app, authed_json("GET", "/api/approvals", serde_json::Value::Null)).await;
        assert_eq!(owner[0]["id"], id.as_str());
        let code = owner[0]["code"].as_str().expect("owner inbox has code").to_string();
        assert_eq!(code.len(), crate::db::APPROVAL_CODE_LEN);
        assert!(!asked.to_string().contains(&code), "the answer leaks the code: {}", asked);

        // Asking again with the public id, before the owner decided.
        let mut again = exec;
        again["approval_id"] = id.as_str().into();
        let (_, waiting) = send(&app, authed_json("POST", "/api/sandbox/exec", again)).await;
        assert!(!waiting.to_string().contains(&code), "the second answer leaks the code: {}", waiting);
        assert_eq!(waiting["approval"]["usable"], false, "{}", waiting);

        // The other places that list the request.
        for uri in ["/api/inbox", "/api/audit", "/api/phone/approvals"] {
            let (st, seen) = send(&app, authed_json("GET", uri, serde_json::Value::Null)).await;
            assert_eq!(st, StatusCode::OK, "{} {}", uri, seen);
            assert!(seen.to_string().contains("mkdir newdir"), "{} does not list the request: {}", uri, seen);
            assert!(!seen.to_string().contains(&code), "{} leaks the code: {}", uri, seen);
        }

        let (st, decided) = send(
            &app,
            authed_json("POST", &format!("/api/approvals/{}/decide", code), serde_json::json!({ "decision": "approved" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(decided["status"], "approved");
        assert!(!decided.to_string().contains(&code), "decide reply echoes code: {}", decided);
    }

    /// Brute force through the decide route is locked out (429) after
    /// APPROVAL_MAX_FAILED_ATTEMPTS wrong codes, and the lockout also stops
    /// the sandbox path from redeeming the right code.
    #[tokio::test]
    async fn approval_brute_force_is_locked_out_across_paths() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let exec = |code: Option<String>| ToolExecRequest {
            session_id: "s1".into(),
            actor: "agent".into(),
            tool_name: "shell_exec".into(),
            command: "mkdir newdir".into(),
            source_trust: "agent".into(),
            sandbox_mode: crate::sandbox::SandboxMode::WorkspaceWrite,
            approval_policy: crate::sandbox::ApprovalPolicy::Granular,
            approval_code: code,
            approver: None,
        };
        let first = execute_sandboxed_tool(&db, &ws, &exec(None)).await.unwrap();
        assert_eq!(first.status, "approval_required");
        let code = db.list_approvals().unwrap()[0]["code"].as_str().unwrap().to_string();

        for i in 0..crate::db::APPROVAL_MAX_FAILED_ATTEMPTS {
            let (st, _) = send(
                &app,
                authed_json("POST", &format!("/api/approvals/{:08X}/decide", i), serde_json::json!({ "decision": "approved" })),
            )
            .await;
            assert_eq!(st, StatusCode::NOT_FOUND);
        }
        let (st, body) = send(
            &app,
            authed_json("POST", "/api/approvals/FFFFFFFF/decide", serde_json::json!({ "decision": "approved" })),
        )
        .await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{}", body);

        let locked = execute_sandboxed_tool(&db, &ws, &exec(Some(code.clone()))).await.unwrap();
        assert_eq!(locked.status, "approval_required", "{}", locked.reason);
        assert!(locked.reason.contains("locked"), "{}", locked.reason);
        assert!(!ws.join("newdir").exists());
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "pending");
    }

    /// A correct code submitted with a different command is refused without
    /// being burned, so the owner can still approve the real action.
    #[tokio::test]
    async fn mismatched_command_does_not_burn_approval() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("m.db")).unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let exec = |cmd: &str, code: Option<String>| ToolExecRequest {
            session_id: "s1".into(),
            actor: "agent".into(),
            tool_name: "shell_exec".into(),
            command: cmd.into(),
            source_trust: "agent".into(),
            sandbox_mode: crate::sandbox::SandboxMode::WorkspaceWrite,
            approval_policy: crate::sandbox::ApprovalPolicy::Granular,
            approval_code: code,
            approver: None,
        };
        execute_sandboxed_tool(&db, &ws, &exec("mkdir gooddir", None)).await.unwrap();
        let code = db.list_approvals().unwrap()[0]["code"].as_str().unwrap().to_string();

        let wrong = execute_sandboxed_tool(&db, &ws, &exec("mkdir otherdir", Some(code.clone()))).await.unwrap();
        assert_eq!(wrong.status, "blocked_approval_mismatch");
        assert!(!ws.join("otherdir").exists());
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "pending", "mismatch must not burn the code");
        // The still-live code must not leak into the requester's reply or
        // the audit log.
        assert!(!wrong.reason.contains(&code), "reason leaks live code: {}", wrong.reason);
        assert!(!serde_json::to_string(&wrong).unwrap().contains(&code));
        let audit = serde_json::to_string(&db.list_audit_log().unwrap()).unwrap();
        assert!(!audit.contains(&code), "audit log leaks live code: {}", audit);

        let right = execute_sandboxed_tool(&db, &ws, &exec("mkdir gooddir", Some(code))).await.unwrap();
        assert_ne!(right.status, "approval_required", "{}", right.reason);
        assert_ne!(right.status, "blocked_approval_mismatch", "{}", right.reason);
        assert_eq!(db.list_approvals().unwrap()[0]["status"], "approved");
    }

    // ---------- Local Only leak regression tests ----------

    const TOKEN: &str = "test-token-0123456789abcdef0123456789";

    fn authed_json(method: &str, uri: &str, body: serde_json::Value) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {}", TOKEN))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn send(app: &Router, req: Request<Body>) -> (StatusCode, serde_json::Value) {
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, json)
    }

    fn is_local_only_block(v: &serde_json::Value) -> bool {
        v.to_string().contains("messages only go to")
    }

    #[tokio::test]
    async fn branch_inherits_parent_privacy_and_provider() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let parent = db
            .create_session("p", "local_only", "qwen3-4b-local", "local_builtin", "Auto", "Simple", "native")
            .unwrap();

        let (status, body) = send(
            &app,
            authed_json("POST", &format!("/api/sessions/{}/branch", parent.id), serde_json::json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let branch = db
            .get_session(body["branch_id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(branch.privacy_class, "local_only");
        assert_eq!(branch.provider, "local_builtin");
        assert_eq!(branch.model_id, "qwen3-4b-local");

        // Unknown parent -> 404, not a fresh API-enabled session.
        let (status, _) = send(
            &app,
            authed_json("POST", "/api/sessions/does-not-exist/branch", serde_json::json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// Issue #18: every chat path refuses a request naming a local GGUF file
    /// whose contents changed since the gateway recorded it, and logs it.
    #[tokio::test]
    async fn chat_paths_refuse_changed_model_file() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let superbot = state.superbot.clone();
        let app = build_router(state);

        let models = dir.path().join("models");
        std::fs::create_dir_all(&models).unwrap();
        let good = models.join("good-q4.gguf");
        let bad = models.join("tampered-q4.gguf");
        let mut good_hdr = Vec::new();
        good_hdr.extend_from_slice(b"GGUF");
        good_hdr.extend_from_slice(&3u32.to_le_bytes());
        good_hdr.extend_from_slice(&0u64.to_le_bytes());
        good_hdr.extend_from_slice(&0u64.to_le_bytes());
        std::fs::write(&good, &good_hdr).unwrap();
        std::fs::write(&bad, &good_hdr).unwrap();

        // Recorded through the owner endpoint (discovery does the same in the background).
        for p in [&good, &bad] {
            let (st, rec) = send(
                &app,
                authed_json("POST", "/api/models/integrity", serde_json::json!({ "path": p, "action": "verify" })),
            )
            .await;
            assert_eq!(st, StatusCode::OK, "{}", rec);
            assert_eq!(rec["status"], "unverified");
        }
        // Tamper (same length) and re-check.
        std::fs::write(&bad, b"GGUF\x03\x00\x00\x00EVIL-weights").unwrap();
        let (_, rec) = send(
            &app,
            authed_json("POST", "/api/models/integrity", serde_json::json!({ "path": bad, "action": "verify" })),
        )
        .await;
        assert_eq!(rec["status"], "changed", "{}", rec);
        let (_, listing) = send(&app, authed_json("GET", "/api/models/integrity", serde_json::Value::Null)).await;
        assert_eq!(listing["files"].as_array().unwrap().len(), 2);

        let refused = |body: &serde_json::Value| body.to_string().contains("integrity check");

        // Session chat
        let s = db
            .create_session("s", "local_only", "file:tampered-q4.gguf", "llamacpp", "Auto", "Simple", "native")
            .unwrap();
        let (st, body) = send(
            &app,
            authed_json("POST", &format!("/api/sessions/{}/messages", s.id), serde_json::json!({ "text": "hi" })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{}", body);
        assert!(refused(&body));
        // The unchanged file is not refused by the integrity gate.
        let (_, body) = send(
            &app,
            authed_json(
                "POST",
                &format!("/api/sessions/{}/messages", s.id),
                serde_json::json!({ "text": "hi", "model_id": "good-q4", "provider": "local_builtin" }),
            ),
        )
        .await;
        assert!(!refused(&body), "unchanged file was refused: {}", body);

        // /v1 proxy
        let (st, body) = send(
            &app,
            authed_json(
                "POST",
                "/v1/chat/completions",
                serde_json::json!({ "model": "tampered-q4.gguf", "provider": "llamacpp", "messages": [{ "role": "user", "content": "hi" }] }),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert!(refused(&body), "v1: {}", body);

        // Bot chat
        let bot = superbot
            .create_bot("Local", "help", None, None, None, Some("llamacpp"), Some("tampered-q4"), None)
            .unwrap();
        let (_, body) = send(
            &app,
            authed_json("POST", &format!("/api/bots/{}/messages", bot.id), serde_json::json!({ "content": "hi" })),
        )
        .await;
        assert!(refused(&body), "bot: {}", body);

        // Cascade
        let (st, body) = send(
            &app,
            authed_json(
                "POST",
                "/api/cascade/solve",
                serde_json::json!({ "prompt": "p", "test_code": "", "fast_provider": "llamacpp", "fast_model": "tampered-q4" }),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert!(refused(&body), "cascade: {}", body);

        // Team run
        let (st, body) = send(
            &app,
            authed_json(
                "POST",
                "/api/teams/run",
                serde_json::json!({
                    "task": "t", "strategy": "solo", "privacy_class": "local_only",
                    "participants": [{ "id": "p1", "display_name": "P1", "provider": "llamacpp",
                        "model_id": "file:tampered-q4.gguf", "role": "implementer", "muted": false }]
                }),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "teams: {}", body);

        // Benchmark
        let (st, _) = send(
            &app,
            authed_json("POST", "/api/benchmark/run", serde_json::json!({ "provider": "llamacpp", "model_id": "tampered-q4" })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);

        let audits = db.list_audit_log().unwrap();
        let blocked = audits.iter().filter(|a| a["outcome"] == "blocked_model_integrity").count();
        assert!(blocked >= 6, "expected an audit row per refusal, got {}", blocked);

        // The tampered bytes do not pass the scan, so accepting them is refused.
        let accept = || authed_json("POST", "/api/models/integrity", serde_json::json!({ "path": bad, "action": "accept" }));
        let (_, rec) = send(&app, accept()).await;
        assert_eq!(rec["status"], "quarantined", "{}", rec);

        // Owner accepts new, well-formed contents: no longer refused.
        std::fs::write(&bad, crate::model_integrity::scanner::build_test_gguf(Some("new weights"), &[])).unwrap();
        let (_, rec) = send(&app, accept()).await;
        assert_eq!(rec["status"], "unverified", "{}", rec);
        let (_, body) = send(
            &app,
            authed_json(
                "POST",
                "/v1/chat/completions",
                serde_json::json!({ "model": "tampered-q4.gguf", "provider": "local_builtin", "messages": [{ "role": "user", "content": "hi" }] }),
            ),
        )
        .await;
        assert!(!refused(&body), "accepted file still refused: {}", body);
    }

    #[tokio::test]
    async fn chat_request_cannot_loosen_local_only_session() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let s = db
            .create_session("s", "local_only", "gemini-3.5-flash-lite", "gemini", "Auto", "Simple", "native")
            .unwrap();
        // The UI always sends its global toggle (default api_ok).
        let (status, body) = send(
            &app,
            authed_json(
                "POST",
                &format!("/api/sessions/{}/messages", s.id),
                serde_json::json!({ "text": "hello", "privacy_class": "api_ok" }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(is_local_only_block(&body), "expected Local Only block, got {}", body);
    }

    #[tokio::test]
    async fn local_only_lock_covers_bots_delegate_channels_cascade_and_v1() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let superbot = state.superbot.clone();
        let app = build_router(state);

        let (status, body) = send(
            &app,
            authed_json("PUT", "/api/settings/local-only", serde_json::json!({ "enabled": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["enabled"], true);

        let bot = superbot
            .create_bot("Scout", "research", None, None, None, Some("gemini"), Some("gemini-3.5-flash-lite"), None)
            .unwrap();
        let helper = superbot
            .create_bot("Helper", "help", None, None, None, Some("claude"), Some("claude-sonnet-5-5"), None)
            .unwrap();

        // Bot chat
        let (_, body) = send(
            &app,
            authed_json("POST", &format!("/api/bots/{}/messages", bot.id), serde_json::json!({ "content": "hi" })),
        )
        .await;
        assert!(is_local_only_block(&body), "bot chat: {}", body);

        // Delegation
        let (_, body) = send(
            &app,
            authed_json(
                "POST",
                &format!("/api/bots/{}/delegate", bot.id),
                serde_json::json!({ "target_bot_id": helper.id, "task": "summarize" }),
            ),
        )
        .await;
        assert!(is_local_only_block(&body), "delegate: {}", body);

        // Channel @mention: the bot must not run, and the reason is surfaced.
        let (status, body) = send(
            &app,
            authed_json("POST", "/api/channels/general/messages", serde_json::json!({ "content": "@Scout hello" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["mentioned_bots_dispatched"], 0);
        assert!(is_local_only_block(&body["agent_errors"]), "channel: {}", body);

        // Cascade solve
        let (_, body) = send(
            &app,
            // No paid default any more (#71): name the paid draft model.
            authed_json(
                "POST",
                "/api/cascade/solve",
                serde_json::json!({ "prompt": "p", "test_code": "", "fast_provider": "gemini", "fast_model": "gemini-3.5-flash-lite" }),
            ),
        )
        .await;
        assert!(is_local_only_block(&body), "cascade: {}", body);

        // /v1 proxy
        let (_, body) = send(
            &app,
            authed_json(
                "POST",
                "/v1/chat/completions",
                serde_json::json!({ "model": "gemini-3.5-flash-lite", "messages": [{ "role": "user", "content": "hi" }] }),
            ),
        )
        .await;
        assert!(is_local_only_block(&body), "v1: {}", body);

        // The model picker answers by the lock too.
        let (_, body) = send(&app, authed_json("POST", "/api/model-picker", serde_json::json!({ "privacy_class": "api_ok" }))).await;
        assert_eq!(body["privacy_class"], "local_only", "picker: {}", body);
    }

    #[tokio::test]
    async fn v1_proxy_honours_per_request_local_only() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(test_state(dir.path()));
        let (_, body) = send(
            &app,
            authed_json(
                "POST",
                "/v1/chat/completions",
                serde_json::json!({
                    "model": "gemini-3.5-flash-lite",
                    "privacy_class": "local_only",
                    "messages": [{ "role": "user", "content": "hi" }]
                }),
            ),
        )
        .await;
        assert!(is_local_only_block(&body), "v1: {}", body);
    }

    #[tokio::test]
    async fn sse_stream_emits_deltas_done_and_enforces_local_only() {
        use http_body_util::BodyExt;
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(test_state(dir.path()));

        let (_, sess) = send(
            &app,
            authed_json(
                "POST",
                "/api/sessions",
                serde_json::json!({
                    "title": "sse-test",
                    "provider": "local_builtin",
                    "model_id": "local-echo",
                    "privacy_class": "local_only"
                }),
            ),
        )
        .await;
        let sid = sess["id"].as_str().unwrap();

        let resp = app
            .clone()
            .oneshot(authed_json(
                "POST",
                &format!("/api/sessions/{}/messages/stream", sid),
                serde_json::json!({
                    "text": "hello streaming world",
                    "provider": "local_builtin",
                    "model_id": "local-echo",
                    "privacy_class": "local_only"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(ct.contains("text/event-stream"), "got content-type: {}", ct);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body_str = String::from_utf8_lossy(&bytes);
        assert!(body_str.contains("event: meta"), "missing meta: {}", body_str);
        assert!(body_str.contains("event: delta"), "missing delta: {}", body_str);
        assert!(body_str.contains("event: done"), "missing done: {}", body_str);

        let blocked = app
            .clone()
            .oneshot(authed_json(
                "POST",
                &format!("/api/sessions/{}/messages/stream", sid),
                serde_json::json!({
                    "text": "secret",
                    "provider": "gemini",
                    "model_id": "gemini-3.5-flash-lite",
                    "privacy_class": "api_ok"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(blocked.status(), StatusCode::BAD_REQUEST);
        let blocked_bytes = blocked.into_body().collect().await.unwrap().to_bytes();
        let blocked_str = String::from_utf8_lossy(&blocked_bytes);
        assert!(blocked_str.contains("privacy_refused"), "expected a privacy refusal: {}", blocked_str);
        assert!(blocked_str.contains("Local Only"), "expected Local Only block: {}", blocked_str);
        assert!(!blocked_str.contains("event: delta"), "{}", blocked_str);

        // Metadata / SSRF endpoint is blocked on streaming endpoint too
        let ssrf = app
            .clone()
            .oneshot(authed_json(
                "POST",
                &format!("/api/sessions/{}/messages/stream", sid),
                serde_json::json!({
                    "text": "hi",
                    "provider": "ollama",
                    "model_id": "llama3",
                    "endpoint": "http://169.254.169.254/latest",
                    "privacy_class": "local_only"
                }),
            ))
            .await
            .unwrap();
        let ssrf_bytes = ssrf.into_body().collect().await.unwrap().to_bytes();
        let ssrf_str = String::from_utf8_lossy(&ssrf_bytes);
        // A metadata host is not a free destination, so the spend gate refuses
        // it before the stream starts (#101); either way nothing is streamed.
        assert!(
            ssrf_str.contains("event: error") || ssrf_str.contains("spend_refused"),
            "expected SSRF refusal: {}",
            ssrf_str
        );
        assert!(!ssrf_str.contains("event: delta"), "SSRF endpoint streamed: {}", ssrf_str);

        // Workspace canary token is blocked on streaming endpoint too
        let canary = app
            .clone()
            .oneshot(authed_json(
                "POST",
                &format!("/api/sessions/{}/messages/stream", sid),
                serde_json::json!({
                    "text": crate::egress::WORKSPACE_CANARY_TOKEN,
                    "provider": "local_builtin",
                    "model_id": "local-echo",
                    "privacy_class": "local_only"
                }),
            ))
            .await
            .unwrap();
        let canary_bytes = canary.into_body().collect().await.unwrap().to_bytes();
        let canary_str = String::from_utf8_lossy(&canary_bytes);
        assert!(canary_str.contains("event: error"), "expected canary error event: {}", canary_str);
        assert!(canary_str.contains("canary"), "expected canary block message: {}", canary_str);
    }

    // ---------- #55 session registry: runs survive the browser ----------

    /// A local OpenAI-compatible streaming provider the test controls: it
    /// sends delta "A" at once, then waits for `release` before sending "B",
    /// "C" and the end of the stream. `closed_early` is set if the gateway
    /// drops the upstream connection before release (a real abort).
    struct FakeProvider {
        addr: std::net::SocketAddr,
        release: Arc<tokio::sync::Notify>,
        closed_early: Arc<std::sync::atomic::AtomicBool>,
        request: Arc<std::sync::Mutex<String>>,
    }

    async fn fake_provider() -> FakeProvider {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        let closed_early = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let request = Arc::new(std::sync::Mutex::new(String::new()));
        let (release_bg, closed_bg, request_bg) = (release.clone(), closed_early.clone(), request.clone());
        tokio::spawn(async move {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let mut buf = vec![0u8; 16384];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            *request_bg.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).to_string();
            let chunk = |s: &str| format!("{:x}\r\n{}\r\n", s.len(), s);
            let frame = |t: &str| chunk(&format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{}\"}}}}]}}\n\n", t));
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
                .await;
            let _ = sock.write_all(frame("A").as_bytes()).await;
            let _ = sock.flush().await;
            let mut probe = [0u8; 16];
            tokio::select! {
                _ = release_bg.notified() => {}
                r = sock.read(&mut probe) => {
                    if matches!(r, Ok(0) | Err(_)) {
                        closed_bg.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    return;
                }
            }
            for t in ["B", "C"] {
                let _ = sock.write_all(frame(t).as_bytes()).await;
            }
            let _ = sock.write_all(chunk("data: [DONE]\n\n").as_bytes()).await;
            let _ = sock.write_all(b"0\r\n\r\n").await;
            let _ = sock.flush().await;
        });
        FakeProvider { addr, release, closed_early, request }
    }

    #[derive(Debug)]
    struct Sse_ {
        id: Option<String>,
        event: String,
        data: serde_json::Value,
    }

    fn parse_sse(raw: &str) -> Vec<Sse_> {
        raw.replace("\r\n", "\n")
            .split("\n\n")
            .filter_map(|block| {
                let (mut id, mut event, mut data) = (None, String::from("message"), String::new());
                for line in block.lines() {
                    if let Some(v) = line.strip_prefix("id:") {
                        id = Some(v.trim().to_string());
                    } else if let Some(v) = line.strip_prefix("event:") {
                        event = v.trim().to_string();
                    } else if let Some(v) = line.strip_prefix("data:") {
                        data.push_str(v.trim());
                    }
                }
                if data.is_empty() {
                    return None;
                }
                Some(Sse_ { id, event, data: serde_json::from_str(&data).unwrap_or(serde_json::Value::Null) })
            })
            .collect()
    }

    /// Read an SSE body until `done(events)` holds or the body ends.
    async fn read_sse_until(body: &mut Body, buf: &mut String, done: impl Fn(&[Sse_]) -> bool) -> Vec<Sse_> {
        use http_body_util::BodyExt;
        loop {
            let evs = parse_sse(buf);
            if done(&evs) {
                return evs;
            }
            match tokio::time::timeout(std::time::Duration::from_secs(5), body.frame()).await {
                Ok(Some(Ok(f))) => {
                    if let Some(d) = f.data_ref() {
                        buf.push_str(&String::from_utf8_lossy(d));
                    }
                }
                Ok(_) => return parse_sse(buf),
                Err(_) => panic!("timed out waiting for SSE; got so far: {}", buf),
            }
        }
    }

    async fn read_sse_to_end(body: &mut Body) -> Vec<Sse_> {
        let mut buf = String::new();
        read_sse_until(body, &mut buf, |_| false).await
    }

    fn deltas(evs: &[Sse_]) -> String {
        evs.iter()
            .filter(|e| e.event == "delta")
            .map(|e| e.data["delta"].as_str().unwrap_or("").to_string())
            .collect()
    }

    fn count(evs: &[Sse_], name: &str) -> usize {
        evs.iter().filter(|e| e.event == name).count()
    }

    fn authed_get(uri: &str) -> Request<Body> {
        Request::get(uri)
            .header("authorization", format!("Bearer {}", TOKEN))
            .body(Body::empty())
            .unwrap()
    }

    async fn new_ollama_session(app: &Router) -> String {
        let (_, sess) = send(
            app,
            authed_json(
                "POST",
                "/api/sessions",
                serde_json::json!({
                    "title": "registry",
                    "provider": "ollama",
                    "model_id": "llama3",
                    "privacy_class": "local_only"
                }),
            ),
        )
        .await;
        sess["id"].as_str().unwrap().to_string()
    }

    /// Start a streamed reply against the fake provider and read up to the
    /// first delta. Returns the open response body and that delta's cursor.
    async fn start_stream(app: &Router, sid: &str, fp: &FakeProvider, text: &str) -> (Body, Option<String>) {
        let resp = app
            .clone()
            .oneshot(authed_json(
                "POST",
                &format!("/api/sessions/{}/messages/stream", sid),
                serde_json::json!({
                    "text": text,
                    "provider": "ollama",
                    "model_id": "llama3",
                    "endpoint": format!("http://{}", fp.addr),
                    "privacy_class": "local_only"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();
        let mut buf = String::new();
        let evs = read_sse_until(&mut body, &mut buf, |e| count(e, "delta") >= 1).await;
        let first = evs.iter().find(|e| e.event == "delta").unwrap();
        assert_eq!(first.data["delta"], "A");
        (body, first.id.clone())
    }

    async fn run_status(app: &Router, sid: &str) -> serde_json::Value {
        send(app, authed_get(&format!("/api/sessions/{}/run", sid))).await.1
    }

    async fn wait_for_run_state(app: &Router, sid: &str, want: &str) -> serde_json::Value {
        for _ in 0..100 {
            let v = run_status(app, sid).await;
            if v["run"]["state"] == want {
                return v;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("run never reached state {}: {}", want, run_status(app, sid).await);
    }

    fn assistant_texts(db: &Database, sid: &str) -> Vec<String> {
        db.list_events_since(sid, 0)
            .unwrap()
            .into_iter()
            .filter(|e| e.actor_kind == "assistant")
            .map(|e| e.payload["text"].as_str().unwrap_or("").to_string())
            .collect()
    }

    /// The engine's own timings come with the end of a stream and are carried
    /// by the reply's `done` event, beside TOOL's estimate (#145).
    #[tokio::test]
    async fn a_streamed_reply_carries_the_engines_timings() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await {
                let mut buf = vec![0u8; 16384];
                let _ = sock.read(&mut buf).await;
                let parts = [
                    r#"{"choices":[{"delta":{"content":"hi"}}]}"#,
                    r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"timings":{"cache_n":30,"prompt_n":6,"prompt_ms":30.0,"prompt_per_second":200.0,"predicted_n":35,"predicted_ms":700.0,"predicted_per_second":50.0}}"#,
                    "[DONE]",
                ];
                let body: String = parts.iter().map(|p| format!("data: {p}\n\n")).collect();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let sid = new_ollama_session(&app).await;
        let resp = app
            .clone()
            .oneshot(authed_json(
                "POST",
                &format!("/api/sessions/{}/messages/stream", sid),
                serde_json::json!({
                    "text": "hello",
                    "provider": "ollama",
                    "model_id": "llama3",
                    "endpoint": format!("http://{}", addr),
                    "privacy_class": "local_only"
                }),
            ))
            .await
            .unwrap();
        let events = read_sse_to_end(&mut resp.into_body()).await;
        let done = events.iter().find(|e| e.event == "done").expect("a done event");
        let metrics = &done.data["metrics"];
        // The figures are saved with the reply, like its other figures.
        let saved = db.list_events_since(&sid, 0).unwrap().pop().unwrap();
        assert_eq!(saved.actor_kind, "assistant");
        assert_eq!(saved.payload["metrics"]["engine_timings"], metrics["engine_timings"]);
        assert_eq!(metrics["engine_timings"]["source"], "engine_reported", "{metrics}");
        assert_eq!(metrics["engine_timings"]["write_tok_per_sec"], 50.0);
        assert_eq!(metrics["engine_timings"]["prompt_tokens_cached"], 30);
        // TOOL counted the streamed tokens itself.
        assert_eq!(metrics["tok_per_sec_source"], "estimated");
    }

    /// The answers carry only what the gateway has: no money figures on the
    /// ticket board, only the runtime it runs, and a simulated bot reply that
    /// names no harness adapter.
    #[tokio::test]
    async fn answers_carry_nothing_the_gateway_does_not_have() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(test_state(dir.path()));

        let new = serde_json::json!({ "title": "Ship", "assignee_handle": "developer" });
        let (_, made) = send(&app, authed_json("POST", "/api/tickets", new)).await;
        let id = made["id"].as_str().unwrap().to_string();
        let change = serde_json::json!({ "status": "review", "add_spent_usd": 5.0 });
        let (_, changed) = send(&app, authed_json("POST", &format!("/api/tickets/{id}/update"), change)).await;
        assert_eq!(changed["status"], "review", "{changed}");
        let (_, list) = send(&app, authed_get("/api/tickets")).await;
        assert!(list.get("total_spent_usd").is_none(), "{list}");
        for ticket in [&made, &changed, &list["tickets"][0]] {
            assert!(ticket.get("spent_usd").is_none() && ticket.get("budget_usd").is_none(), "{ticket}");
        }

        let (_, adapters) = send(&app, authed_get("/api/runtime/adapters")).await;
        let shown: Vec<_> = adapters.as_array().unwrap().iter().map(|a| (&a["id"], &a["status"])).collect();
        assert_eq!(shown, [(&serde_json::json!("native"), &serde_json::json!("active_default"))]);

        let ask = serde_json::json!({ "content": "hello", "simulate_only": true });
        let (_, reply) = send(&app, authed_json("POST", "/api/bots/developer/messages", ask)).await;
        let text = reply.to_string();
        assert!(text.contains("received your request") && !text.contains("codex_cli"), "{text}");
    }

    /// The usage list says how each row's first words were timed: a streamed
    /// reply when they came, a reply in one piece only the whole time.
    #[tokio::test]
    async fn the_usage_list_says_how_each_reply_was_timed() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await {
                let mut buf = vec![0u8; 16384];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let (kind, body) = if String::from_utf8_lossy(&buf[..n]).contains("\"stream\":true") {
                    let parts = [
                        r#"{"choices":[{"delta":{"content":"hi"}}]}"#,
                        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                        "[DONE]",
                    ];
                    ("text/event-stream", parts.iter().map(|p| format!("data: {p}\n\n")).collect::<String>())
                } else {
                    let one = r#"{"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}],"message":{"content":"hi"},"done":true}"#;
                    ("application/json", one.to_string())
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(test_state(dir.path()));
        for (route, want) in [("messages/stream", "measured"), ("messages", "upper_bound_full_response")] {
            let sid = new_ollama_session(&app).await;
            let resp = app
                .clone()
                .oneshot(authed_json(
                    "POST",
                    &format!("/api/sessions/{sid}/{route}"),
                    serde_json::json!({
                        "text": "hello",
                        "provider": "ollama",
                        "model_id": "llama3",
                        "endpoint": format!("http://{addr}"),
                        "privacy_class": "local_only"
                    }),
                ))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{route}");
            if route == "messages/stream" {
                read_sse_to_end(&mut resp.into_body()).await;
            }
            let (_, rows) = send(&app, authed_get(&format!("/api/usage?session_id={sid}"))).await;
            assert_eq!(rows.as_array().map(Vec::len), Some(1), "{route}: {rows}");
            assert_eq!(rows[0]["ttft_source"], want, "{route}: {rows}");
        }
    }

    /// A streamed reply is "measured" only when words were shown. Without
    /// them the time is the whole reply's, in the usage row and in the reply's
    /// own figures alike.
    #[tokio::test]
    async fn a_stream_is_measured_only_when_words_were_shown() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const WHOLE: &str = "upper_bound_full_response";
        const STOP: &str = r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
        const FILTERED: &str = r#"{"choices":[{"delta":{},"finish_reason":"content_filter"}]}"#;
        const WORDS: &str = r#"{"choices":[{"delta":{"content":"hi"}}]}"#;
        let cases: [(&str, &[&str], &str); 9] = [
            (
                "white space, then words",
                &[r#"{"choices":[{"delta":{"content":" \n "}}]}"#, WORDS, STOP],
                "measured",
            ),
            ("no text", &[STOP], WHOLE),
            ("thinking never closed", &[r#"{"choices":[{"delta":{"content":"<think>hmm"}}]}"#, STOP], WHOLE),
            ("thinking, then nothing", &[r#"{"choices":[{"delta":{"content":"<think>hmm</think>\n"}}]}"#, STOP], WHOLE),
            ("white space only", &[r#"{"choices":[{"delta":{"content":" \n "}}]}"#, STOP], WHOLE),
            ("declined with no text", &[FILTERED], WHOLE),
            ("thinking, then words", &[r#"{"choices":[{"delta":{"content":"<think>hmm</think>"}}]}"#, WORDS, STOP], "measured"),
            ("words held back to the end", &[r#"{"choices":[{"delta":{"content":"<thi"}}]}"#, STOP], "measured"),
            ("declined after words", &[WORDS, FILTERED], "measured"),
        ];
        for (name, parts, want) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let body: String = parts.iter().chain(&["[DONE]"]).map(|p| format!("data: {p}\n\n")).collect();
            tokio::spawn(async move {
                while let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await {
                    let mut buf = vec![0u8; 16384];
                    let _ = sock.read(&mut buf).await;
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(reply.as_bytes()).await;
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let app = build_router(test_state(dir.path()));
            let sid = new_ollama_session(&app).await;
            let resp = app
                .clone()
                .oneshot(authed_json(
                    "POST",
                    &format!("/api/sessions/{sid}/messages/stream"),
                    serde_json::json!({
                        "text": "hello",
                        "provider": "ollama",
                        "model_id": "llama3",
                        "endpoint": format!("http://{addr}"),
                        "privacy_class": "local_only"
                    }),
                ))
                .await
                .unwrap();
            let events = read_sse_to_end(&mut resp.into_body()).await;
            let (_, rows) = send(&app, authed_get(&format!("/api/usage?session_id={sid}"))).await;
            assert_eq!(rows.as_array().map(Vec::len), Some(1), "{name}: {rows}");
            assert_eq!(rows[0]["ttft_source"], want, "{name}: {rows}");
            // What was sent while it streamed never claims more than the row.
            for delta in events.iter().filter(|e| e.event == "delta") {
                let shown = delta.data["delta"].as_str().unwrap();
                let source = if shown.trim().is_empty() { serde_json::Value::Null } else { "measured".into() };
                assert_eq!(delta.data["ttft_source"], source, "{name}: {}", delta.data);
            }
            // White space before the words is not sent as a piece of its own.
            if name == "white space, then words" {
                let sources: Vec<_> = events.iter().filter(|e| e.event == "delta").map(|e| &e.data["ttft_source"]).collect();
                assert!(!sources.is_empty() && sources.iter().all(|s| *s == "measured"), "{name}: {events:?}");
            }
            if name.starts_with("declined") {
                assert!(events.iter().any(|e| e.event == "error"), "{name}: {events:?}");
            } else {
                let done = events.iter().find(|e| e.event == "done").expect(name);
                let metrics = &done.data["metrics"];
                assert_eq!(metrics["ttft_source"], want, "{name}: {metrics}");
                assert_eq!(metrics["ttft_ms"], rows[0]["ttft_ms"], "{name}: {metrics}");
            }
        }
    }

    /// "measured" is the time to the first words, not to the end. With no
    /// words it is the whole reply's time. The stand-in pauses in between.
    #[tokio::test]
    async fn the_first_words_are_timed_when_they_come_not_at_the_end() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const PAUSE: u64 = 1000;
        let cases = [("words", "hi", "measured"), ("thinking only", "<think>hmm</think>", "upper_bound_full_response")];
        for (name, content, want) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let first = format!("data: {}\n\n", serde_json::json!({ "choices": [{ "delta": { "content": content } }] }));
            tokio::spawn(async move {
                while let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await {
                    let mut buf = vec![0u8; 16384];
                    let _ = sock.read(&mut buf).await;
                    // No length: the reply ends when the connection closes.
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(format!("{head}{first}").as_bytes()).await;
                    let _ = sock.flush().await;
                    tokio::time::sleep(std::time::Duration::from_millis(PAUSE)).await;
                    let end = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                    let _ = sock.write_all(end.as_bytes()).await;
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let app = build_router(test_state(dir.path()));
            let sid = new_ollama_session(&app).await;
            let asked = std::time::Instant::now();
            let resp = app
                .clone()
                .oneshot(authed_json(
                    "POST",
                    &format!("/api/sessions/{sid}/messages/stream"),
                    serde_json::json!({
                        "text": "hello",
                        "provider": "ollama",
                        "model_id": "llama3",
                        "endpoint": format!("http://{addr}"),
                        "privacy_class": "local_only"
                    }),
                ))
                .await
                .unwrap();
            read_sse_to_end(&mut resp.into_body()).await;
            let whole_ms = asked.elapsed().as_secs_f64() * 1000.0;
            let (_, rows) = send(&app, authed_get(&format!("/api/usage?session_id={sid}"))).await;
            assert_eq!(rows[0]["ttft_source"], want, "{name}: {rows}");
            let ttft = rows[0]["ttft_ms"].as_f64().unwrap();
            if want == "measured" {
                // Against this request's own length, so a slow computer is fine.
                assert!(ttft < whole_ms - 200.0, "{name}: {ttft} of {whole_ms}");
            } else {
                assert!(ttft >= PAUSE as f64, "{name}: {ttft}");
            }
        }
    }

    /// Acceptance: "reattach after browser close".
    #[tokio::test]
    async fn reattach_after_browser_close_delivers_rest_exactly_once() {
        let fp = fake_provider().await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let sid = new_ollama_session(&app).await;

        let (body, cursor) = start_stream(&app, &sid, &fp, "hello").await;
        drop(body); // the browser closes
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;

        // Checked first so this fails on the old disconnect-aborts behaviour,
        // not merely on the new routes being absent.
        assert!(!fp.closed_early.load(std::sync::atomic::Ordering::SeqCst), "upstream must keep going");
        assert_eq!(db.get_session(&sid).unwrap().unwrap().status, "running");
        let cursor = cursor.expect("delta frames carry an id cursor");
        let st = run_status(&app, &sid).await;
        assert_eq!(st["status"], "working", "closing the client must not end the run: {}", st);

        // One run per session.
        let (code, _) = send(
            &app,
            authed_json(
                "POST",
                &format!("/api/sessions/{}/messages/stream", sid),
                serde_json::json!({ "text": "again", "provider": "ollama", "model_id": "llama3", "privacy_class": "local_only" }),
            ),
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT);

        let resp = app
            .clone()
            .oneshot(authed_get(&format!("/api/sessions/{}/attach?cursor={}", sid, cursor)))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();
        let mut buf = String::new();
        let evs = read_sse_until(&mut body, &mut buf, |e| count(e, "snapshot") == 1).await;
        assert_eq!(evs[0].data["status"], "working");
        assert_eq!(evs[0].data["reset"], false);

        fp.release.notify_one();
        let evs = read_sse_until(&mut body, &mut buf, |e| count(e, "done") == 1).await;
        assert_eq!(deltas(&evs), "BC", "remaining deltas exactly once: {:?}", evs);
        assert_eq!(count(&evs, "reset"), 0);
        assert_eq!(evs.last().unwrap().event, "done");
        let rest = read_sse_to_end(&mut body).await;
        assert!(rest.is_empty(), "stream ends after done: {:?}", rest);

        assert_eq!(assistant_texts(&db, &sid), vec!["ABC".to_string()]);
        let st = run_status(&app, &sid).await;
        assert_eq!(st["run"]["state"], "done");
        assert_eq!(st["status"], "idle", "watched to the end, so seen: {}", st);
        assert_eq!(db.get_session(&sid).unwrap().unwrap().status, "idle");
    }

    #[tokio::test]
    async fn attach_after_completion_and_stale_epoch() {
        let fp = fake_provider().await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let sid = new_ollama_session(&app).await;

        let (body, cursor) = start_stream(&app, &sid, &fp, "hello").await;
        let cursor = cursor.expect("delta frames carry an id cursor");
        drop(body);
        fp.release.notify_one();
        let st = wait_for_run_state(&app, &sid, "done").await;
        assert_eq!(st["status"], "done", "finished while nobody watched = unseen: {}", st);

        // Last-Event-ID works like ?cursor=.
        let req = Request::get(format!("/api/sessions/{}/attach", sid))
            .header("authorization", format!("Bearer {}", TOKEN))
            .header("last-event-id", cursor.clone())
            .body(Body::empty())
            .unwrap();
        let mut body = app.clone().oneshot(req).await.unwrap().into_body();
        let evs = read_sse_to_end(&mut body).await;
        assert_eq!(deltas(&evs), "BC");
        assert_eq!(count(&evs, "done"), 1);
        assert_eq!(run_status(&app, &sid).await["status"], "idle");

        // No cursor: the whole run is replayed.
        let mut body = app
            .clone()
            .oneshot(authed_get(&format!("/api/sessions/{}/attach", sid)))
            .await
            .unwrap()
            .into_body();
        let evs = read_sse_to_end(&mut body).await;
        assert_eq!(deltas(&evs), "ABC");
        assert_eq!(count(&evs, "meta"), 1);
        assert_eq!(count(&evs, "done"), 1);

        // Stale epoch (e.g. from before a restart): reset, no replay.
        let mut body = app
            .clone()
            .oneshot(authed_get(&format!("/api/sessions/{}/attach?cursor=0123456789ab:2", sid)))
            .await
            .unwrap()
            .into_body();
        let evs = read_sse_to_end(&mut body).await;
        assert_eq!(count(&evs, "reset"), 1, "{:?}", evs);
        assert_eq!(deltas(&evs), "");
        let reset = evs.iter().find(|e| e.event == "reset").unwrap();
        assert_eq!(reset.data["run"]["partial_text"], "ABC");
        assert_eq!(reset.id.as_deref(), st["run"]["cursor"].as_str());
        // The client still learns how the finished run ended.
        assert_eq!(count(&evs, "done"), 1, "reset of a finished run must end with done: {:?}", evs);
        assert_eq!(evs.last().unwrap().event, "done");

        // Malformed cursor is a client error, not a silent replay.
        let (code, _) = send(&app, authed_get(&format!("/api/sessions/{}/attach?cursor=nonsense", sid))).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(assistant_texts(&db, &sid).len(), 1);
    }

    #[tokio::test]
    async fn explicit_cancel_stops_the_provider_task() {
        let fp = fake_provider().await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let sid = new_ollama_session(&app).await;

        let secret = "my key is sk-ant-api03-1234567890abcdef1234567890abcdef please stop";
        let (mut body, _) = start_stream(&app, &sid, &fp, secret).await;
        let (code, v) = send(&app, authed_json("POST", &format!("/api/sessions/{}/cancel", sid), serde_json::json!({}))).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(v["cancelled"], true, "{}", v);

        let evs = read_sse_to_end(&mut body).await;
        assert_eq!(count(&evs, "cancelled"), 1, "attached client is told: {:?}", evs);
        for _ in 0..50 {
            if fp.closed_early.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            fp.closed_early.load(std::sync::atomic::Ordering::SeqCst),
            "Stop must drop the upstream request, not leave it generating"
        );
        assert_eq!(db.get_session(&sid).unwrap().unwrap().status, "cancelled");
        assert_eq!(run_status(&app, &sid).await["status"], "cancelled");
        // What was written is kept once, marked as cut off, never as finished (#110).
        assert_eq!(assistant_texts(&db, &sid), [format!("A\n\n{}", crate::chat_queue::CUT_OFF)]);
        let last = db.list_events_since(&sid, 0).unwrap().pop().unwrap();
        assert_eq!(last.payload["stopped_early"], true);

        let (_, again) = send(&app, authed_json("POST", &format!("/api/sessions/{}/cancel", sid), serde_json::json!({}))).await;
        assert_eq!(again["cancelled"], false);
        // Outbound local payload is still redacted.
        assert!(!fp.request.lock().unwrap().contains("sk-ant-api03-1234567890abcdef1234567890abcdef"));
    }

    /// One streamed chat reply from a stand-in engine that sends `body` and
    /// closes. With `missing` above 0 it announces that many bytes more than it
    /// sends, so the connection is lost instead of ending.
    struct Closed {
        events: Vec<Sse_>,
        /// What the chat holds of the reply.
        saved: Vec<serde_json::Value>,
        usage_rows: usize,
        /// The one spend row, once the run has let go of its permit.
        ledger: String,
    }

    async fn reply_from_a_closing_engine(body: String, missing: usize) -> Closed {
        reply_from_an_engine(body, missing, false).await
    }

    /// The same, and with `held` the connection stays open and silent.
    async fn reply_from_an_engine(body: String, missing: usize, held: bool) -> Closed {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await {
                let mut buf = vec![0u8; 16384];
                let _ = sock.read(&mut buf).await;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len() + missing
                );
                let _ = sock.write_all(reply.as_bytes()).await;
                if held {
                    open.push(sock);
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let sid = new_ollama_session(&app).await;
        let ask = serde_json::json!({
            "text": "hello", "provider": "ollama", "model_id": "llama3",
            "endpoint": format!("http://{addr}"), "privacy_class": "local_only"
        });
        let resp = app
            .clone()
            .oneshot(authed_json("POST", &format!("/api/sessions/{sid}/messages/stream"), ask))
            .await
            .unwrap();
        let events = read_sse_to_end(&mut resp.into_body()).await;
        let ledger_status = || {
            db.with_conn(|c| Ok(c.query_row("SELECT status FROM spend_ledger", [], |r| r.get::<_, String>(0))?)).unwrap()
        };
        for _ in 0..250 {
            if ledger_status() != "reserved" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let saved = db
            .list_events_since(&sid, 0)
            .unwrap()
            .into_iter()
            .filter(|e| e.actor_kind == "assistant")
            .map(|e| e.payload)
            .collect();
        Closed { events, saved, usage_rows: db.list_usage(Some(&sid)).unwrap().len(), ledger: ledger_status() }
    }

    const PART: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"one two\"}}]}\n\n";
    const STOPPED: &str = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    const EARLY: &str = "The engine stopped before the reply was finished.";

    /// The words are kept as a reply that was cut off: nothing is measured or
    /// counted for it, and its reservation stays open.
    fn assert_unfinished(name: &str, got: &Closed, why: &str) {
        assert_eq!(count(&got.events, "done"), 0, "{name}: {:?}", got.events);
        let error = got.events.iter().find(|e| e.event == "error").unwrap_or_else(|| panic!("{name}: {:?}", got.events));
        assert_eq!(error.data["error"], format!("{why} What had arrived is kept."), "{name}");
        assert_eq!(error.data["saved"], true, "{name}");
        assert_eq!(got.saved.len(), 1, "{name}: {:?}", got.saved);
        assert_eq!(got.saved[0]["text"], format!("one two\n\n{}", crate::chat_queue::CUT_OFF), "{name}");
        assert_eq!(got.saved[0]["stopped_early"], true, "{name}");
        assert!(got.saved[0].get("metrics").is_none(), "{name}: {}", got.saved[0]);
        assert_eq!(got.usage_rows, 0, "{name}");
        assert_eq!(got.ledger, "unconfirmed", "{name}");
    }

    #[tokio::test]
    async fn a_reply_that_breaks_off_is_kept_as_unfinished() {
        let got = reply_from_a_closing_engine(PART.into(), 0).await;
        assert_unfinished("closed early", &got, EARLY);

        let got = reply_from_a_closing_engine(PART.into(), 100).await;
        assert_eq!(count(&got.events, "done"), 0, "lost: {:?}", got.events);
        let error = got.events.iter().find(|e| e.event == "error").unwrap();
        assert!(error.data["error"].as_str().unwrap().starts_with("Upstream stream interrupted"), "{}", error.data);
        assert_eq!(got.saved.len(), 1, "lost: {:?}", got.saved);
        assert_eq!(got.saved[0]["stopped_early"], true);

        // Before any word there is nothing to keep.
        let got = reply_from_a_closing_engine(String::new(), 0).await;
        let error = got.events.iter().find(|e| e.event == "error").unwrap_or_else(|| panic!("{:?}", got.events));
        assert_eq!(error.data["error"], EARLY);
        assert_eq!(error.data["saved"], false);
        assert!(got.saved.is_empty(), "{:?}", got.saved);
        assert_eq!((got.usage_rows, got.ledger.as_str()), (0, "unconfirmed"));
    }

    /// An error line ends the reply, whatever follows it, and its words are
    /// scrubbed.
    #[tokio::test]
    async fn an_error_line_in_a_stream_leaves_the_reply_unfinished() {
        const KEY: &str = "sk-ant-api03-1234567890abcdef1234567890abcdef";
        let said = "The engine reported an error while it was replying.";
        let after = "data: {\"choices\":[{\"delta\":{\"content\":\" after\"}}]}\n\ndata: [DONE]\n\n";
        let line = format!("data: {{\"error\":{{\"message\":\"out of memory near {KEY}\"}}}}\n\n");
        let got = reply_from_a_closing_engine(format!("{PART}{line}{after}"), 0).await;
        let shown = got.events.iter().find(|e| e.event == "error").unwrap().data["error"].as_str().unwrap().to_string();
        assert!(shown.starts_with(&format!("{said} It said: out of memory near ")), "{shown}");
        assert!(!shown.contains(KEY) && !format!("{:?}{:?}", got.events, got.saved).contains(KEY), "{shown}");
        assert_eq!(got.saved[0]["text"], format!("one two\n\n{}", crate::chat_queue::CUT_OFF));
        assert_eq!((got.usage_rows, got.ledger.as_str()), (0, "unconfirmed"));

        // As a string, and after the engine had said why it stopped.
        let line = "data: {\"error\":\"it broke\"}\n\n";
        let got = reply_from_a_closing_engine(format!("{PART}{STOPPED}{line}"), 0).await;
        assert_unfinished("a string", &got, &format!("{said} It said: it broke."));
    }

    #[tokio::test]
    async fn a_reply_the_engine_ended_is_finished() {
        let last = "data: {\"choices\":[{\"delta\":{\"content\":\" three\"},\"finish_reason\":\"stop\"}]}";
        let cases = [
            ("finish_reason without [DONE]", format!("{PART}{STOPPED}"), 0, "one two"),
            ("[DONE] without finish_reason", format!("{PART}data: [DONE]\n\n"), 0, "one two"),
            ("[DONE] with no line break", format!("{PART}data: [DONE]"), 0, "one two"),
            ("last piece with no line break", format!("{PART}{last}"), 0, "one two three"),
            ("connection lost after the end", format!("{PART}{STOPPED}"), 100, "one two"),
        ];
        for (name, body, missing, text) in cases {
            let got = reply_from_a_closing_engine(body, missing).await;
            assert_eq!(count(&got.events, "done"), 1, "{name}: {:?}", got.events);
            assert_eq!(deltas(&got.events), text, "{name}");
            assert_eq!(got.saved[0]["text"], text, "{name}");
            assert!(got.saved[0].get("stopped_early").is_none(), "{name}: {}", got.saved[0]);
            assert_eq!((got.usage_rows, got.ledger.as_str()), (1, "settled"), "{name}");
        }
    }

    #[tokio::test]
    async fn an_empty_finish_reason_does_not_end_a_reply() {
        let piece = "data: {\"choices\":[{\"delta\":{\"content\":\"one two\"},\"finish_reason\":\"\"}]}\n\n";
        let got = reply_from_a_closing_engine(piece.into(), 0).await;
        assert_unfinished("an empty reason", &got, EARLY);
    }

    /// The engine's word ends the reply, also when it leaves the connection
    /// open, and the silence after it is not measured.
    #[tokio::test]
    async fn a_reply_the_engine_ended_and_left_open_is_finished() {
        use crate::providers::net::{SHORT_WAITS, TEST_WAITS};
        TEST_WAITS.set(Some(SHORT_WAITS));
        let got = reply_from_an_engine(format!("{PART}{STOPPED}"), 100, true).await;
        assert_eq!(count(&got.events, "done"), 1, "{:?}", got.events);
        assert_eq!(got.saved[0]["text"], "one two");
        assert!(got.saved[0].get("stopped_early").is_none(), "{}", got.saved[0]);
        assert_eq!((got.usage_rows, got.ledger.as_str()), (1, "settled"));
        // Two tokens by TOOL's count. With the wait counted they would take
        // at least as long as it, and this figure would be lower.
        let speed = got.saved[0]["metrics"]["tok_per_sec"].as_f64().unwrap();
        assert!(speed > 2.0 / SHORT_WAITS.silent_local.as_secs_f64(), "{speed}");
    }

    /// A refusal is still a refusal when the stream then breaks off.
    #[tokio::test]
    async fn a_refusal_wins_over_a_broken_stream() {
        let refusal = "data: {\"choices\":[{\"delta\":{\"refusal\":\"no\"}}]}\n\n";
        for after in ["", "data: {\"error\":\"it broke\"}\n\n"] {
            let got = reply_from_a_closing_engine(format!("{PART}{refusal}{after}"), 0).await;
            let error = got.events.iter().find(|e| e.event == "error").unwrap();
            assert!(error.data["declined"].is_object(), "{after:?}: {}", error.data);
            assert!(got.saved.is_empty(), "{after:?}: {:?}", got.saved);
            assert_eq!((got.usage_rows, got.ledger.as_str()), (1, "settled"), "{after:?}");
        }
    }

    #[tokio::test]
    async fn registry_keeps_local_only_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let db = state.db.clone();
        let app = build_router(state);
        let sid = new_ollama_session(&app).await;

        let (code, v) = send(
            &app,
            authed_json(
                "POST",
                &format!("/api/sessions/{}/messages/stream", sid),
                serde_json::json!({
                    "text": "secret plans",
                    "provider": "gemini",
                    "model_id": "gemini-3.5-flash-lite",
                    "privacy_class": "api_ok"
                }),
            ),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{}", v);
        assert!(v["error"].as_str().unwrap().contains("Local Only"), "{}", v);
        assert_eq!(v["privacy_refused"], serde_json::json!({ "class": "local_only", "destination": "internet" }));

        // Nothing was stored and no run was started.
        assert!(db.list_events_since(&sid, 0).unwrap().is_empty());
        let st = run_status(&app, &sid).await;
        assert!(st["run"].is_null(), "{}", st);
        // Re-attaching finds no error and no reply.
        let mut body = app
            .clone()
            .oneshot(authed_get(&format!("/api/sessions/{}/attach", sid)))
            .await
            .unwrap()
            .into_body();
        let evs = read_sse_to_end(&mut body).await;
        assert_eq!(count(&evs, "error"), 0, "{:?}", evs);
        assert_eq!(deltas(&evs), "");
        assert!(assistant_texts(&db, &sid).is_empty());
    }
}
