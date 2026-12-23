//! A model behind a loopback address has to run on this computer.
//!
//! An Ollama engine can forward a model to another company's computer, and
//! has routes that reach outside. `check` looks at each loopback request
//! before the key is read:
//! - under Local Only, an Ollama gets only the routes that stay here;
//! - a model the request names is asked about (`model_origin::check`), for
//!   an Ollama on any path and for any server on an engine's route.
//!
//! Paths are judged in normal form (lower case, repeated and trailing
//! slashes ignored). What is sent stays as written. The questions carry no
//! key and no text of the request except a model's name.

use crate::providers::{endpoint_http_client, model_origin};
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;
use std::time::Duration;

pub const LOCAL_ONLY_REFUSAL: &str = "Local Only is on for this chat, and this request could leave your computer.";
/// More different names than this in one body are not asked about.
const MAX_NAMES: usize = 4;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_PROBE_BYTES: usize = 64 * 1024;

/// Ollama's routes that can go out, by the segment after `api` (its API
/// docs and `server/routes.go`).
const GOES_OUT: &[&str] = &[
    "pull", "push", "create", "blobs", "me", "signin", "signout", "balance", "usage", "user", "web_search",
    "web_fetch", "experimental", "codex",
];

pub struct Request<'a> {
    /// `scheme://host:port`, a literal loopback address.
    pub origin: &'a str,
    pub path: &'a str,
    pub method: &'a str,
    pub body: Option<&'a str>,
    pub content_type: Option<&'a str>,
    pub local_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Server {
    Ollama,
    Other,
    CannotTell,
}

/// The path split where the API starts (the last `api` or `v1`): what is
/// mounted before it, and the segments from there on, in lower case. Without
/// either, both are empty and the engine is asked at the root. Ollama's Codex
/// route forwards everything under it, so it is taken from its own start.
fn split(path: &str) -> (String, Vec<String>) {
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let codex = parts.windows(2).position(|p| p[0].eq_ignore_ascii_case("api") && p[1].eq_ignore_ascii_case("codex"));
    let last = parts.iter().rposition(|s| s.eq_ignore_ascii_case("api") || s.eq_ignore_ascii_case("v1"));
    let Some(start) = codex.or(last) else {
        return (String::new(), Vec::new());
    };
    let prefix = parts[..start].iter().map(|s| format!("/{s}")).collect();
    (prefix, parts[start..].iter().map(|s| s.to_ascii_lowercase()).collect())
}

/// A model route, or another route Ollama is known to have.
fn engine_route(route: &[&str]) -> bool {
    match route {
        ["v1", ..] => true,
        ["api", "user", rest @ ..] => rest.first() == Some(&"keys"),
        ["api", name, ..] => {
            takes_a_model(route) || GOES_OUT.contains(name) || matches!(*name, "show" | "tags" | "ps" | "version" | "copy" | "delete")
        }
        _ => false,
    }
}

fn stays_here(route: &[&str]) -> bool {
    matches!(
        route,
        ["api", "chat" | "generate" | "embed" | "embeddings" | "tags" | "ps" | "show" | "version"]
            | ["v1", "chat", "completions"]
            | ["v1", "completions" | "embeddings" | "models"]
            | ["v1", "models", _]
    )
}

/// Routes whose body has to be a readable JSON object.
fn takes_a_model(route: &[&str]) -> bool {
    matches!(
        route,
        ["api", "chat" | "generate" | "embed" | "embeddings"]
            | ["v1", "chat", "completions"]
            | ["v1", "completions" | "embeddings" | "responses" | "messages"]
    )
}

