//! Where does a model really run?
//!
//! Ollama can list models that run on another computer: the local daemon
//! forwards the prompt there. The address TOOL sends to is then this computer
//! while the model is not, so Local Only, the residency label and the cost
//! cannot be decided from the address. `check` asks the engine before
//! anything is sent, and refuses a forwarded model in every privacy class.
//!
//! Two signs are used:
//!   * the `/api/show` answer carries `remote_host` or `remote_model`
//!     (ollama `api/types.go`; this covers local copies and aliases);
//!   * the model NAME asks Ollama to forward it (`name:cloud`,
//!     `name:tag-cloud`). Ollama forwards such a name by itself, on the chat
//!     routes and on `/api/show`, so it is refused before any request.
//!     Rule as read in ollama v0.40.25: `internal/modelref/modelref.go`
//!     (`parseSourceSuffix`) and `server/cloud_proxy.go`.
//!
//! Nothing is cached: a model can be replaced under the same name.

use super::{
    default_local_endpoint, destination, is_local_engine, net, net::Route, parse_endpoint, Destination,
    GenerationRequest,
};
use anyhow::{anyhow, Result};
use serde_json::Value;

pub(crate) const FORWARDED: &str = "This Ollama model runs on another company's computer, not on yours. TOOL can't check its cost or keep it private, so nothing was sent. Choose a model that is downloaded to this computer.";
pub(crate) const UNCHECKED: &str = "TOOL could not check where this model runs, so nothing was sent.";
pub(crate) const NOT_FOUND: &str =
    "TOOL could not check where this model runs, so nothing was sent. Ollama did not find this model.";

/// Nothing answers at the engine's address. Nothing was sent, but this is a
/// failed call (the engine is not running), not a refusal of the model.
#[derive(Debug)]
pub struct Unreachable;

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The engine could not be reached, so nothing was sent.")
    }
}

impl std::error::Error for Unreachable {}

/// `/api/show` carries the license, template and tensor list of a model.
const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;

/// Does Ollama take this name as "run it in the cloud"? The text after the
/// last ':' decides: `cloud`, or a tag ending in `-cloud` (a '/' after the
/// colon means it was a registry port, not a tag).
pub(crate) fn is_forwarded_name(model_id: &str) -> bool {
    let name = model_id.trim();
    let Some((_, suffix)) = name.rsplit_once(':') else {
        return false;
    };
    let suffix = suffix.trim().to_lowercase();
    suffix == "cloud" || (!suffix.contains('/') && suffix.ends_with("-cloud"))
}

/// Does this `/api/show` answer, or `/api/tags` entry, say the model runs
/// elsewhere? A value that is present but not text counts as yes.
pub(crate) fn names_a_remote(answer: &Value) -> bool {
    ["remote_host", "remote_model"].iter().any(|key| match answer.get(*key) {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    })
}

/// `check` for a generation request, with the engine's default address when
/// the request names none, over the route the request itself will take.
pub async fn check_request_via(req: &GenerationRequest, route: &Route, go_on: Option<GoOn<'_>>) -> Result<()> {
    let base = req
        .endpoint
        .clone()
        .filter(|e| !e.trim().is_empty())
        .or_else(|| default_local_endpoint(&req.provider));
    match base {
        Some(base) => check_over(&req.provider, &base, &req.model_id, Some(route), go_on).await,
        // No address: nothing can be sent.
        None => Ok(()),
    }
}

/// One path segment with percent-escapes undone, repeatedly. `None` if it
/// still changes after a few rounds.
fn decoded(segment: &str) -> Option<Vec<u8>> {
    let mut bytes = segment.as_bytes().to_vec();
    for _ in 0..4 {
        let mut next = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            let hex = |at: usize| bytes.get(at).and_then(|b| (*b as char).to_digit(16));
            match (bytes[i], hex(i + 1), hex(i + 2)) {
                (b'%', Some(high), Some(low)) => {
                    next.push((high * 16 + low) as u8);
                    i += 3;
                }
                (byte, ..) => {
                    next.push(byte);
                    i += 1;
                }
            }
        }
        if next == bytes {
            return Some(bytes);
        }
        bytes = next;
    }
    None
}

