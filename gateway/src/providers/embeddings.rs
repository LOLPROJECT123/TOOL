//! Embeddings from an engine on the owner's computer (#118). A request passes
//! the same gates as a chat request (`cleared_to_send`): the texts are its
//! messages, so they are checked and cleaned like any message.

// Nothing calls this yet outside tests: the route comes next.
#![cfg_attr(not(test), allow(dead_code))]

use super::*;

/// The refusal for any other provider.
pub(crate) const ONLY_LOCAL: &str = "TOOL makes embeddings only with an engine on your computer. Use `ollama`, `llamacpp`, `lmstudio` or `vllm`.";
const UNUSABLE: &str = "The engine's answer could not be used.";

/// Whether embeddings are asked of `provider`.
pub(crate) fn takes_embeddings(provider: &str) -> bool {
    matches!(provider, "ollama" | "llamacpp" | "lmstudio" | "vllm")
}

/// The engine's answer, checked.
pub(crate) struct Reply {
    /// One per text, in the order of the request.
    pub vectors: Vec<Vec<f64>>,
    /// Positions (from 0) of the texts that were sent with something hidden.
    pub redacted: Vec<usize>,
    pub elapsed_ms: f64,
    /// For the spend gate, the usage row and the trace. There is no text.
    pub response: GenerationResponse,
}

/// What `send` takes. Only `request` makes one, so that no caller chooses the
/// address.
pub(crate) struct EmbeddingRequest(GenerationRequest);

impl EmbeddingRequest {
    /// For the spend gate, which reserves for this request.
    pub(crate) fn for_spend(&self) -> &GenerationRequest {
        &self.0
    }
}

/// The request for `inputs`, to the engine's own address.
pub(crate) fn request(provider: &str, model_id: &str, privacy_class: String, inputs: Vec<String>) -> EmbeddingRequest {
    EmbeddingRequest(GenerationRequest {
        provider: provider.to_string(),
        model_id: model_id.to_string(),
        endpoint: engine_address(model_id),
        privacy_class,
        explanation_level: "Standard".to_string(),
        messages: inputs.into_iter().map(|content| ChatMessage { role: "user".to_string(), content }).collect(),
        temperature: 0.0,
        max_tokens: 0,
        context_limit: 0,
    })
}

/// `None`: the engine's default address.
#[cfg(not(test))]
fn engine_address(_model_id: &str) -> Option<String> {
    None
}

/// Tests use stand-in servers only: the one set for the model, else a port
/// where nothing listens.
#[cfg(test)]
fn engine_address(model_id: &str) -> Option<String> {
    let set = TEST_BASE_URLS.with_borrow(|m| m.get(model_id).cloned());
    Some(set.unwrap_or_else(|| format!("{NO_STAND_IN}/v1")))
}

/// Nothing is sent beside the messages.
struct OnlyTheTexts;

impl OwnSteps for OnlyTheTexts {
    fn before_gate(&mut self, _: &GenerationRequest) -> Result<()> {
        Ok(())
    }

    fn after_gate(&mut self, _: &GenerationRequest) -> Result<()> {
        Ok(())
    }

    fn added_tokens(&self, _: &GenerationRequest) -> u64 {
        0
    }
}

/// Send the texts of `req` to its engine, with the trace span of a model call
/// around it. The caller settles the permit.
pub(crate) async fn send(request: &EmbeddingRequest, permit: &crate::spend::Permit) -> Result<Reply> {
    let req = &request.0;
    crate::trace_log::call_started(req);
    let sent = send_untraced(req, permit).await;
    let unreachable = sent.as_ref().is_err_and(|e| e.is::<model_origin::Unreachable>());
    crate::trace_log::call_finished(sent.as_ref().ok().map(|r| &r.response), permit.was_sent(), unreachable, None);
    sent
}