/// The values of every top-level `model` and `name` key, duplicates
/// included, whatever their case. `Err` when the text is not one object.
fn named_values(body: &str) -> Result<Vec<Value>, serde_json::Error> {
    struct Names;
    impl<'de> Visitor<'de> for Names {
        type Value = Vec<Value>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a JSON object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(key) = map.next_key::<String>()? {
                if key.eq_ignore_ascii_case("model") || key.eq_ignore_ascii_case("name") {
                    out.push(map.next_value::<Value>()?);
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(out)
        }
    }
    let mut de = serde_json::Deserializer::from_str(body);
    let names = (&mut de).deserialize_map(Names)?;
    de.end()?;
    Ok(names)
}

/// Ask the server whether it is Ollama.
async fn probe(base: &str) -> Server {
    let Ok(client) = endpoint_http_client(PROBE_TIMEOUT) else {
        return Server::CannotTell;
    };
    let Ok(mut resp) = client.get(format!("{base}/api/version")).send().await else {
        return Server::CannotTell;
    };
    match resp.status().as_u16() {
        200 => {}
        404 | 405 | 501 => return Server::Other,
        _ => return Server::CannotTell,
    }
    let mut body = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) if body.len() + chunk.len() <= MAX_PROBE_BYTES => body.extend_from_slice(&chunk),
            Ok(None) => break,
            _ => return Server::CannotTell,
        }
    }
    match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v["version"].is_string() => Server::Ollama,
        _ => Server::Other,
    }
}

/// `Err` holds the refusal, a fixed text that quotes nothing of the request.
pub async fn check(req: &Request<'_>) -> Result<(), String> {
    let unchecked = || model_origin::UNCHECKED.to_string();
    let (prefix, route) = split(req.path);
    let route: Vec<&str> = route.iter().map(String::as_str).collect();
    let base = format!("{}{}", req.origin, prefix);
    let engine = engine_route(&route);
    // Routes that only an engine route can be refused for when the server
    // can't be told: the model routes and the ones that can go out.
    let can_go_out = match route.as_slice() {
        ["v1", ..] => true,
        ["api", name, ..] => takes_a_model(&route) || (engine && GOES_OUT.contains(name)),
        _ => false,
    };

    // The server's answer to "are you Ollama?", asked once when needed.
    let mut server = None;
    // A GET or HEAD without a body, away from `/api`, gives an engine
    // nothing to send on, so no question is needed.
    let reads_only = matches!(req.method, "GET" | "HEAD") && req.body.is_none() && route.first() != Some(&"api");
    if req.local_only && !reads_only {
        let answer = probe(&base).await;
        match answer {
            Server::Ollama if !stays_here(&route) => return Err(LOCAL_ONLY_REFUSAL.into()),
            Server::CannotTell if can_go_out => return Err(unchecked()),
            _ => {}
        }
        server = Some(answer);
    }

    let body = req.body.unwrap_or("");
    let text = body.trim_start_matches(|c: char| c == '\u{feff}' || c.is_whitespace());
    if text.is_empty() {
        return Ok(());
    }
    let names = match named_values(body) {
        Ok(names) => names,
        Err(_) => {
            let meant_as_json = text.starts_with(['{', '[']) || req.content_type == Some("application/json");
            if takes_a_model(&route) || (engine && meant_as_json) {
                return Err(unchecked());
            }
            return Ok(());
        }
    };
    if names.is_empty() {
        return Ok(());
    }
    // The model is checked for an Ollama on any path, and for any server on
    // an engine's route. Other services use `name` for their own things.
    let server = match server {
        Some(answer) => answer,
        None => probe(&base).await,
    };
    match server {
        Server::Ollama => {}
        Server::CannotTell if engine => return Err(unchecked()),
        Server::Other if engine => {}
        _ => return Ok(()),
    }
    let mut models: Vec<&str> = Vec::new();
    for value in &names {
        let Some(model) = value.as_str() else {
            return Err(unchecked());
        };
        if !models.contains(&model) {
            models.push(model);
        }
    }
    if models.len() > MAX_NAMES {
        return Err(unchecked());
    }
    // "ollama" requires a readable answer about the model; under the other
    // label a server that doesn't know the question is used as it is.
    let provider = if req.local_only && server == Server::Ollama { "ollama" } else { "openai_compat" };
    for model in models {
        model_origin::check(provider, &base, model).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
