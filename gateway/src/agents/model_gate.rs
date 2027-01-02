//! What answers the model calls of one run of an outside agent program (#31).
//!
//! The provider, the model, the address and the identity are fixed when the
//! gate is made: nothing in a [`Call`] can name them. Every call goes through
//! the checks a chat request goes through, made by the same functions, and
//! one that is refused is not sent. A call dropped half-way leaves its
//! reservation counted, as every dropped call does.
//!
//! No error text of an engine or a provider goes back to the program.
#![cfg_attr(not(test), allow(dead_code))] // Only tests call this until the run manager exists.

use crate::agents::channel::{self, Call, Cause, Gate, Limits, Refusal, Reply, Role, Usage};
use crate::api::AppState;
use crate::db::{UsageCacheFields, UsageRecord};
use crate::principal::{chain_state, ChainState};
use crate::providers::tool_calls::{self, CallState, Extra, ToolContext, ToolDef};
use crate::providers::{
    ChatMessage, Declined, GenerationMetrics, GenerationRequest, GenerationResponse,
};
use crate::spend::{Ask, Run, RunLimits, SpendError};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

const REVOKED: &str = "This run's permission was taken back, so nothing was sent.";
const EXPIRED: &str = "This run's permission has expired, so nothing was sent.";
const UNCHECKED: &str = "TOOL could not check this run's permission, so nothing was sent.";
const NOT_TICKED: &str = "This model costs money and it was not ticked for this run.";
const PAID_OFF: &str = "Paid models are turned off in the model picker, so nothing was sent.";
const NO_KEY: &str = "This provider has no API key. Add one in Settings → Providers.";
const NO_ROOM: &str = "This call does not fit in what is left of the run's tokens.";
const NO_LEDGER: &str = "TOOL could not read its spending records, so nothing was sent.";
const HELD: &str = "A check stopped this call before it was sent.";
const UNREACHABLE: &str = "The model engine could not be reached, so nothing was sent.";
const DECLINED: &str = "The model's provider declined this request.";
const ENGINE: &str = "The model engine did not give a usable answer.";
/// The least a provider is asked for as the longest reply.
const LEAST_REPLY: i64 = 512;

/// Where every call of the run goes.
pub struct Pinned {
    pub provider: String,
    pub model_id: String,
    /// `None`: the provider's own address.
    pub endpoint: Option<String>,
    /// The privacy level of the work the run is for.
    pub privacy_class: String,
}

/// Who the run is, as the gateway knows it.
pub struct Identity {
    /// The agent principal made for the run.
    pub principal_id: String,
    /// `Principal::label`, for the spending records.
    pub label: String,
    pub session_id: String,
}

#[derive(Default)]
struct Cost {
    usd: f64,
    /// Paid calls whose cost is not known.
    unknown: u32,
}

pub struct ModelGate {
    state: AppState,
    identity: Identity,
    pinned: Pinned,
    /// One spending run for the whole agent run.
    run: Run,
    paid_for_run: Arc<AtomicBool>,
    cost: Mutex<Cost>,
}

impl ModelGate {
    /// `max_usd` and the run's calls can only lower the owner's own limits.
    /// `paid_for_run` is the owner's tick for this run, read at every call.
    pub fn new(
        state: AppState,
        identity: Identity,
        pinned: Pinned,
        limits: &Limits,
        max_usd: f64,
        paid_for_run: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let owners = RunLimits::from_env().map_err(|e| e.to_string())?;
        let run = Run::start(&identity.label, owners.lowered(Some(max_usd), Some(limits.calls())));
        Ok(ModelGate { state, identity, pinned, run, paid_for_run, cost: Mutex::default() })
    }

    /// What the run has cost. `None`: a paid call's cost is not known.
    pub fn cost_usd(&self) -> Option<f64> {
        let cost = self.cost.lock().unwrap();
        (cost.unknown == 0).then_some(cost.usd)
    }

    fn request(&self, call: Call) -> Result<(GenerationRequest, ToolContext), Refusal> {
        let mut context = ToolContext::default();
        for tool in call.tools {
            let parameters = serde_json::from_str(&tool.parameters)
                .map_err(|_| policy("The parameters of a tool are not JSON."))?;
            let (name, description) = (tool.name, tool.description);
            context.tools.push(ToolDef { name, description, parameters });
        }
        let mut messages = Vec::new();
        for (i, message) in call.messages.into_iter().enumerate() {
            // A message with both is not one a provider takes.
            if !message.tool_calls.is_empty() && message.tool_call_id.is_some() {
                return Err(policy("A message both makes tool calls and answers one."));
            }
            if let Some(call_id) = message.tool_call_id {
                context.extras.insert(i, Extra::ResultFor { call_id });
            } else if !message.tool_calls.is_empty() {
                let calls = message.tool_calls.into_iter().map(|c| tool_calls::ToolCall {
                    id: c.id,
                    name: c.name,
                    arguments: c.arguments,
                    state: CallState::Good,
                });
                context.extras.insert(i, Extra::Calls(calls.collect()));
            }
            let role = match message.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            messages.push(ChatMessage { role: role.into(), content: message.content });
        }
        let request = GenerationRequest {
            provider: self.pinned.provider.clone(),
            model_id: self.pinned.model_id.clone(),
            endpoint: self.pinned.endpoint.clone(),
            privacy_class: self.pinned.privacy_class.clone(),
            explanation_level: "Standard".into(),
            messages,
            temperature: 0.4,
            max_tokens: call.max_tokens,
            context_limit: 128_000,
        };
        Ok((request, context))
    }