async fn send_untraced(req: &GenerationRequest, permit: &crate::spend::Permit) -> Result<Reply> {
    if !takes_embeddings(&req.provider) {
        return Err(anyhow!(ONLY_LOCAL));
    }
    if req.messages.is_empty() {
        return Err(anyhow!("There is no text to embed."));
    }
    // `request` sets no other; asked again where the texts leave from.
    if req.endpoint != engine_address(&req.model_id) {
        return Err(anyhow!("Embeddings go to the engine's own address only, so nothing was sent."));
    }
    let history = replay::ReplayHistory::default();
    let cleared = cleared_to_send(req, permit, &history, &mut OnlyTheTexts).await?;
    // From here on the request as cleared, not the one that came in.
    let checked = cleared.request();
    let (Some(base), Some(route)) = (user_base(checked), cleared.route()) else {
        return Err(anyhow!("'{}' has no local engine address.", checked.provider));
    };
    let redacted = (req.messages.iter().zip(&checked.messages).enumerate())
        .filter(|(_, (asked, sent))| asked.content != sent.content)
        .map(|(position, _)| position)
        .collect();
    let input: Vec<&str> = checked.messages.iter().map(|m| m.content.as_str()).collect();
    let url = format!("{}/embeddings", base.trim_end_matches('/'));

    let start = Instant::now();
    let client = route.client(net::NO_TOTAL)?;
    let limit = net::answer_wait(destination(&checked.provider, Some(&base)).is_paid());
    let resp = hosted_auth(client.post(&url), &checked.provider, &url)
        .json(&serde_json::json!({ "model": checked.model_id, "input": input }))
        .timeout(limit)
        .send()
        .await
        .map_err(|e| net::explain(e, limit))?;
    net::refuse_redirect(&checked.provider, &resp, "")?;
    let status = resp.status();
    let json = net::read_json(&checked.provider, resp).await?;
    // The engine's own words are not passed on: they can quote the texts.
    if !status.is_success() {
        return Err(anyhow!(
            "Local engine {} returned {status}. This model or engine may not make embeddings.",
            endpoint_for_display(&base)
        ));
    }
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let vectors = vectors(&json, input.len()).ok_or_else(|| anyhow!(UNUSABLE))?;

    let counted = cache_usage::token_count(&json["usage"]["prompt_tokens"]);
    let mut metrics = GenerationMetrics {
        input_tokens: counted.unwrap_or_else(|| input.iter().map(|text| approx_tokens(text)).sum()),
        usage_reported: counted.is_some(),
        model_answered: reported_model(&json["model"]),
        cost_source: "estimated".into(),
        ..Default::default()
    };
    label_destination(checked, &mut metrics);
    Ok(Reply {
        vectors,
        redacted,
        elapsed_ms: elapsed_ms.round(),
        response: GenerationResponse {
            text: String::new(),
            metrics,
            model_used: checked.model_id.clone(),
            provider_used: checked.provider.clone(),
        },
    })
}

/// The vectors of an OpenAI-shaped answer, put in the order of the `count`
/// texts by their `index`. `None` unless there is exactly one for each text,
/// all of one length, of numbers that fit 32 bits.
fn vectors(json: &serde_json::Value, count: usize) -> Option<Vec<Vec<f64>>> {
    let data = json["data"].as_array().filter(|data| data.len() == count)?;
    let mut placed: Vec<Option<Vec<f64>>> = vec![None; count];
    let mut length = None;
    for item in data {
        let place = placed.get_mut(usize::try_from(item["index"].as_u64()?).ok()?)?;
        let numbers = item["embedding"].as_array().filter(|numbers| !numbers.is_empty())?;
        if place.is_some() || *length.get_or_insert(numbers.len()) != numbers.len() {
            return None;
        }
        let fits = |number: &serde_json::Value| number.as_f64().filter(|n| (*n as f32).is_finite());
        *place = Some(numbers.iter().map(fits).collect::<Option<_>>()?);
    }
    placed.into_iter().collect()
}

#[cfg(test)]
#[path = "embeddings_tests.rs"]
mod tests;
