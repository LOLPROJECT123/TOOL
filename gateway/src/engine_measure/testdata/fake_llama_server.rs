// A stand-in for llama-server, compiled by the engine_measure tests. It only
// uses std. Files next to the program steer it.
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HELP: &str = "
--host HOST
--port PORT
-m, --model FNAME
-c, --ctx-size N
-ngl, --gpu-layers, --n-gpu-layers N
-np, --parallel N
--top-k N
-a, --alias STRING
-fa, --flash-attn [on|off|auto]  set Flash Attention use
-cram, --cache-ram N
--ui, --webui, --no-ui, --no-webui
--slots, --no-slots
--metrics
--offline
--api-key KEY (env: LLAMA_API_KEY)
-mm, --mmproj FILE
";

/// What one run of the server knows.
struct Server {
    dir: PathBuf,
    args: Vec<String>,
    key: String,
    /// Chat calls answered so far.
    calls: AtomicU32,
    /// Chat calls being answered now.
    working: AtomicU32,
    /// Long prompts seen, each once.
    long: Mutex<Vec<String>>,
    never_ready: bool,
    /// Answers about its load given while it was busy with two.
    busy_told: AtomicU32,
    /// Calls that arrived, per round of several at once.
    arrived: Mutex<HashMap<String, u32>>,
    /// The load to be reported, and how often it has been since asked for.
    wanted: AtomicU32,
    wanted_told: AtomicU32,
    /// Held while a call is answered, when only one at a time is.
    one: Mutex<()>,
}

impl Server {
    fn value(&self, flag: &str) -> Option<String> {
        self.args.iter().position(|a| a == flag).and_then(|i| self.args.get(i + 1).cloned())
    }
    fn file(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(name)).ok()
    }
}

fn append(path: &Path, line: &str) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    // One write: requests answered at once write here at the same time.
    f.write_all(format!("{line}\n").as_bytes()).unwrap();
}

fn main() {
    let dir: PathBuf = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => return eprintln!("version: 4242 (fake)"),
        Some("--help") => return println!("{HELP}"),
        _ => {}
    }
    // A test that fails half way must not leave this running for ever.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(180));
        std::process::exit(9);
    });
    append(&dir.join("starts"), &args.join(" "));
    let mut server = Server {
        dir: dir.clone(),
        args,
        key: std::env::var("LLAMA_API_KEY").unwrap_or_default(),
        calls: AtomicU32::new(0),
        working: AtomicU32::new(0),
        long: Mutex::default(),
        never_ready: false,
        busy_told: AtomicU32::new(0),
        arrived: Mutex::default(),
        wanted: AtomicU32::new(0),
        wanted_told: AtomicU32::new(0),
        one: Mutex::default(),
    };
    append(&dir.join("key"), &server.key);
    let layers = server.value("--gpu-layers").or_else(|| server.value("--n-gpu-layers"));
    // 7 layers: refuses to start. 8 layers: never gets ready.
    if layers.as_deref() == Some("7") {
        eprintln!("error: out of memory");
        std::process::exit(3);
    }
    server.never_ready = layers.as_deref() == Some("8");
    // A start with the first choices, after the first one.
    let plain = layers.is_none() && server.value("--parallel").as_deref().is_none_or(|p| p == "1");
    if plain {
        if dir.join("plain-started").exists() {
            if dir.join("break-restore").exists() {
                eprintln!("error: out of memory");
                std::process::exit(3);
            }
            server.never_ready |= dir.join("slow-restore").exists();
        }
        std::fs::write(dir.join("plain-started"), "").unwrap();
    }
    let address = format!("{}:{}", server.value("--host").unwrap(), server.value("--port").unwrap());
    let listener = TcpListener::bind(address).unwrap();
    let server = Arc::new(server);
    for conn in listener.incoming().flatten() {
        let server = server.clone();
        std::thread::spawn(move || answer(conn, &server));
    }
}

/// Speeds and times that agree with each other, as TOOL checks.
fn timings(read_n: u64, read: f64, cached: u64, written: u64, write: f64) -> String {
    format!(
        r#""timings":{{"cache_n":{cached},"prompt_n":{read_n},"prompt_ms":{},"prompt_per_second":{read},"predicted_n":{written},"predicted_ms":{},"predicted_per_second":{write}}}"#,
        read_n as f64 / read * 1000.0,
        written as f64 / write * 1000.0,
    )
}

