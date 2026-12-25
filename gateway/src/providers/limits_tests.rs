//! Redirects and sizes of provider answers, against stand-ins on loopback.
use super::keychain::MemoryFallbackKeychain;
use super::*;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const KEY: &str = "sk-test-limits-key-0001";

/// Stands where nothing should arrive. Any request is reported by method, path
/// and whether it had an Authorization header (never its value). Only a
/// connection that sends nothing and closes does not count.
pub(crate) struct Untouched {
    pub url: String,
    stop: Arc<std::sync::atomic::AtomicBool>,
    watcher: std::thread::JoinHandle<Vec<String>>,
}

impl Untouched {
    pub(crate) fn new() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop: Arc<std::sync::atomic::AtomicBool> = Default::default();
        let done = stop.clone();
        // A thread of its own, so a request is answered (by closing) at once.
        let watcher = std::thread::spawn(move || {
            let mut got = Vec::new();
            loop {
                match listener.accept() {
                    Ok((stream, _)) => got.extend(judge(stream)),
                    // Nothing is waiting.
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if done.load(SeqCst) {
                            return got;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => {
                        got.push(format!("accept failed: {e}"));
                        return got;
                    }
                }
            }
        });
        Untouched { url, stop, watcher }
    }

    /// What arrived, after a short wait for anything still on its way.
    pub(crate) async fn requests(self) -> Vec<String> {
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.stop.store(true, SeqCst);
        self.watcher.join().unwrap()
    }
}

fn judge(mut stream: std::net::TcpStream) -> Option<String> {
    use std::io::Read;
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
    let mut still_open = false;
    while !got.windows(4).any(|w| w == b"\r\n\r\n") && got.len() < 65536 {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) => {
                still_open = matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut);
                break;
            }
        }
    }
    if got.is_empty() {
        return still_open.then(|| "a connection that sent nothing and stayed open".to_string());
    }
    let text = String::from_utf8_lossy(&got);
    let first: Vec<&str> = text.lines().next().unwrap_or("").split(' ').take(2).collect();
    let authorized = text.lines().any(|l| l.to_ascii_lowercase().starts_with("authorization:"));
    Some(format!("{}, Authorization header: {}", first.join(" "), if authorized { "yes" } else { "no" }))
}

/// Answers every connection with `answer` and keeps what was sent to it.
async fn stand_in(answer: Vec<u8>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let (log, answer) = (seen.clone(), Arc::new(answer));
    tokio::spawn(async move {
        while let Ok((mut s, _)) = model_origin::tests::accept_chat(&listener).await {
            let (log, answer) = (log.clone(), answer.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = s.read(&mut buf).await.unwrap_or(0);
                log.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).to_string());
                let _ = s.write_all(&answer).await;
                let _ = s.shutdown().await;
            });
        }
    });
    (base, seen)
}

fn reply(status: &str, extra: &str, body: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
        .into_bytes()
}

fn request(provider: &str, model: &str, endpoint: Option<String>) -> GenerationRequest {
    GenerationRequest {
        provider: provider.into(),
        model_id: model.into(),
        endpoint,
        privacy_class: "api_ok".into(),
        explanation_level: "Standard".into(),
        messages: vec![ChatMessage { role: "user".into(), content: "PRIVATE-PROMPT-TEXT".into() }],
        temperature: 0.0,
        max_tokens: 16,
        context_limit: 8192,
    }
}

async fn send(req: &GenerationRequest) -> Result<GenerationResponse> {
    let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
    vault.set_key(&req.provider, KEY.into());
    generate_completion(req, &crate::spend::Permit::unmetered_for_test(req), &vault, true, 0.0).await
}

/// A request to the vendor's own address, answered by a stand-in instead.
fn vendor(provider: &str, model: &str, base: &str) -> GenerationRequest {
    set_test_base_url(model, Some(base.to_string()));
    request(provider, model, None)
}

fn own_address(provider: &str, base: &str) -> GenerationRequest {
    request(provider, "m", Some(format!("{base}/v1")))
}

/// Every provider path, each aimed at `base`.
fn every_path(tag: &str, base: &str) -> Vec<GenerationRequest> {
    vec![
        vendor("claude", &format!("claude-{tag}"), base),
        vendor("gemini", &format!("gemini-{tag}"), base),
        vendor("openai", &format!("gpt-{tag}"), base),
        own_address("openai_compat", base),
        own_address("ollama", base),
    ]
}