    /// Every check before money is reserved. `req` leaves with the privacy
    /// level and reply length it is to be sent with.
    fn check(
        &self,
        req: &mut GenerationRequest,
        tools: &ToolContext,
        tokens_left: u64,
    ) -> Result<(), Refusal> {
        let db = &self.state.db;
        match chain_state(db, std::slice::from_ref(&self.identity.principal_id)) {
            Ok(ChainState::Live) => {}
            Ok(ChainState::Revoked) => return Err(policy(REVOKED)),
            Ok(ChainState::Expired) => return Err(policy(EXPIRED)),
            Err(_) => return Err(policy(UNCHECKED)),
        }
        // Also refuses tools for a provider that takes none.
        tools.check(req).map_err(policy)?;
        let (session, model) = (&self.identity.session_id, self.pinned.model_id.as_str());
        crate::model_integrity::gate_chat_request(db, session, &[model]).map_err(policy)?;
        // Local Only, Airplane Mode and the level, as they are for this call.
        let (level, _) = crate::privacy::levels(db, &[&self.pinned.privacy_class]);
        req.privacy_class = level;
        if let Some(refusal) = crate::providers::privacy_refusal(req) {
            let own = crate::providers::privacy_refusal_at(
                &self.pinned.privacy_class,
                &req.provider,
                req.endpoint.as_deref(),
            );
            return Err(policy(crate::privacy::explain(db, refusal, own).to_string()));
        }
        // Read after the privacy check, and before the hidden-value check,
        // which knows a key once it has been read.
        if crate::providers::is_third_party_api(&req.provider)
            && self.state.vault.get_key(&req.provider).is_none()
        {
            return Err(policy(NO_KEY));
        }
        if !tools.is_empty() {
            tools.redacted().map_err(policy)?;
        }
        if crate::spend::is_paid(&req.provider, req.endpoint.as_deref()) {
            if !self.paid_for_run.load(SeqCst) {
                return Err(policy(NOT_TICKED));
            }
            if !crate::model_picker::allow_paid(&self.state) {
                return Err(policy(PAID_OFF));
            }
        }
        let room = i64::try_from(tokens_left).unwrap_or(i64::MAX) - input_bound(req, tools);
        if room < LEAST_REPLY {
            return Err(Refusal { cause: Cause::Limit, reason: NO_ROOM.into() });
        }
        req.max_tokens = req.max_tokens.min(u32::try_from(room).unwrap_or(u32::MAX));
        Ok(())
    }

    async fn answer(&self, call: Call) -> Result<Reply, Refusal> {
        let tokens_left = call.tokens_left;
        let (mut req, tools) = self.request(call)?;
        self.check(&mut req, &tools, tokens_left)?;
        let (db, vault) = (&self.state.db, &self.state.vault);
        let (warm, load_ms) = self.state.warm_pool.ensure_warm(&req.provider, &req.model_id);
        let permit = if tools.is_empty() {
            crate::spend::reserve(db, &self.run, &req)
        } else {
            crate::spend::reserve_with_tools(db, &self.run, &req, &tools)
        }
        .map_err(spend_refusal)?;
        let paid = permit.is_paid();
        // Unknown from here until it is settled, also if this call is dropped.
        if paid {
            self.cost.lock().unwrap().unknown += 1;
        }
        // The owner can stop the run, so a local answer may take longer.
        let sent = crate::providers::net::with_stop(async {
            if tools.is_empty() {
                let response =
                    crate::providers::generate_completion(&req, &permit, vault, warm, load_ms);
                response.await.map(|r| (r, Vec::new()))
            } else {
                let outcome = crate::providers::generate_completion_with_tools(
                    &req, &tools, &permit, vault, warm, load_ms,
                );
                outcome.await.map(|t| (t.outcome.response, t.calls))
            }
        })
        .await;
        let was_sent = permit.was_sent();
        match sent {
            Ok((mut response, calls)) => {
                let usd = permit.settle(&mut response.metrics);
                if paid {
                    self.count_cost(&response.metrics, usd);
                }
                self.record_usage(&usage_record(&self.identity.session_id, &response));
                Ok(reply(&req, &tools, response.text, calls, &response.metrics))
            }
            Err(e) => {
                let refusal = if let Some(declined) = e.downcast_ref::<Declined>() {
                    // Settled where it was declined.
                    if paid {
                        self.count_cost(&declined.metrics, declined.metrics.est_cost_usd);
                    }
                    self.record_usage(&declined.usage_record(&self.identity.session_id));
                    Refusal { cause: Cause::EngineFailed, reason: DECLINED.into() }
                } else if was_sent {
                    Refusal { cause: Cause::EngineFailed, reason: ENGINE.into() }
                } else {
                    // Nothing went out, so nothing was spent.
                    if paid {
                        self.cost.lock().unwrap().unknown -= 1;
                    }
                    if e.is::<crate::providers::model_origin::Unreachable>() {
                        Refusal { cause: Cause::EngineFailed, reason: UNREACHABLE.into() }
                    } else {
                        // A switch turned since the check names itself.
                        match e.downcast_ref::<crate::privacy::Refused>() {
                            Some(refused) => policy(refused.to_string()),
                            None => policy(HELD),
                        }
                    }
                };
                Err(refusal)
            }
        }
    }