fn chat(server: &Server, body: &str) -> String {
    let number = server.calls.fetch_add(1, SeqCst);
    server.working.fetch_add(1, SeqCst);
    let named = |name: &str| server.file(name).and_then(|v| v.trim().parse::<u32>().ok());
    append(&server.dir.join("chats"), body);
    // This call meets another request, until the measurement has read that.
    // Its watch asks again only once it has read the last answer, so with three
    // answers it has read one, also if one of them went to someone else.
    if named("busy-call") == Some(number) || server.dir.join("busy-every-call").exists() {
        server.busy_told.store(0, SeqCst);
        server.working.fetch_add(1, SeqCst);
        for _ in 0..500 {
            if server.busy_told.load(SeqCst) >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        server.working.fetch_sub(1, SeqCst);
    }
    // Held while the file is there; `hold-b` only holds a changed start, and
    // `hold-others` only what a measurement did not send.
    while server.dir.join("hold").exists()
        || (server.dir.join("hold-others").exists() && !body.contains("Note "))
        || (server.dir.join("hold-b").exists() && server.value("--parallel").as_deref() == Some("2"))
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    // Which of a round's calls this is, and which round.
    let (read_n, cached, round) = if body.contains("Name three colours.") {
        let seen = server.long.lock().unwrap().len();
        (8, 0, seen)
    } else {
        let mut long = server.long.lock().unwrap();
        match long.iter().position(|p| p == body) {
            Some(at) => (10, 990, at),
            None => {
                long.push(body.to_string());
                // `few-read`: nearly all of it came from the cache.
                let few = server.dir.join("few-read").exists();
                let (read_n, cached) = if few { (40, 960) } else { (1000, 0) };
                (read_n, cached, long.len() - 1)
            }
        }
    };
    let offset = [0.0, 4.0, 2.0][round % 3];
    // A second slot writes faster, so that a comparison can see it.
    let base = if server.value("--parallel").as_deref() == Some("2") { 118.0 } else { 100.0 };
    let (read, write) = if number == 0 { (9000.0, 900.0) } else { (1000.0 + offset, base + offset) };
    // The long prompt again: all but a little from the cache.
    let again = cached == 990;
    let cached = if again { cached - round as u64 } else { cached };
    let read_n = if again { 1000 - cached } else { read_n };
    let extra = if server.dir.join("no-timings").exists() {
        String::new()
    } else {
        format!(",{}", timings(read_n, read, cached, 20, write))
    };
    server.working.fetch_sub(1, SeqCst);
    format!(
        r#"{{"choices":[{{"message":{{"content":"red"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":{},"completion_tokens":20}}{extra}}}"#,
        read_n + cached
    )
}

/// One of several requests at once. Answered only once all of its round have
/// arrived and the server has said it is working on them, within ten seconds.
fn together(server: &Server, body: &str, conn: &mut TcpStream) -> (&'static str, String) {
    server.calls.fetch_add(1, SeqCst);
    append(&server.dir.join("chats"), body);
    // "Note <id>-<side>-l<level>-r<round><attempt>-c<call>."
    let tag = body.split("Note ").nth(1).and_then(|t| t.split('.').next()).unwrap_or("");
    let parts: Vec<&str> = tag.split('-').collect();
    let number = |i: usize| parts.get(i).and_then(|p| p.get(1..)).and_then(|p| p.parse::<u32>().ok());
    let (level, call) = (number(2).unwrap_or(1), number(4).unwrap_or(0));
    let round = tag.rsplit_once('-').map_or(tag, |(round, _)| round).to_string();
    let there = |name: &str| server.dir.join(name).exists();
    let alone = there("serial").then(|| server.one.lock().unwrap());
    // `foreign`: somebody else's request beside each of them.
    let mine = 1 + u32::from(there("foreign"));
    server.working.fetch_add(mine, SeqCst);
    {
        let mut arrived = server.arrived.lock().unwrap();
        let count = arrived.entry(round.clone()).or_insert(0);
        *count += 1;
        if alone.is_some() || *count == level {
            server.wanted_told.store(0, SeqCst);
            server.wanted.store(if alone.is_some() { 1 } else { level }, SeqCst);
        }
    }
    // `hold-level`: held while the file names this level, or nothing. A caller
    // that ends the connection meanwhile is noted in `ended`.
    let held = || server.file("hold-level").is_some_and(|h| h.trim().is_empty() || h.trim() == level.to_string());
    conn.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    while held() {
        let gone = match conn.read(&mut [0u8; 1]) {
            Ok(n) => n == 0,
            Err(e) => !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
        };
        if gone {
            server.working.fetch_sub(mine, SeqCst);
            append(&server.dir.join("ended"), tag);
            return ("200 OK", "{}".to_string());
        }
    }
    for _ in 0..500 {
        let all = alone.is_some() || server.arrived.lock().unwrap()[&round] >= level;
        if all && (there("no-load") || server.wanted_told.load(SeqCst) > 2 * level) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    server.working.fetch_sub(mine, SeqCst);
    // `fail-level`: the second of two fails.
    if there("fail-level") && level == 2 && call == 1 {
        return ("500 Internal Server Error", r#"{"error":{"message":"out of memory"}}"#.to_string());
    }
    // `few-written`: the reply ends after a few words.
    let written = if there("few-written") { 5 } else { 100 };
    // Fewer tokens a second the more are answered at once; B with Top-k more.
    let faster = if server.value("--top-k").is_some() { 1.5 } else { 1.0 };
    let write = (110.0 - 10.0 * f64::from(level) + 2.0 * f64::from(call)) * faster;
    let reply = format!(
        r#"{{"choices":[{{"message":{{"content":"red"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":30,"completion_tokens":{written}}},{}}}"#,
        timings(30, 1000.0, 0, written, write)
    );
    ("200 OK", reply)
}

fn answer(mut conn: TcpStream, server: &Server) {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head, length) = loop {
        let n = conn.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            return;
        }
        data.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&data);
        if let Some(end) = text.find("\r\n\r\n") {
            let head = text[..end].to_string();
            let length = header(&head, "content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
            break (head, end + 4 + length);
        }
    };
    while data.len() < length {
        let n = conn.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            return;
        }
        data.extend_from_slice(&chunk[..n]);
    }
    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
    let keyed = header(&head, "authorization").unwrap_or_default() == format!("Bearer {}", server.key);
    let body = String::from_utf8_lossy(&data[data.len().min(head.len() + 4)..]).to_string();
    let (status, reply) = match path.as_str() {
        "/health" if server.never_ready => ("503 Service Unavailable", "{}".to_string()),
        "/health" => ("200 OK", "{}".to_string()),
        "/props" if keyed => {
            let number = |flag: &str| server.value(flag).and_then(|v| v.parse::<u64>().ok());
            let slots = number("--parallel").unwrap_or(1);
            let per_slot = number("--ctx-size").map_or(4096, |c| c / slots);
            let total = if server.dir.join("no-slots").exists() { String::new() } else { format!(r#","total_slots":{slots}"#) };
            ("200 OK", format!(r#"{{"default_generation_settings":{{"n_ctx":{per_slot}}}{total}}}"#))
        }
        "/metrics" if keyed => {
            let working = server.working.load(SeqCst);
            let mut text = "llamacpp:predicted_tokens_seconds 12.5\nllamacpp:requests_deferred 0\n".to_string();
            if !server.dir.join("no-load").exists() {
                text.push_str(&format!("llamacpp:requests_processing {working}\n"));
            }
            // Only now: the answer built above carries what was seen.
            if working > 1 {
                server.busy_told.fetch_add(1, SeqCst);
            }
            if working >= server.wanted.load(SeqCst) && working > 0 {
                server.wanted_told.fetch_add(1, SeqCst);
            }
            ("200 OK", text)
        }
        "/v1/chat/completions" if keyed && body.contains("lighthouse keeper") => together(server, &body, &mut conn),
        "/v1/chat/completions" if keyed => ("200 OK", chat(server, &body)),
        _ => ("401 Unauthorized", "{}".to_string()),
    };
    let _ = write!(
        conn,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
    })
}