/// Without a stand-in, a test's request for a real service goes to a closed
/// address on this computer. The addresses are checked before anything is
/// sent.
#[tokio::test]
async fn a_model_without_a_stand_in_goes_to_a_closed_local_address() {
    const MODEL: &str = "a-model-without-a-stand-in";
    let req = request("claude", MODEL, None);
    for real in [
        "https://api.anthropic.com",
        "https://generativelanguage.googleapis.com",
        OPENAI_BASE,
        OPENROUTER_BASE,
        OPENCODE_BASE,
        DEEPSEEK_BASE,
        MINIMAX_BASE,
        QWEN_BASE,
        BEDROCK_BASE,
        AZURE_FOUNDRY_BASE,
        DATABRICKS_BASE,
        "https://api.example.com/v1",
    ] {
        assert_eq!(remote_base(&req, real), NO_STAND_IN, "{real}");
    }
    for own in ["http://127.0.0.1:4321/v1", "http://[::1]:4321/v1", "http://localhost:4321/v1"] {
        assert_eq!(remote_base(&req, own), own);
    }
    // A stand-in set elsewhere for the same name is not this test's.
    std::thread::spawn(|| set_test_base_url(MODEL, Some("http://127.0.0.1:1".into()))).join().unwrap();
    assert_eq!(remote_base(&req, OPENAI_BASE), NO_STAND_IN);
    assert!(send(&req).await.is_err());
}

#[tokio::test]
async fn a_redirect_is_not_followed_and_says_where_it_pointed() {
    for (i, status) in ["301 Moved Permanently", "302 Found", "303 See Other", "307 Temporary Redirect", "308 Permanent Redirect"]
        .into_iter()
        .enumerate()
    {
        let target = Untouched::new();
        let other_host = target.url.replace("127.0.0.1", "localhost");
        let location = format!("{other_host}/secret-path?token=secret-query");
        let (base, at_base) = stand_in(reply(status, &format!("Location: {location}\r\n"), "")).await;
        for req in every_path(&format!("redirect-{i}"), &base) {
            let error = send(&req).await.expect_err("a redirect is not an answer").to_string();
            assert!(error.contains(&other_host), "{}: {error}", req.provider);
            assert!(error.contains("redirect"), "{error}");
            // Only a provider whose address can be set is told to set it.
            let settable = !matches!(req.provider.as_str(), "claude" | "gemini");
            assert_eq!(error.contains("Settings"), settable, "{error}");
            assert!(!error.contains("secret") && !error.contains(KEY), "{error}");
        }
        assert_eq!(at_base.lock().unwrap().len(), 5);
        let arrived = target.requests().await;
        assert!(arrived.is_empty(), "{status}: the redirect was followed: {arrived:?}");
    }
}

#[tokio::test]
async fn a_relative_redirect_is_not_followed() {
    let (base, seen) = stand_in(reply("307 Temporary Redirect", "Location: /elsewhere?q=1\r\n", "")).await;
    for req in every_path("relative", &base) {
        let error = send(&req).await.expect_err("a redirect is not an answer").to_string();
        assert!(error.contains(&base) && !error.contains("elsewhere"), "{error}");
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 5);
    assert!(seen.iter().all(|r| !r.contains("/elsewhere")));
}

