// A stand-in for llama-server, compiled by the engine_measure tests. It only
// uses std. Files next to the program steer it.
use std::io::{Read, Write};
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
    writeln!(f, "{line}").unwrap();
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
fn timings(read_n: u64, read: f64, cached: u64, write: f64) -> String {
    let written = 20u64;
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
        format!(",{}", timings(read_n, read, cached, write))
    };
    server.working.fetch_sub(1, SeqCst);
    format!(
        r#"{{"choices":[{{"message":{{"content":"red"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":{},"completion_tokens":20}}{extra}}}"#,
        read_n + cached
    )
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
            ("200 OK", format!(r#"{{"default_generation_settings":{{"n_ctx":{per_slot}}},"total_slots":{slots}}}"#))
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
            ("200 OK", text)
        }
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