/// Paths that aren't a plain model API can't be checked.
fn is_plain_path(path: &str) -> bool {
    let mut segments = Vec::new();
    for segment in path.split('/') {
        let Some(bytes) = decoded(segment) else {
            return false;
        };
        // A decoded '/' separates segments like a written one.
        for part in bytes.split(|b| *b == b'/') {
            if !matches!(part, b"" | b"." | b"..") {
                segments.push(part.to_ascii_lowercase());
            }
        }
    }
    !segments.windows(2).any(|pair| pair[0] == b"api" && pair[1] == b"codex")
}

/// Refuse `model_id` if the engine at `base_url` would not run it itself.
/// Applies to local engines and `openai_compat` on this computer or the local
/// network; an internet address is already treated as a third-party API.
///
/// `ollama` needs a readable answer. Other labels may name a server that is
/// not Ollama, which does not know `/api/show`; that server is used as is.
/// Only the model id is sent, never any prompt text.
pub async fn check(provider: &str, base_url: &str, model_id: &str) -> Result<()> {
    check_over(provider, base_url, model_id, None, None).await
}

/// May the engine still be asked? Put between the two questions of one check.
pub type GoOn<'a> = &'a (dyn Fn() -> Result<()> + Send + Sync);

async fn check_over(
    provider: &str,
    base_url: &str,
    model_id: &str,
    routed: Option<&Route>,
    go_on: Option<GoOn<'_>>,
) -> Result<()> {
    if !is_local_engine(provider) && provider != "openai_compat" {
        return Ok(());
    }
    // An address that cannot be read cannot be checked.
    let parsed = parse_endpoint(base_url).map_err(|_| anyhow!(UNCHECKED))?;
    if destination(provider, Some(base_url)) == Destination::Internet {
        return Ok(());
    }
    // Before any request, whatever the label.
    if !is_plain_path(parsed.path()) {
        return Err(anyhow!(UNCHECKED));
    }
    // A percent-encoded path could reach a route this check does not ask.
    if parsed.path().contains('%') {
        return Err(anyhow!(UNCHECKED));
    }
    let path = parsed.path().trim_end_matches('/');
    let root = path.strip_suffix("/v1").unwrap_or(path).trim_end_matches('/').to_string();
    let route = |name: &str| {
        let mut url = parsed.clone();
        url.set_path(&format!("{root}{name}"));
        url
    };
    let client = match routed {
        Some(routed) => routed.client(net::waits().model_check)?,
        None => net::route(base_url).await?.client(net::waits().model_check)?,
    };
    let ollama = provider == "ollama";
    // Is the server Ollama? `Ok` only when it clearly is not. A name Ollama
    // would forward needs a plainer "no": a refusal to answer (401, 403)
    // leaves it unknown.
    let not_ollama = |forwarded_name: bool| {
        let request = client.get(route("/api/version"));
        async move {
            match ask(request).await {
                Answer::Object(v) if v["version"].is_string() => Err(anyhow!(FORWARDED)),
                Answer::Status(401 | 403) if forwarded_name => Err(anyhow!(UNCHECKED)),
                Answer::Object(_) | Answer::Other | Answer::Status(401 | 404 | 405 | 501) => Ok(()),
                _ => Err(anyhow!(UNCHECKED)),
            }
        }
    };

    if is_forwarded_name(model_id) {
        return if ollama { Err(anyhow!(FORWARDED)) } else { not_ollama(true).await };
    }

    let show = ask(client.post(route("/api/show")).json(&serde_json::json!({ "model": model_id }))).await;
    match show {
        Answer::Unreachable => Err(Unreachable.into()),
        Answer::Object(v) if names_a_remote(&v) => Err(anyhow!(FORWARDED)),
        Answer::Object(_) => Ok(()),
        Answer::Status(404) if ollama => Err(anyhow!(NOT_FOUND)),
        _ if ollama => Err(anyhow!(UNCHECKED)),
        // The server does not know the route.
        Answer::Other | Answer::Status(401 | 404 | 405 | 501) => Ok(()),
        // A timeout, a server error: only a server that is not Ollama goes on.
        // An Ollama that could not answer about the model is not "forwarded".
        _ => {
            if let Some(go_on) = go_on {
                go_on()?;
            }
            not_ollama(false).await.map_err(|_| anyhow!(UNCHECKED))
        }
    }
}