    /// TOOL's usage figures. A reply is given also when this cannot be written.
    fn record_usage(&self, record: &UsageRecord) {
        if let Err(e) = self.state.db.record_usage(record) {
            tracing::warn!(cause = %e, "The usage of an outside agent's model call was not recorded.");
        }
    }

    /// A paid call's cost becomes known only with the provider's token counts.
    fn count_cost(&self, metrics: &GenerationMetrics, usd: f64) {
        if metrics.usage_reported && !metrics.cost_source.contains("unconfirmed") {
            let mut cost = self.cost.lock().unwrap();
            cost.unknown -= 1;
            cost.usd += usd;
        }
    }
}

impl Gate for ModelGate {
    async fn call(&self, call: Call) -> Result<Reply, Refusal> {
        self.answer(call).await
    }
}

/// The same row a chat request writes, with the provider's figures as they are.
fn usage_record(session_id: &str, response: &GenerationResponse) -> UsageRecord {
    let m = &response.metrics;
    UsageRecord {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: session_id.to_string(),
        provider: response.provider_used.clone(),
        model_id: response.model_used.clone(),
        residency: m.residency.clone(),
        input_tokens: m.input_tokens,
        output_tokens: m.output_tokens,
        cached_tokens: m.cached_tokens,
        ttft_ms: m.ttft_ms,
        cold_load_ms: m.cold_load_ms,
        tok_per_sec: m.tok_per_sec,
        cache_hit_rate: m.cache_hit_rate,
        context_used: m.context_used,
        context_limit: m.context_limit,
        est_cost_usd: m.est_cost_usd,
        cost_source: m.cost_source.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
        cache: UsageCacheFields::from_metrics(m),
    }
}

fn policy(reason: impl Into<String>) -> Refusal {
    Refusal { cause: Cause::Policy, reason: reason.into() }
}

fn spend_refusal(e: SpendError) -> Refusal {
    let cause = match e {
        SpendError::StepCap { .. }
        | SpendError::RunCap { .. }
        | SpendError::ProviderCap { .. }
        | SpendError::MonthCap { .. } => Cause::Limit,
        _ => Cause::Policy,
    };
    let reason = match e {
        // These carry the text of an error of the database.
        SpendError::Db(_) | SpendError::PricesUnreadable(_) => NO_LEDGER.into(),
        e => e.to_string(),
    };
    Refusal { cause, reason }
}

/// The most input tokens the request can be, as the spending gate counts them.
fn input_bound(req: &GenerationRequest, tools: &ToolContext) -> i64 {
    if tools.is_empty() {
        Ask::for_request(req).est_input_tokens
    } else {
        Ask::for_request_with_tools(req, tools).est_input_tokens
    }
}

/// Only calls that can be acted on are passed to the program. Without the
/// provider's counts, the tokens are estimates and say so.
fn reply(
    req: &GenerationRequest,
    tools: &ToolContext,
    mut text: String,
    calls: Vec<tool_calls::ToolCall>,
    metrics: &GenerationMetrics,
) -> Reply {
    let all = calls.len();
    let tool_calls: Vec<channel::ToolCall> = calls
        .into_iter()
        .filter(|c| c.state == CallState::Good)
        .map(|c| channel::ToolCall { id: c.id, name: c.name, arguments: c.arguments })
        .collect();
    let (mut input, mut output) = (metrics.input_tokens, metrics.output_tokens);
    if !metrics.usage_reported {
        let written = tool_calls.iter().map(|c| c.arguments.as_str()).collect::<String>();
        input = input.max(input_bound(req, tools));
        output = output.max(crate::providers::approx_tokens(&format!("{text}{written}")));
    }
    let left_out = all - tool_calls.len();
    if left_out > 0 {
        text.push_str(&format!("\n({left_out} tool calls could not be read and were left out.)"));
    }
    let usage = Usage {
        input_tokens: input.max(0) as u64,
        output_tokens: output.max(0) as u64,
        estimated: !metrics.usage_reported,
    };
    Reply { text, tool_calls, usage }
}

#[cfg(test)]
mod tests;