#[tokio::test]
async fn an_answer_over_the_limit_is_a_plain_error() {
    // The real size is checked in `the_answer_limit_is_32_mb`.
    net::TEST_ANSWER_BYTES.set(16 << 10);
    // Over the limit, and valid JSON all the way through.
    let body = format!(r#"{{"choices":[{{"message":{{"content":"{}"}}}}],"content":[],"candidates":[]}}"#, "a".repeat(32 << 10));
    let (base, _) = stand_in(reply("200 OK", "", &body)).await;
    for req in every_path("long", &base) {
        let error = send(&req).await.expect_err("too long").to_string();
        assert!(error.contains("longer than"), "{}: {error}", req.provider);
    }
}

/// The limit itself, on an answer that is already in memory.
#[tokio::test]
async fn the_answer_limit_is_32_mb() {
    let read = |length: usize| {
        let json = format!("{{}}{}", " ".repeat(length - 2));
        net::read_json("openai", reqwest::Response::from(axum::http::Response::new(reqwest::Body::from(json))))
    };
    assert_eq!(net::MAX_ANSWER_BYTES, 32 << 20);
    read(net::MAX_ANSWER_BYTES).await.unwrap();
    let error = read(net::MAX_ANSWER_BYTES + 1).await.expect_err("too long").to_string();
    assert!(error.contains("longer than 32 MB"), "{error}");
}

#[tokio::test]
async fn an_error_answer_over_the_limit_is_not_read_to_the_end() {
    let body = format!(r#"{{"error":{{"message":"{}"}}}}"#, "a".repeat(1 << 20));
    let (base, _) = stand_in(reply("500 Internal Server Error", "", &body)).await;
    for req in every_path("long-error", &base) {
        let error = send(&req).await.expect_err("an error").to_string();
        assert!(error.contains("500") && error.len() < 600, "{}: {}", req.provider, error.len());
        assert!(!error.contains("aaaa"), "{}", req.provider);
    }
}

/// Counts no request can have leave the usage unreported, so the whole
/// reservation stays counted.
#[tokio::test]
async fn counts_that_cannot_be_right_are_not_taken() {
    let cases = [
        ("claude", r#"{"content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":-1000000,"output_tokens":5}}"#),
        ("claude", r#"{"content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":5,"output_tokens":-1000000}}"#),
        ("claude", r#"{"content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":5,"output_tokens":5,"cache_read_input_tokens":-9}}"#),
        ("gemini", r#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":-1000000,"candidatesTokenCount":5}}"#),
        ("gemini", r#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":5,"thoughtsTokenCount":-1000000}}"#),
        ("openai", r#"{"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":-1000000,"completion_tokens":5}}"#),
        ("openai", r#"{"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":5,"completion_tokens":18446744073709551615}}"#),
        ("openai", r#"{"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":5,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":-9}}}"#),
    ];
    for (i, (provider, body)) in cases.into_iter().enumerate() {
        let (base, _) = stand_in(reply("200 OK", "", body)).await;
        let req = vendor(provider, &format!("{provider}-count-{i}"), &base);
        let m = send(&req).await.unwrap().metrics;
        assert!(!m.usage_reported, "case {i}");
        assert!(m.input_tokens >= 0 && m.output_tokens >= 0 && m.est_cost_usd >= 0.0, "case {i}: {m:?}");
    }
}

#[tokio::test]
async fn huge_counts_add_up_without_wrapping() {
    let huge = i64::MAX;
    let cases = [
        ("claude", format!(r#"{{"content":[{{"type":"text","text":"hi"}}],"usage":{{"input_tokens":{huge},"output_tokens":{huge},"cache_read_input_tokens":{huge},"cache_creation_input_tokens":{huge}}}}}"#)),
        ("gemini", format!(r#"{{"candidates":[{{"content":{{"parts":[{{"text":"hi"}}]}}}}],"usageMetadata":{{"promptTokenCount":{huge},"candidatesTokenCount":{huge},"thoughtsTokenCount":{huge}}}}}"#)),
        ("openai", format!(r#"{{"choices":[{{"message":{{"content":"hi"}}}}],"usage":{{"prompt_tokens":{huge},"completion_tokens":{huge},"prompt_tokens_details":{{"cached_tokens":{huge},"cache_write_tokens":{huge}}}}}}}"#)),
    ];
    for (i, (provider, body)) in cases.into_iter().enumerate() {
        let (base, _) = stand_in(reply("200 OK", "", &body)).await;
        let req = vendor(provider, &format!("{provider}-huge-{i}"), &base);
        let m = send(&req).await.unwrap().metrics;
        assert!(!m.usage_reported, "{provider}");
        assert!(m.input_tokens >= 0 && m.output_tokens >= 0 && m.context_used >= m.input_tokens, "{provider}: {m:?}");
        assert!(m.context_used <= net::MAX_TOKENS && m.est_cost_usd >= 0.0, "{provider}: {m:?}");
    }
    assert_eq!(cache_usage::sum(i64::MAX, i64::MAX), net::MAX_TOKENS);
}

#[tokio::test]
async fn a_redirect_host_containing_the_key_is_not_shown() {
    let location = format!("Location: http://{KEY}.example/x\r\n");
    let (base, _) = stand_in(reply("302 Found", &location, "")).await;
    for req in every_path("echo", &base).into_iter().filter(|r| r.provider != "ollama") {
        let error = send(&req).await.expect_err("a redirect").to_string();
        assert!(error.contains("another address") && !error.contains(KEY), "{error}");
    }
}

thread_local! {
    /// Bytes of endless answers handed to the socket, for a failure message.
    static SENT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// An answer that never ends: headers, then `chunk` until the reader leaves.
/// The semaphore gets one permit for every connection the reader closed.
async fn endless(status: &str, chunk: &'static [u8]) -> (String, Arc<tokio::sync::Semaphore>) {
    let closed = Arc::new(tokio::sync::Semaphore::new(0));
    let left = closed.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let head = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n");
    tokio::spawn(async move {
        while let Ok((mut s, _)) = model_origin::tests::accept_chat(&listener).await {
            let (head, left) = (head.clone(), left.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(head.as_bytes()).await;
                // `chunk` is one byte repeated, so a part of it may be sent again.
                while let Ok(n @ 1..) = s.write(chunk).await {
                    SENT.set(SENT.get() + n);
                }
                left.add_permits(1);
            });
        }
    });
    (base, closed)
}

async fn closes(closed: &tokio::sync::Semaphore) {
    tokio::time::timeout(Duration::from_secs(10), closed.acquire())
        .await
        .expect("the connection stayed open")
        .unwrap()
        .forget();
}

#[tokio::test]
async fn an_endless_answer_is_stopped() {
    const PIECE: &[u8] = &[b' '; 1 << 16];
    // The full size is read in `an_answer_over_the_limit_is_a_plain_error`.
    net::TEST_ANSWER_BYTES.set(1 << 20);
    for (status, expected) in [("200 OK", "longer than"), ("503 Service Unavailable", "503")] {
        let (base, closed) = endless(status, PIECE).await;
        for req in every_path(&format!("endless-{expected}"), &base) {
            let answer = tokio::time::timeout(Duration::from_secs(30), send(&req)).await.expect("it ends");
            let error = answer.expect_err("not an answer").to_string();
            assert!(error.contains(expected), "{}: {error}", req.provider);
            closes(&closed).await;
        }
    }
}

async fn read_stream(req: &GenerationRequest) -> Vec<u8> {
    read_with(req, &crate::spend::Permit::unmetered_for_test(req)).await
}

async fn read_with(req: &GenerationRequest, permit: &crate::spend::Permit) -> Vec<u8> {
    use futures_util::StreamExt;
    let LocalStreamStart::Sent { resp, .. } = start_local_stream(req, permit).await else { panic!("not sent") };
    let mut stream = resp.bytes_stream();
    let mut all = Vec::new();
    let started = std::time::Instant::now();
    while let Some(chunk) = stream.next().await {
        // Tells a connection that stood still from one that was slow.
        let chunk = chunk.unwrap_or_else(|e| {
            panic!("after {} bytes and {} s, {} bytes sent: {e:?}", all.len(), started.elapsed().as_secs(), SENT.get())
        });
        all.extend_from_slice(&chunk);
        assert!(all.len() <= net::MAX_STREAM_BYTES + 1024, "no limit");
    }
    all
}

const CUT: &str = "\"finish_reason\":\"length\"";

#[tokio::test]
async fn an_endless_line_in_a_stream_ends_it_as_cut_off() {
    let (base, closed) = endless("200 OK", &[b'a'; 1 << 16]).await;
    let all = tokio::time::timeout(Duration::from_secs(60), read_stream(&own_address("ollama", &base)))
        .await
        .expect("it ends");
    assert!(all.len() < net::MAX_STREAM_LINE_BYTES + 1024);
    assert!(String::from_utf8_lossy(&all).contains(CUT));
    closes(&closed).await;
}

#[tokio::test]
async fn a_stream_ends_at_its_total_limit_and_keeps_what_arrived() {
    use futures_util::StreamExt;
    let body = |lines: usize| {
        let chunks = (0..lines).map(|_| Ok::<_, std::io::Error>(b"data: 123456789\n".to_vec()));
        let body = reqwest::Body::wrap_stream(futures_util::stream::iter(chunks));
        reqwest::Response::from(axum::http::Response::new(body))
    };
    for (lines, cut) in [(4, false), (100, true)] {
        let mut stream = net::limit_stream(body(lines), 32, 64).bytes_stream();
        let mut all = String::new();
        while let Some(chunk) = stream.next().await {
            all.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
        assert_eq!(all.matches("data: 123456789").count(), 4, "{all}");
        assert_eq!(all.contains(CUT), cut, "{all}");
    }
}

fn named(provider: &str, host: &str, base: &str) -> GenerationRequest {
    let port = base.rsplit(':').next().unwrap();
    let mut req = own_address(provider, &format!("http://{host}:{port}"));
    // openai_compat counts as a provider whatever its address.
    if provider != "openai_compat" {
        req.privacy_class = "self_hosted".into();
    }
    req
}

const HI: &str = r#"{"choices":[{"message":{"content":"hi"}}]}"#;

#[tokio::test]
async fn only_local_addresses_of_a_local_name_are_used() {
    let ips = |list: &[&str]| list.iter().map(|ip| ip.parse().unwrap()).collect::<Vec<std::net::IpAddr>>();
    let mixed = [
        "203.0.113.7", "2001:db8::7", "127.0.0.1", "192.168.1.20", "100.64.0.9", "fd00::5", "fe80::1",
        "169.254.169.254", "0.0.0.0",
    ];
    for (host, kept) in [
        ("f5a-filter.local", ips(&["127.0.0.1", "192.168.1.20", "100.64.0.9", "fd00::5"])),
        ("f5a-filter.localhost", ips(&["127.0.0.1", "::1"])),
        ("f5a-filter-dot.localhost.", ips(&["127.0.0.1", "::1"])),
    ] {
        net::test_names::set(host, &[&mixed]);
        let route = net::route(&format!("http://{host}:1/v1")).await.unwrap();
        assert_eq!(route.pinned(), kept, "{host}");
    }
}

#[tokio::test]
async fn a_local_name_without_a_local_address_gets_nothing() {
    let (base, seen) = stand_in(reply("200 OK", "", HI)).await;
    let cases: [(&str, &[&str], &str); 2] = [
        ("f5a-public.local", &["203.0.113.7", "2001:db8::7"], "nothing was sent"),
        ("f5a-none.local", &[], "nothing was sent"),
    ];
    for (host, addresses, expected) in cases {
        net::test_names::set(host, &[addresses]);
        for provider in ["ollama", "openai_compat"] {
            let error = send(&named(provider, host, &base)).await.expect_err(host).to_string();
            assert!(error.contains(expected), "{error}");
        }
        let req = named("vllm", host, &base);
        let permit = crate::spend::Permit::unmetered_for_test(&req);
        assert!(!matches!(start_local_stream(&req, &permit).await, LocalStreamStart::Sent { .. }), "{host}");
        assert!(!permit.was_sent());
    }
    assert!(seen.lock().unwrap().is_empty());
    // A `localhost` name is never looked up: this answer is not asked for and
    // not used, and the request goes to this computer.
    let host = "f5a-private.localhost";
    net::test_names::set(host, &[&["192.168.1.20"]]);
    assert_eq!(send(&named("ollama", host, &base)).await.expect(host).text, "hi");
    assert_eq!(net::test_names::look_ups(host), 0);
}

/// One look-up covers the model check and the call, and the next request
/// looks again.
#[tokio::test]
async fn the_address_looked_up_is_the_address_connected_to() {
    let (base, seen) = stand_in(reply("200 OK", "", HI)).await;
    for (i, provider) in ["ollama", "openai_compat", "vllm"].into_iter().enumerate() {
        let host = format!("f5a-once-{i}.local");
        net::test_names::set(&host, &[&["127.0.0.1"], &["203.0.113.7"]]);
        let req = named(provider, &host, &base);
        assert_eq!(send(&req).await.expect(provider).text, "hi");
        assert_eq!(net::test_names::look_ups(&host), 1, "{provider}");
        let sent = seen.lock().unwrap().len();
        assert!(seen.lock().unwrap().last().unwrap().contains(&format!("host: {host}:")));
        assert!(send(&req).await.is_err());
        assert_eq!(seen.lock().unwrap().len(), sent);
    }
    let host = "f5a-once-stream.local";
    net::test_names::set(host, &[&["127.0.0.1"], &["203.0.113.7"]]);
    let body = read_stream(&named("llamacpp", host, &base)).await;
    assert!(String::from_utf8_lossy(&body).contains("hi"));
    assert_eq!(net::test_names::look_ups(host), 1);
}

/// The other family's side of a port: a socket connected to somewhere else, and
/// what it is connected to.
type Held = (tokio::net::TcpStream, tokio::net::TcpListener);

/// A listener on `bind`'s family, with the same port on the other family held
/// by a socket that is connected elsewhere: nothing listens there, so a
/// connection is refused. (A socket that is only bound would not do: BSD
/// systems, macOS among them, leave a connection to it unanswered.) `None`:
/// this family is not there.
async fn on_one_family(bind: &str, other: &str) -> Option<(tokio::net::TcpListener, Option<Held>)> {
    for _ in 0..20 {
        let listener = tokio::net::TcpListener::bind(bind).await.ok()?;
        let mut address: std::net::SocketAddr = other.parse().unwrap();
        address.set_port(listener.local_addr().unwrap().port());
        let socket = if address.is_ipv4() { tokio::net::TcpSocket::new_v4() } else { tokio::net::TcpSocket::new_v6() };
        let Ok(socket) = socket else { return Some((listener, None)) };
        match socket.bind(address) {
            Ok(()) => {
                let elsewhere = tokio::net::TcpListener::bind(other).await.unwrap();
                let held = socket.connect(elsewhere.local_addr().unwrap()).await.unwrap();
                return Some((listener, Some((held, elsewhere))));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrNotAvailable => return Some((listener, None)),
            // Taken on the other family: try another port.
            Err(_) => {}
        }
    }
    panic!("no port is free on both loopback families");
}

/// What one connection to a stand-in brought and got, for a failure message.
#[derive(Debug)]
#[allow(dead_code)] // Read through `Debug`.
struct Came {
    after_ms: u128,
    from: std::net::SocketAddr,
    bytes: usize,
    answered: &'static str,
}

/// Whether `got` is a whole request: the headers, and as much body as they say.
fn whole(got: &[u8]) -> bool {
    let text = String::from_utf8_lossy(got);
    text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
        let head = head.to_ascii_lowercase();
        let length = head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse::<usize>().ok());
        body.len() >= length.unwrap_or(0)
    })
}

/// A local engine with a downloaded model. Each connection is served in a task
/// of its own, so one that says nothing holds up no other, and each is noted.
fn noting_engine(listener: tokio::net::TcpListener, started: std::time::Instant) -> Arc<Mutex<Vec<Came>>> {
    let came: Arc<Mutex<Vec<Came>>> = Default::default();
    let log = came.clone();
    tokio::spawn(async move {
        while let Ok((mut s, from)) = listener.accept().await {
            let at = {
                let mut log = log.lock().unwrap();
                log.push(Came { after_ms: started.elapsed().as_millis(), from, bytes: 0, answered: "nothing" });
                log.len() - 1
            };
            let log = log.clone();
            tokio::spawn(async move {
                let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
                while !whole(&got) {
                    let Ok(n @ 1..) = s.read(&mut buf).await else { return };
                    got.extend_from_slice(&buf[..n]);
                    log.lock().unwrap()[at].bytes = got.len();
                }
                let (what, body) = if got.starts_with(b"POST /api/show ") { ("the model's details", "{}") } else { ("the chat answer", HI) };
                if s.write_all(&reply("200 OK", "", body)).await.is_ok() {
                    log.lock().unwrap()[at].answered = what;
                }
                let _ = s.shutdown().await;
            });
        }
    });
    came
}

#[tokio::test]
async fn an_engine_at_localhost_answers_on_either_address_family() {
    for (bind, other) in [("127.0.0.1:0", "[::1]:0"), ("[::1]:0", "127.0.0.1:0")] {
        let Some((listener, held)) = on_one_family(bind, other).await else {
            assert!(bind.starts_with("[::1]"), "no IPv4 loopback");
            continue;
        };
        let address = listener.local_addr().unwrap();
        if let Some((held, _)) = &held {
            let held = held.local_addr().unwrap();
            let there = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect(held)).await;
            let refused = matches!(&there, Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused);
            assert!(refused, "{held} was not refused: {there:?}");
        }
        let started = std::time::Instant::now();
        let came = noting_engine(listener, started);
        // A connection that says nothing, ahead of the request.
        let _silent = tokio::net::TcpStream::connect(address).await.unwrap();
        let mut req = own_address("ollama", &format!("http://localhost:{}", address.port()));
        req.privacy_class = "local_only".into();
        // The time tells a foreign answer (at once) from the model check's limit.
        let answer = send(&req).await.unwrap_or_else(|e| {
            let came = came.lock().unwrap();
            panic!("{bind}, after {} ms: {e}\nconnections to the stand-in: {came:#?}", started.elapsed().as_millis())
        });
        assert_eq!(answer.text, "hi");
    }
}

/// What is logged while the returned guard lives.
#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logged {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn log_lines_name_a_refusal_category_only_when_it_is_a_known_one() {
    let logs = Logged::default();
    let sink = logs.clone();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || sink.clone()).finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    // With a second dispatcher alive, a log line first reached by another test
    // is not switched off for this one.
    let _second = tracing::Dispatch::new(tracing_subscriber::fmt().with_writer(std::io::sink).finish());

    let claude = |c: &str| {
        format!(r#"{{"content":[],"stop_reason":"refusal","stop_details":{{"category":"{c}"}},"usage":{{"input_tokens":1,"output_tokens":0}}}}"#)
    };
    let gemini = |c: &str| format!(r#"{{"promptFeedback":{{"blockReason":"{c}"}}}}"#);
    let cases = [
        ("claude", claude("zzmarkerclaude"), "zzmarkerclaude", "other"),
        ("gemini", gemini("ZZMARKERGEMINI"), "zzmarkergemini", "other"),
        ("claude", claude("cyber"), "cyber", "cyber"),
        ("gemini", gemini("PROHIBITED_CONTENT"), "prohibited_content", "prohibited_content"),
    ];
    for (i, (provider, body, stored, logged)) in cases.into_iter().enumerate() {
        let (base, _) = stand_in(reply("200 OK", "", &body)).await;
        let start = logs.0.lock().unwrap().len();
        let error = send(&vendor(provider, &format!("{provider}-declined-{i}"), &base)).await.unwrap_err();
        // What the caller shows and stores is the server's label, as before.
        assert_eq!(error.downcast_ref::<Declined>().unwrap().category.as_deref(), Some(stored));
        let text = String::from_utf8(logs.0.lock().unwrap()[start..].to_vec()).unwrap();
        assert!(text.contains(&format!("category=\"{logged}\"")), "{text}");
        assert!(!text.to_ascii_lowercase().contains("zzmarker"), "{text}");
    }
}

/// A request the ledger counts as paid: a name that counts as the internet,
/// reached on loopback.
fn paid(provider: &str, host: &str, base: &str) -> (tempfile::TempDir, crate::db::Database, GenerationRequest) {
    net::test_names::set(host, &[&["127.0.0.1"]]);
    let mut req = named(provider, host, base);
    req.privacy_class = "api_ok".into();
    assert!(crate::spend::is_paid(provider, req.endpoint.as_deref()));
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::Database::open(&dir.path().join("t.db")).unwrap();
    let price = crate::spend::prices::PriceRow {
        provider: provider.into(),
        model_pattern: "m".into(),
        match_kind: "exact".into(),
        input_per_m: 1.0,
        output_per_m: 1.0,
        cache_read_per_m: None,
        cache_write_per_m: None,
        effective_from: "2026-01-01".into(),
        source: "test".into(),
        expires_on: "2099-01-01".into(),
    };
    crate::spend::prices::upsert(&db, price).unwrap();
    (dir, db, req)
}

fn reserve(db: &crate::db::Database, req: &GenerationRequest) -> crate::spend::Permit {
    let run = crate::spend::Run::start("owner", crate::spend::RunLimits::from_env().unwrap());
    crate::spend::reserve(db, &run, req).unwrap()
}

fn ledger(db: &crate::db::Database) -> (String, f64) {
    db.with_conn(|c| {
        Ok(c.query_row("SELECT status, reserved_usd FROM spend_ledger", [], |r| Ok((r.get(0)?, r.get(1)?)))?)
    })
    .unwrap()
}

#[tokio::test]
async fn a_paid_answer_that_was_stopped_keeps_its_reservation() {
    // Little data: what is kept does not depend on the size of the limit.
    net::TEST_ANSWER_BYTES.set(16 << 10);
    // Not streamed.
    let body = format!(r#"{{"choices":[],"pad":"{}"}}"#, "a".repeat(32 << 10));
    let (base, _) = stand_in(reply("200 OK", "", &body)).await;
    let (_dir, db, req) = paid("openai_compat", "f5a-paid.example.com", &base);
    let permit = reserve(&db, &req);
    let reserved = permit.reserved_usd();
    let vault = SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default()));
    vault.set_key("openai_compat", KEY.into());
    assert!(generate_completion(&req, &permit, &vault, true, 0.0).await.is_err());
    drop(permit);
    assert!(reserved > 0.0);
    assert_eq!(ledger(&db), ("unconfirmed".to_string(), reserved));

    // Streamed: the final counts never arrive.
    let (base, _) = endless("200 OK", &[b'a'; 1 << 16]).await;
    let (_dir, db, req) = paid("ollama", "f5a-paid-stream.example.com", &base);
    let permit = reserve(&db, &req);
    let reserved = permit.reserved_usd();
    let all = read_with(&req, &permit).await;
    assert!(!String::from_utf8_lossy(&all).contains("\"usage\""));
    let mut metrics = GenerationMetrics { cut_off: true, usage_reported: false, ..Default::default() };
    permit.settle(&mut metrics);
    assert_eq!(ledger(&db), ("unconfirmed".to_string(), reserved));
}

#[tokio::test]
async fn look_ups_that_hang_are_few_and_time_out() {
    let slots = Arc::new(tokio::sync::Semaphore::new(1));
    let (release, held) = std::sync::mpsc::channel::<()>();
    let limit = Duration::from_millis(100);
    let hanging = move || {
        let _ = held.recv();
        Ok(())
    };
    assert!(net::bounded_look_up(slots.clone(), limit, hanging).await.is_err());
    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mark = ran.clone();
    // Long enough to run on a busy machine if it were given a place.
    let second = net::bounded_look_up(slots.clone(), Duration::from_secs(3), move || {
        mark.store(true, SeqCst);
        Ok(())
    });
    assert!(second.await.is_err() && !ran.load(SeqCst), "no place was free");
    release.send(()).unwrap();
    net::bounded_look_up(slots, Duration::from_secs(5), || Ok(())).await.unwrap();
}

#[tokio::test]
async fn look_ups_that_hang_leave_localhost_its_places() {
    let places = net::Places::new(1);
    let (release, held) = std::sync::mpsc::channel::<()>();
    let hanging = move || {
        let _ = held.recv();
        Ok(())
    };
    let other = places.for_host("printer.local");
    assert!(net::bounded_look_up(other, Duration::from_millis(100), hanging).await.is_err());
    for host in ["localhost", "engine.localhost", "localhost."] {
        net::bounded_look_up(places.for_host(host), Duration::from_secs(3), || Ok(())).await.expect(host);
    }
    let other = places.for_host("engine.local");
    assert!(net::bounded_look_up(other, Duration::from_millis(100), || Ok(())).await.is_err());
    release.send(()).unwrap();
}

#[tokio::test]
async fn a_bill_no_request_can_have_is_not_taken() {
    for (i, (cost, billed)) in [("0.25", true), ("1e308", false), ("2000000", false), ("-1", false)].into_iter().enumerate() {
        let body = format!(r#"{{"choices":[{{"message":{{"content":"hi"}}}}],"usage":{{"prompt_tokens":5,"completion_tokens":5,"cost":{cost}}}}}"#);
        let (base, _) = stand_in(reply("200 OK", "", &body)).await;
        let m = send(&vendor("openrouter", &format!("openrouter-bill-{i}"), &base)).await.unwrap().metrics;
        assert_eq!(m.cost_source == "openrouter_billed", billed, "{cost}: {m:?}");
        assert!(m.est_cost_usd.is_finite() && (0.0..=1.0).contains(&m.est_cost_usd), "{cost}: {m:?}");
    }
}

#[tokio::test]
async fn a_client_is_only_reused_for_the_same_addresses() {
    let host = "f5a-cache.local";
    net::test_names::set(host, &[&["10.0.0.1"], &["10.0.0.2"], &["10.0.0.1"]]);
    let url = format!("https://{host}/v1");
    let limit = Duration::from_secs(3);
    let mut keys = Vec::new();
    for _ in 0..3 {
        keys.push(net::route(&url).await.unwrap().key(limit));
    }
    assert!(keys[0] != keys[1] && keys[0] == keys[2], "{keys:?}");
    // An address is used as written, with no look-up and nothing to pin.
    assert!(net::route("https://192.168.1.2/v1").await.unwrap().pinned().is_empty());
}
