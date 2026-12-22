//! The smallest host the toolkit's state machine needs: an in-memory
//! conversation, one tool, inference and the toolkit's compaction step.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use futures::FutureExt;
use oi_kit_agent::compaction::{CompactionEffect, CompactionMode, CompactionOperation};
use oi_kit_agent::events::AgentEvent;
use oi_kit_agent::inference::{InferenceEffect, InferenceRunner};
use oi_kit_agent::machine::{EffectHandler, MachineSession, SessionLoader, StateMachine, Step};
use oi_kit_agent::operation::{ConversationEffect, Emitter, MachineEffect, Operation};
use oi_kit_agent::tool::{ToolOperation, ToolProvider};
use oi_kit_context_management::{ProviderModel, TokenEstimator};
use oi_kit_provider_types::base::Provider;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_providers::api_client::{ApiClient, AuthMethod};
use oi_kit_providers::openai_compatible::OpenAiCompatibleProvider;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ErrorData, Tool};

pub fn client(base: &str) -> Result<ApiClient> {
    ApiClient::new_with_tls(format!("{base}/v1/"), AuthMethod::NoAuth, None)
}

pub fn provider(client: ApiClient) -> Arc<dyn Provider> {
    Arc::new(
        OpenAiCompatibleProvider::new("spike".into(), client, String::new())
            .with_supports_streaming(false),
    )
}

pub fn model() -> ModelConfig {
    ModelConfig::new("spike-model")
}

/// One token per four bytes. An estimate, only used to cross the threshold.
pub struct Quarter;

#[async_trait::async_trait]
impl TokenEstimator for Quarter {
    async fn count_chat_tokens(&self, system: &str, messages: &[Message]) -> usize {
        let text: usize = messages
            .iter()
            .filter(|m| m.is_agent_visible())
            .map(|m| serde_json::to_string(m).map(|s| s.len()).unwrap_or(0))
            .sum();
        (system.len() + text) / 4
    }
    async fn count_text_tokens(&self, text: &str) -> usize {
        text.len() / 4
    }
}

#[derive(Clone)]
pub struct Session(pub Conversation);

impl MachineSession for Session {
    fn id(&self) -> &str {
        "spike"
    }
    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.0)
    }
}

pub struct Store(pub Mutex<Session>);

impl Store {
    pub fn new(messages: Vec<Message>) -> Store {
        Store(Mutex::new(Session(Conversation::new_unvalidated(messages))))
    }

    pub fn messages(&self) -> Vec<Message> {
        self.0.lock().unwrap().0.messages().clone()
    }
}

#[async_trait::async_trait]
impl SessionLoader<Session> for Store {
    async fn load(&self, _id: &str) -> Result<Session> {
        Ok(self.0.lock().unwrap().clone())
    }
}

#[async_trait::async_trait]
impl EffectHandler<Session, Effect> for Store {
    async fn apply_effects(
        &self,
        _session: &Session,
        effects: &mut [Effect],
        _emit: &Emitter,
    ) -> Result<()> {
        let mut session = self.0.lock().unwrap();
        for effect in effects {
            let Effect::Change(effect) = effect else {
                continue;
            };
            match effect {
                ConversationEffect::AppendMessage(m) => session.0.push(m.clone()),
                ConversationEffect::ReplaceConversation(c) => session.0 = c.clone(),
                ConversationEffect::SetMessageVisibility {
                    message_id,
                    user_visible,
                    agent_visible,
                } => {
                    for m in session.0.messages_mut() {
                        if m.id.as_deref() == Some(message_id.as_str()) {
                            m.metadata.user_visible = *user_visible;
                            m.metadata.agent_visible = *agent_visible;
                        }
                    }
                }
                ConversationEffect::SetMessageOperationNote {
                    message_id,
                    operation,
                    key,
                    value,
                } => {
                    for m in session.0.messages_mut() {
                        if m.id.as_deref() == Some(message_id.as_str()) {
                            m.metadata.set_operation_note(operation, key, value.clone());
                        }
                    }
                }
                ConversationEffect::PatchToolRequestMeta { .. } => {}
            }
        }
        Ok(())
    }
}

/// Run one turn until the machine yields.
pub async fn turn(
    store: &Store,
    provider: Arc<dyn Provider>,
    system: &str,
    tools: Vec<Step<'_, Session, Effect>>,
    compaction: Option<(CompactionMode, usize)>,
) -> Result<()> {
    let mut steps = Vec::new();
    if let Some((mode, context_limit)) = compaction {
        let summarizer = Arc::new(ProviderModel::new(provider.clone(), model()));
        steps.push(Step::Operation(Arc::new(
            CompactionOperation::new(summarizer, Arc::new(Quarter), context_limit, 0.5)
                .with_mode(mode),
        )));
    }
    steps.extend(tools);
    steps.push(Step::Operation(Arc::new(SystemPrompt(system.into()))));
    steps.push(Step::Inference(Arc::new(InferenceRunner::new(
        provider,
        model(),
    ))));
    let machine = StateMachine::new(steps, Default::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
    let emit = Emitter::new(tx, Default::default());
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    tokio::time::timeout(
        std::time::Duration::from_secs(60),
        machine.run(store, "spike", &emit).boxed(),
    )
    .await??;
    drop(emit);
    drain.abort();
    Ok(())
}

/// Supplies the host's system prompt to the inference step.
struct SystemPrompt(String);

#[async_trait::async_trait]
impl Operation<Session, Effect> for SystemPrompt {
    fn name(&self) -> &'static str {
        "spike-system"
    }
    async fn prompt_parts(
        &self,
        _session: &Session,
        _conversation: &Conversation,
    ) -> Result<Vec<(String, String)>> {
        Ok(vec![("spike".into(), self.0.clone())])
    }
}

/// One tool that always answers with the same text.
pub struct Clock(pub String);

#[async_trait::async_trait]
impl ToolProvider<Session> for Clock {
    async fn tools(&self, _session: &Session) -> Result<Vec<Tool>> {
        let schema = serde_json::json!({"type": "object", "properties": {}});
        Ok(vec![Tool::new(
            "get_time",
            "Current time.",
            Arc::new(schema.as_object().cloned().unwrap_or_default()),
        )])
    }
    async fn call(
        &self,
        _session: &Session,
        _request_id: &str,
        _call: CallToolRequestParams,
        _emit: &Emitter,
    ) -> Result<CallToolResult, ErrorData> {
        Ok(CallToolResult::success(vec![ContentBlock::text(
            self.0.clone(),
        )]))
    }
}

pub fn clock_step(output: &str) -> Step<'static, Session, Effect> {
    Step::Operation(Arc::new(
        ToolOperation::<Session>::new().with_provider(Arc::new(Clock(output.into()))),
    ))
}

/// The host's effect type: the toolkit's conversation changes, plus usage,
/// which this spike drops.
#[allow(clippy::large_enum_variant)]
pub enum Effect {
    Change(ConversationEffect),
    Usage,
}

impl From<ConversationEffect> for Effect {
    fn from(effect: ConversationEffect) -> Self {
        Effect::Change(effect)
    }
}

impl From<Message> for Effect {
    fn from(message: Message) -> Self {
        Effect::Change(message.into())
    }
}

impl MachineEffect for Effect {
    fn ensure_message_ids(&mut self) {
        if let Effect::Change(effect) = self {
            effect.ensure_message_ids();
        }
    }
}

impl InferenceEffect for Effect {
    fn record_usage(_usage: ProviderUsage) -> Self {
        Effect::Usage
    }
}

impl CompactionEffect for Effect {}
