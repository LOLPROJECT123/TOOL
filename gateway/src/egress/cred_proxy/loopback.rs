//! A model behind a loopback address has to run on this computer.
//!
//! An Ollama engine can forward a model to another company's computer, and
//! has routes that reach outside. `check` looks at each loopback request
//! before the key is read:
//! - an Ollama gets only the routes listed here, and at a privacy level that
//!   does not allow the internet only those that stay on this computer;
//! - a model named in the body or in the path is asked about
//!   (`model_origin::check`), for an Ollama on any route and for any server on
//!   an engine's route.
//!
//! Paths are judged in normal form (lower case, repeated and trailing
//! slashes ignored); a model's name keeps its case. What is sent stays as
//! written. The questions carry no key and no text of the request except a
//! model's name.

use crate::providers::{endpoint_http_client, model_origin};
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;
use std::time::Duration;

/// Said of another host for a call that has to stay on this computer.
pub fn host_refusal(cause: crate::privacy::Cause, owner: bool) -> String {
    said(cause, "only loopback hosts can be called", owner)
}

/// Said of a route on this computer that could leave it.
pub fn route_refusal_for(cause: crate::privacy::Cause, owner: bool) -> String {
    said(cause, "this request was not sent: it could leave your computer", owner)
}

/// The same as the owner reads it.
#[cfg(test)]
pub fn route_refusal(cause: crate::privacy::Cause) -> String {
    route_refusal_for(cause, true)
}

fn said(cause: crate::privacy::Cause, so: &str, owner: bool) -> String {
    let say = if owner { crate::privacy::sentence } else { crate::privacy::ask_owner };
    say(cause, so, "send this")
}

pub const UNKNOWN_ROUTE_REFUSAL: &str = "TOOL doesn't know this Ollama route, so nothing was sent.";
/// More different names than this in one request are not asked about.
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
    /// Set when the request has to stay on this computer: what is said when
    /// it could not.
    pub keep_here: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Server {
    Ollama,
    Other,
    CannotTell,
    /// No answer at all.
    Silent,
}

/// Routes of an Ollama that stay on this computer.
fn stays_here(route: &[&str]) -> bool {
    matches!(
        route,
        ["api", "chat" | "generate" | "embed" | "embeddings" | "tags" | "ps" | "show" | "version"]
            | ["v1", "chat", "completions"]
            | ["v1", "completions" | "embeddings" | "models"]
            | ["v1", "models", _, ..]
    )
}

/// Routes an Ollama gets. Where the internet is allowed, also those that involve only
/// Ollama's own service or this computer. Everything else is refused,
/// including `/api/codex/...`, which Ollama forwards elsewhere. (A percent
/// spelling never gets here: the URL check refuses '%' in a path.)
fn listed(route: &[&str], keep_here: bool) -> bool {
    stays_here(route)
        || (!keep_here
            && matches!(
                route,
                ["api", "pull" | "push" | "create" | "copy" | "delete"]
                    | ["api", "blobs", _]
                    | ["v1", "responses" | "messages"]
            ))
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

/// Ask the server at `base` whether it is Ollama.
async fn probe(base: &str) -> Server {
    let Ok(client) = endpoint_http_client(PROBE_TIMEOUT) else {
        return Server::CannotTell;
    };
    let Ok(mut resp) = client.get(format!("{base}/api/version")).send().await else {
        return Server::Silent;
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
    let parts: Vec<&str> = req.path.split('/').filter(|s| !s.is_empty()).collect();
    let lower: Vec<String> = parts.iter().map(|s| s.to_ascii_lowercase()).collect();
    let lower: Vec<&str> = lower.iter().map(String::as_str).collect();
    // `/v1/models/<name>` carries a model's name in the path.
    let in_path = lower.windows(3).position(|w| w[0] == "v1" && w[1] == "models");
    let path_model = in_path.map(|at| parts[at + 2..].join("/"));
    let codex = lower.windows(2).position(|w| w == ["api", "codex"]);
    // Where the API starts, for a server mounted under a prefix: what comes
    // after `/api/codex` or a model's name is not part of the mount point.
    let start = codex
        .or(in_path)
        .or_else(|| lower.iter().rposition(|s| matches!(*s, "api" | "v1")))
        .unwrap_or(lower.len());
    let prefix: String = parts[..start].iter().map(|s| format!("/{s}")).collect();
    let route = &lower[start..];
    let codex = codex.is_some();
    let engine = engine_route(route) || path_model.is_some();

    let body = req.body.unwrap_or("");
    let text = body.trim_start_matches(|c: char| c == '\u{feff}' || c.is_whitespace());
    let json_like = text.starts_with(['{', '[']) || req.content_type == Some("application/json");
    // A body that should name a model and can't be read for one.
    let mut unreadable = false;
    let names = if text.is_empty() {
        Vec::new()
    } else {
        match named_values(body) {
            Ok(names) => names,
            Err(_) if takes_a_model(route) => return Err(unchecked()),
            Err(_) => {
                unreadable = engine && json_like;
                Vec::new()
            }
        }
    };
    let has_names = !names.is_empty() || path_model.is_some();

    // Asked before every request, and the answer isn't kept: a server can
    // change behind a port. At the root of the address first, then where a
    // mounted server would be, if the path shows where that is (the rest of
    // the path stays out of the question).
    let mut base = req.origin.to_string();
    let mut server = probe(&base).await;
    let mut known_route: &[&str] = &lower;
    if server != Server::Ollama && !prefix.is_empty() && !route.is_empty() {
        base.push_str(&prefix);
        if server != Server::Silent {
            let mounted = probe(&base).await;
            if mounted == Server::Ollama {
                known_route = route;
            }
            if mounted != Server::Other || server == Server::Other {
                server = mounted;
            }
        }
    }
    // A list is another service's own kind of body.
    let list = || serde_json::from_str::<Vec<IgnoredAny>>(text).is_ok();
    if unreadable && !(server == Server::Other && list()) {
        return Err(unchecked());
    }
    match server {
        Server::Ollama => {
            if !listed(known_route, req.keep_here.is_some()) {
                return Err(req.keep_here.unwrap_or(UNKNOWN_ROUTE_REFUSAL).into());
            }
        }
        Server::Other => {}
        Server::CannotTell | Server::Silent => {
            let can_go_out = match route {
                ["v1", ..] => true,
                ["api", name, ..] => takes_a_model(route) || (engine && GOES_OUT.contains(name)),
                _ => false,
            };
            // A read without a body or a model name, away from `/api`,
            // hands over nothing.
            let plain_read =
                matches!(req.method, "GET" | "HEAD") && text.is_empty() && !has_names && !lower.contains(&"api");
            if !plain_read && (codex || (req.keep_here.is_some() && can_go_out) || (has_names && engine)) {
                return Err(unchecked());
            }
        }
    }
    // Other services use `name` for their own things.
    if !(server == Server::Ollama || (server == Server::Other && engine)) {
        return Ok(());
    }

    let mut models: Vec<&str> = Vec::new();
    for value in &names {
        let Some(model) = value.as_str() else {
            return Err(unchecked());
        };
        models.push(model);
    }
    models.extend(path_model.as_deref());
    models.sort_unstable();
    models.dedup();
    if models.len() > MAX_NAMES {
        return Err(unchecked());
    }
    // "ollama" requires a readable answer about the model; under the other
    // label a server that doesn't know the question is used as it is.
    let provider = if req.keep_here.is_some() && server == Server::Ollama { "ollama" } else { "openai_compat" };
    for model in models {
        model_origin::check(provider, &base, model).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}