enum Answer {
    /// 200 with a JSON object.
    Object(Value),
    /// 200 with anything else.
    Other,
    /// Any other HTTP status.
    Status(u16),
    /// No connection could be made.
    Unreachable,
    /// No complete answer: timed out, cut off or too large.
    None,
}

async fn ask(request: reqwest::RequestBuilder) -> Answer {
    let mut resp = match request.send().await {
        Ok(resp) => resp,
        Err(e) if e.is_connect() => return Answer::Unreachable,
        Err(_) => return Answer::None,
    };
    let status = resp.status().as_u16();
    if status != 200 {
        return Answer::Status(status);
    }
    let mut body = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) if body.len() + chunk.len() <= MAX_ANSWER_BYTES => body.extend_from_slice(&chunk),
            Ok(None) => break,
            _ => return Answer::None,
        }
    }
    match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => Answer::Object(v),
        _ => Answer::Other,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    //! Mock engines on loopback only.
    use super::*;
    use crate::providers::keychain::MemoryFallbackKeychain;
    use crate::providers::{generate_completion, start_local_stream, ChatMessage, LocalStreamStart, SecretVault};
    use crate::spend::Permit;
    use std::sync::{Arc, Mutex};
    use std::task::Poll;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const PROMPT: &str = "PRIVATE-PROMPT-TEXT";
    const REMOTE: &str = r#"{"remote_model":"m","remote_host":"https://cloud.invalid"}"#;
    const CHAT: &str = r#"{"choices":[{"message":{"content":"hi"}}]}"#;

    /// The most connections of one mock engine that are held while they have
    /// sent nothing; past it the oldest is closed.
    const MAX_WAITING: usize = 32;

    type Accepted = (tokio::net::TcpStream, std::net::SocketAddr);

    thread_local! {
        /// Accepted connections that have sent nothing yet, by listener. A test
        /// runs on a thread of its own, so they close when it ends.
        static WAITING: std::cell::RefCell<std::collections::HashMap<std::net::SocketAddr, Vec<Accepted>>> = Default::default();
    }

    /// `accept` for other tests' mock engines: the "where does this model run"
    /// request is answered with "a downloaded model" and not handed on, so
    /// those mocks see only the requests they are about. `/api/show` is not
    /// counted either: "0 hits" on such a mock means "no chat request".
    /// Connections are handed on in the order in which they first send, so one
    /// that says nothing holds up no other. A client that waits for each
    /// answer before its next request is answered in the order it asked.
    pub(crate) async fn accept_chat(listener: &tokio::net::TcpListener) -> std::io::Result<Accepted> {
        const SHOW: &[u8] = b"POST /api/show ";
        // What is waiting is kept by thread.
        assert_eq!(tokio::runtime::Handle::current().runtime_flavor(), tokio::runtime::RuntimeFlavor::CurrentThread);
        let at = listener.local_addr()?;
        std::future::poll_fn(|cx| {
            WAITING.with(|waiting| {
                let mut waiting = waiting.borrow_mut();
                let waiting = waiting.entry(at).or_default();
                while let Poll::Ready(accepted) = listener.poll_accept(cx)? {
                    waiting.push(accepted);
                    if waiting.len() > MAX_WAITING {
                        waiting.remove(0);
                    }
                }
                let mut i = 0;
                while i < waiting.len() {
                    let mut head = [0u8; SHOW.len()];
                    let mut peeked = tokio::io::ReadBuf::new(&mut head);
                    match waiting[i].0.poll_peek(cx, &mut peeked) {
                        Poll::Pending => i += 1,
                        // Broken: nothing to hand on.
                        Poll::Ready(Err(_)) => drop(waiting.remove(i)),
                        Poll::Ready(Ok(n)) if n > 0 && n < SHOW.len() && SHOW.starts_with(peeked.filled()) => {
                            cx.waker().wake_by_ref();
                            i += 1;
                        }
                        Poll::Ready(Ok(_)) if peeked.filled() == SHOW => {
                            let (mut sock, _) = waiting.remove(i);
                            tokio::spawn(async move {
                                read_request(&mut sock).await;
                                let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await;
                            });
                        }
                        Poll::Ready(Ok(_)) => return Poll::Ready(Ok(waiting.remove(i))),
                    }
                }
                Poll::Pending
            })
        })
        .await
    }

    #[tokio::test]
    async fn a_silent_connection_holds_up_no_other_at_a_stand_in() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = accept_chat(&listener).await {
                read_request(&mut sock).await;
                let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi").await;
            }
        });
        let _silent = tokio::net::TcpStream::connect(at).await.unwrap();
        for (request, body) in [("POST /api/show HTTP/1.1\r\n\r\n", "{}"), ("GET /other HTTP/1.1\r\n\r\n", "hi")] {
            let answer = tokio::time::timeout(Duration::from_secs(5), async {
                let mut sock = tokio::net::TcpStream::connect(at).await.unwrap();
                sock.write_all(request.as_bytes()).await.unwrap();
                let mut answer = String::new();
                sock.read_to_string(&mut answer).await.unwrap();
                answer
            });
            assert!(answer.await.expect(request).ends_with(body), "{request}");
        }
    }
    /// (request line without the HTTP version, body), once the body is complete.
    async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<(String, String)> {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = sock.read(&mut buf).await.unwrap_or(0);
            raw.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&raw).to_string();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(str::to_string))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if n == 0 || body.len() >= length {
                    let route = head.lines().next().unwrap_or("").trim_end_matches(" HTTP/1.1").to_string();
                    return Some((route, body.to_string()));
                }
            }
            if n == 0 {
                return None;
            }
        }
    }

    pub(crate) enum Reply {
        Answer(u16, String),
        /// A 307 to this address.
        Redirect(String),
        /// Never answer (the client times out).
        Silent,
    }
    impl Reply {
        pub(crate) fn json(status: u16, body: &str) -> Reply {
            Reply::Answer(status, body.to_string())
        }
    }

    pub(crate) struct Engine {
        base: String,
        seen: Arc<Mutex<Vec<(String, String)>>>,
    }
    impl Engine {
        pub(crate) fn v1(&self) -> String {
            format!("{}/v1", self.base)
        }
        /// (request line without the HTTP version, body) of every request.
        pub(crate) fn requests(&self) -> Vec<(String, String)> {
            self.seen.lock().unwrap().clone()
        }
        pub(crate) fn chats(&self) -> usize {
            self.requests().iter().filter(|(r, _)| r.ends_with("/chat/completions")).count()
        }
    }

    pub(crate) async fn engine(reply: impl Fn(&str, &str) -> Reply + Send + Sync + 'static) -> Engine {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (log, reply) = (seen.clone(), Arc::new(reply));
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let (log, reply) = (log.clone(), reply.clone());
                tokio::spawn(async move {
                    let Some((route, body)) = read_request(&mut sock).await else { return };
                    log.lock().unwrap().push((route.clone(), body.clone()));
                    match reply(&route, &body) {
                        Reply::Answer(status, body) => {
                            let head = format!(
                                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = sock.write_all(head.as_bytes()).await;
                            let _ = sock.write_all(body.as_bytes()).await;
                        }
                        Reply::Redirect(to) => {
                            let head = format!(
                                "HTTP/1.1 307 X\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                            let _ = sock.write_all(head.as_bytes()).await;
                        }
                        Reply::Silent => tokio::time::sleep(Duration::from_secs(30)).await,
                    }
                });
            }
        });
        Engine { base, seen }
    }

    /// An engine whose chat route works, with the given `/api/show` and
    /// `/api/version` answers.
    async fn with(show: (u16, &str), version: (u16, &str)) -> Engine {
        let (show, version) = ((show.0, show.1.to_string()), (version.0, version.1.to_string()));
        engine(move |route, _| match route {
            "POST /api/show" => Reply::Answer(show.0, show.1.clone()),
            "GET /api/version" => Reply::Answer(version.0, version.1.clone()),
            _ => Reply::json(200, CHAT),
        })
        .await
    }

    fn request(provider: &str, base: &str, model: &str, class: &str) -> GenerationRequest {
        GenerationRequest {
            provider: provider.into(),
            model_id: model.into(),
            endpoint: Some(base.into()),
            privacy_class: class.into(),
            explanation_level: "Standard".into(),
            messages: vec![ChatMessage { role: "user".into(), content: PROMPT.into() }],
            temperature: 0.0,
            max_tokens: 16,
            context_limit: 8192,
        }
    }

    /// The non-streamed path. Returns the error, if any, and "was it sent?".
    async fn complete(req: &GenerationRequest) -> (Option<String>, bool) {
        let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
        vault.set_key("openai_compat", "test-key".into());
        let permit = Permit::unmetered_for_test(req);
        let result = generate_completion(req, &permit, &vault, true, 0.0).await;
        (result.err().map(|e| e.to_string()), permit.was_sent())
    }

    async fn stream(req: &GenerationRequest) -> (Option<String>, bool) {
        let permit = Permit::unmetered_for_test(req);
        let error = match start_local_stream(req, &permit).await {
            LocalStreamStart::Sent { .. } => None,
            LocalStreamStart::Blocked(msg) => Some(msg),
            LocalStreamStart::Failed(e) => Some(e.to_string()),
        };
        (error, permit.was_sent())
    }

    #[tokio::test]
    async fn a_forwarded_model_is_refused_in_every_privacy_class() {
        let mock = with((200, REMOTE), (200, r#"{"version":"0.1"}"#)).await;
        for class in ["local_only", "fleet", "self_hosted", "api_ok"] {
            let req = request("ollama", &mock.v1(), "m", class);
            for (error, sent) in [complete(&req).await, stream(&req).await] {
                assert_eq!(error.as_deref(), Some(FORWARDED), "{class}");
                assert!(!sent, "{class}");
            }
        }
        assert_eq!(mock.chats(), 0);
        for (route, body) in mock.requests() {
            assert_eq!(route, "POST /api/show");
            assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), serde_json::json!({ "model": "m" }));
            assert!(!body.contains(PROMPT));
        }
    }

    #[tokio::test]
    async fn either_remote_field_and_every_label_refuses() {
        for show in [r#"{"remote_model":"m"}"#, r#"{"remote_host":"https://cloud.invalid"}"#, r#"{"remote_host":7}"#] {
            for provider in ["ollama", "openai_compat", "lmstudio", "llamacpp"] {
                let mock = with((200, show), (404, "")).await;
                let req = request(provider, &mock.v1(), "m", "api_ok");
                let (error, sent) = complete(&req).await;
                assert_eq!(error.as_deref(), Some(FORWARDED), "{provider} {show}");
                assert!(!sent);
                if is_local_engine(provider) {
                    assert_eq!(stream(&req).await, (Some(FORWARDED.to_string()), false), "{provider} {show}");
                }
                assert_eq!(mock.chats(), 0, "{provider} {show}");
            }
        }
    }

    #[tokio::test]
    async fn a_downloaded_ollama_model_works_on_both_paths() {
        let mock = with((200, r#"{"remote_host":"","details":{}}"#), (404, "")).await;
        let req = request("ollama", &mock.v1(), "cloudy:7b", "local_only");
        assert_eq!(complete(&req).await, (None, true));
        assert_eq!(stream(&req).await, (None, true));
        assert_eq!(mock.chats(), 2);
    }

    /// What is asked between the two questions can stop the second one.
    #[tokio::test]
    async fn the_second_question_is_not_asked_once_told_to_stop() {
        let mock = with((500, "loading"), (404, "")).await;
        let req = request("lmstudio", &mock.v1(), "m", "local_only");
        let route = net::route(&mock.v1()).await.unwrap();
        let stop = || -> Result<()> { Err(anyhow!("stop")) };
        let said = check_request_via(&req, &route, Some(&stop)).await;
        assert_eq!(said.unwrap_err().to_string(), "stop");
        assert!(mock.requests().iter().all(|(r, _)| r == "POST /api/show"));
    }

    #[tokio::test]
    async fn servers_that_are_not_ollama_keep_working() {
        for show in [
            (404, "not found"),
            (405, ""),
            (401, r#"{"error":"key"}"#),
            (501, ""),
            (200, "hello"),
            (200, "{broken"),
            (200, r#"{"error":"Unexpected endpoint"}"#),
            // Unclear, so `/api/version` decides.
            (500, "loading"),
            (403, ""),
        ] {
            for provider in ["lmstudio", "llamacpp", "vllm"] {
                let mock = with(show, (404, "")).await;
                let req = request(provider, &mock.v1(), "m", "local_only");
                assert_eq!(complete(&req).await, (None, true), "{provider} {show:?}");
                assert_eq!(stream(&req).await, (None, true), "{provider} {show:?}");
                assert_eq!(mock.chats(), 2);
            }
        }
    }

    #[tokio::test]
    async fn ollama_needs_a_readable_answer() {
        let huge = format!(r#"{{"license":"{}"}}"#, "x".repeat(MAX_ANSWER_BYTES));
        for (show, message) in [
            ((500, "{}"), UNCHECKED),
            ((401, "{}"), UNCHECKED),
            ((307, "{}"), UNCHECKED),
            ((200, "{broken"), UNCHECKED),
            ((200, "[]"), UNCHECKED),
            ((200, huge.as_str()), UNCHECKED),
            ((404, r#"{"error":"not found"}"#), NOT_FOUND),
        ] {
            let mock = with(show, (404, "")).await;
            let req = request("ollama", &mock.v1(), "m", "api_ok");
            assert_eq!(complete(&req).await, (Some(message.to_string()), false), "{}", show.0);
            assert_eq!(stream(&req).await, (Some(message.to_string()), false), "{}", show.0);
            assert_eq!(mock.chats(), 0);
        }
    }

    #[tokio::test]
    async fn an_engine_that_does_not_answer_refuses() {
        let mock = engine(|_, _| Reply::Silent).await;
        for provider in ["ollama", "llamacpp"] {
            let req = request(provider, &mock.v1(), "m", "api_ok");
            assert_eq!(complete(&req).await, (Some(UNCHECKED.to_string()), false), "{provider}");
        }
        assert_eq!(mock.chats(), 0);
    }

    #[tokio::test]
    async fn an_engine_that_is_not_running_is_a_failed_call() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        drop(listener);
        for provider in ["ollama", "llamacpp"] {
            let req = request(provider, &base, "m", "local_only");
            let failed = (Some(Unreachable.to_string()), false);
            assert_eq!(complete(&req).await, failed, "{provider}");
            assert_eq!(stream(&req).await, failed, "{provider}");
        }
    }

    #[test]
    fn only_plain_model_api_paths_can_be_checked() {
        for path in [
            "/api/codex",
            "/api/codex/v1",
            "/API/Codex/v1",
            "/%61pi/codex/v1",
            "/%2561pi/codex",
            "/api%2Fcodex/v1",
            "//api//codex",
            "/api/./codex",
            "/api/%2E/codex",
            "/ollama/api/codex/v1",
            "/%25252525252561/v1",
        ] {
            assert!(!is_plain_path(path), "{path}");
        }
        for path in ["", "/", "/v1", "/upstream/model/v1", "/api/v1", "/codex/api/v1", "/api/codex-proxy/v1"] {
            assert!(is_plain_path(path), "{path}");
        }
    }

    #[tokio::test]
    async fn a_path_that_is_not_a_model_api_gets_no_request() {
        for path in ["/api/codex/v1", "/API/Codex/v1", "/%61pi/codex/v1", "//api//codex/v1", "/x/../api/codex/v1", "/ollama/api/codex/v1"] {
            for provider in ["ollama", "lmstudio", "llamacpp", "vllm", "openai_compat"] {
                let mock = with((401, ""), (404, "")).await;
                let req = request(provider, &format!("{}{path}", mock.base), "m", "api_ok");
                let refused = (Some(UNCHECKED.to_string()), false);
                assert_eq!(complete(&req).await, refused, "{provider} {path}");
                if is_local_engine(provider) {
                    assert_eq!(stream(&req).await, refused, "{provider} {path}");
                }
                assert!(mock.requests().is_empty(), "{provider} {path}");
            }
        }
    }

    #[tokio::test]
    async fn ordinary_paths_still_work() {
        for path in ["/v1", "/upstream/model/v1", "/api/v1"] {
            let mock = with((404, ""), (404, "")).await;
            let req = request("vllm", &format!("{}{path}", mock.base), "m", "local_only");
            assert_eq!(complete(&req).await, (None, true), "{path}");
            assert_eq!(stream(&req).await, (None, true), "{path}");
            assert_eq!(mock.chats(), 2, "{path}");
        }
    }

    #[tokio::test]
    async fn local_network_addresses_are_checked_too() {
        let mock = with((200, REMOTE), (404, "")).await;
        // A `.local` name counts as the local network.
        crate::providers::net::test_names::set("origin-check.local", &[&["127.0.0.1"]]);
        let base = mock.v1().replace("127.0.0.1", "origin-check.local");
        assert_eq!(destination("ollama", Some(&base)), Destination::LocalNetwork);
        let req = request("ollama", &base, "m", "self_hosted");
        assert_eq!(complete(&req).await, (Some(FORWARDED.to_string()), false));
        assert_eq!(stream(&req).await, (Some(FORWARDED.to_string()), false));
        assert_eq!(mock.chats(), 0);
    }

    #[tokio::test]
    async fn the_check_does_not_follow_redirects() {
        let target = with((200, "{}"), (404, "")).await;
        let to = target.base.clone();
        let mock = engine(move |route, _| {
            let path = route.split(' ').nth(1).unwrap_or("");
            Reply::Redirect(format!("{to}{path}"))
        })
        .await;
        for provider in ["ollama", "llamacpp"] {
            let error = check(provider, &mock.v1(), "m").await.unwrap_err();
            assert_eq!(error.to_string(), UNCHECKED, "{provider}");
        }
        assert!(target.requests().is_empty(), "{:?}", target.requests());
        assert!(!mock.requests().is_empty());
    }

    /// Run by `the_check_does_not_use_a_proxy` in its own process, so that
    /// setting proxy variables races nothing.
    #[tokio::test]
    #[ignore]
    async fn check_proxy_env_child() {
        if std::env::var("HARNESS_CHECK_PROXY_CHILD").as_deref() != Ok("1") {
            return;
        }
        let proxy = with((200, "{}"), (404, "")).await;
        let mock = with((200, REMOTE), (404, "")).await;
        for v in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
            std::env::set_var(v, &proxy.base);
        }
        for v in ["NO_PROXY", "no_proxy"] {
            std::env::remove_var(v);
        }
        let error = check("ollama", &mock.v1(), "m").await.unwrap_err();
        assert_eq!(error.to_string(), FORWARDED);
        assert!(proxy.requests().is_empty(), "{:?}", proxy.requests());
        assert_eq!(mock.requests().len(), 1);
        println!("CHECK_PROXY_CHILD_OK");
    }

    #[test]
    fn the_check_does_not_use_a_proxy() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "providers::model_origin::tests::check_proxy_env_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("HARNESS_CHECK_PROXY_CHILD", "1")
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && printed.contains("CHECK_PROXY_CHILD_OK"), "{printed}");
    }

    #[tokio::test]
    async fn an_unclear_answer_from_ollama_refuses_under_any_label() {
        for version in [(200, r#"{"version":"0.1"}"#), (500, ""), (403, "")] {
            let mock = with((500, ""), version).await;
            let req = request("lmstudio", &mock.v1(), "m", "api_ok");
            assert_eq!(complete(&req).await, (Some(UNCHECKED.to_string()), false), "{version:?}");
            assert_eq!(mock.chats(), 0);
        }
    }

    #[test]
    fn names_that_ask_ollama_to_forward() {
        for name in [
            "m:cloud",
            "m:CLOUD",
            " m:Cloud ",
            "m: cloud ",
            "gpt-oss:120b-cloud",
            "gpt-oss:120B-Cloud",
            "library/m:cloud",
            "registry.example.com:5000/ns/m:8b-cloud",
        ] {
            assert!(is_forwarded_name(name), "{name}");
        }
        for name in [
            "cloudy:7b",
            "cloud",
            "m-cloud",
            "cloud/m:7b",
            "m:cloud-7b",
            "m:local",
            "m:latest",
            "host:5000/m-cloud",
        ] {
            assert!(!is_forwarded_name(name), "{name}");
        }
    }

    #[tokio::test]
    async fn a_cloud_name_is_refused_before_any_request() {
        for name in ["m:cloud", "M:CLOUD", "m:8b-cloud", "ns/m:cloud"] {
            let mock = with((200, "{}"), (404, "")).await;
            let req = request("ollama", &mock.v1(), name, "api_ok");
            assert_eq!(complete(&req).await, (Some(FORWARDED.to_string()), false), "{name}");
            assert_eq!(stream(&req).await, (Some(FORWARDED.to_string()), false), "{name}");
            assert!(mock.requests().is_empty(), "{name}");
        }
    }

    #[tokio::test]
    async fn a_cloud_name_under_another_label_depends_on_the_server() {
        for (version, error) in [
            ((200, r#"{"version":"0.1"}"#), Some(FORWARDED)),
            ((500, ""), Some(UNCHECKED)),
            ((404, ""), None),
            ((401, ""), Some(UNCHECKED)),
            ((403, ""), Some(UNCHECKED)),
            ((200, "hello"), None),
            ((200, r#"{"error":"x"}"#), None),
        ] {
            let mock = with((200, "{}"), version).await;
            let req = request("vllm", &mock.v1(), "m:cloud", "api_ok");
            let got = complete(&req).await;
            assert_eq!(got, (error.map(str::to_string), error.is_none()), "{version:?}");
            assert_eq!(mock.chats(), usize::from(error.is_none()));
        }
    }

    #[tokio::test]
    async fn the_route_is_asked_at_the_server_root_only_for_local_addresses() {
        let mock = with((200, REMOTE), (404, "")).await;
        for base in [mock.base.clone(), mock.v1(), format!("{}/v1/", mock.base), format!("{}/v1/.", mock.base)] {
            assert!(check("ollama", &base, "m").await.is_err());
        }
        assert!(mock.requests().iter().all(|(r, _)| r == "POST /api/show"));
        let behind_a_path = format!("{}/ollama/v1", mock.base);
        // (This mock answers that path like any other route: nothing remote.)
        assert!(check("ollama", &behind_a_path, "m").await.is_ok());
        assert_eq!(mock.requests().last().unwrap().0, "POST /ollama/api/show");
        // Encoded paths and unreadable addresses cannot be checked.
        for base in [format!("{}/%76%31", mock.base), format!("{}/v1?x", mock.base)] {
            assert_eq!(check("openai_compat", &base, "m").await.unwrap_err().to_string(), UNCHECKED);
        }
        // Not a local engine, or an internet address: already billed as such.
        assert!(check("openai_compat", "https://api.example.com/v1", "m:cloud").await.is_ok());
        assert!(check("openai", &mock.v1(), "m").await.is_ok());
        assert!(check("openai_compat", "https://api.example.com/api/codex/v1", "m").await.is_ok());
    }
}
