// A stand-in for llama-server, compiled by the engine_host tests. It only
// uses std. The file `mode` next to the program picks how it misbehaves.
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const HELP: &str = "
--host HOST
--port PORT
-m, --model FNAME
-c, --ctx-size N
-ngl, --gpu-layers, --n-gpu-layers N
-np, --parallel N
-ctk, --cache-type-k TYPE
-ctv, --cache-type-v TYPE
-a, --alias STRING
-fa, --flash-attn [on|off|auto]  set Flash Attention use
-cram, --cache-ram N
--ui, --webui, --no-ui, --no-webui
-ag, --agent, -no-ag, --no-agent
--no-ui-mcp-proxy
--slots, --no-slots
--metrics
--offline
--api-key KEY (env: LLAMA_API_KEY)
-mm, --mmproj FILE
";

fn main() {
    let dir: PathBuf = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let mode = std::fs::read_to_string(dir.join("mode")).unwrap_or_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A test that fails half way must not leave this running for ever.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(180));
        std::process::exit(9);
    });
    if matches!(args.first().map(String::as_str), Some("--version" | "--help")) {
        publish_env(&dir, "probe-");
    }
    match args.first().map(String::as_str) {
        Some("--sleeper") => {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            publish(&dir.join("child-port"), &l.local_addr().unwrap().port().to_string());
            for c in l.incoming() {
                drop(c);
            }
            return;
        }
        Some("--version") => return eprintln!("version: 4242 (fake)"),
        Some("--help") => {
            let mut help = HELP.to_string();
            if mode == "noweb" {
                help = help.replace("--ui, --webui, --no-ui, --no-webui", "");
            }
            if mode == "nokeyenv" {
                help = help.replace("(env: LLAMA_API_KEY)", "");
            }
            if mode == "nocacheram" {
                help = help.replace("-cram, --cache-ram N", "");
            }
            if mode == "nommproj" {
                help = help.replace("-mm, --mmproj FILE", "");
            }
            // As builds wrote it when it was only a switch.
            if mode == "oldflash" {
                help = help.replace("[on|off|auto]  set", " enable");
            }
            // Flags TOOL must not use, listed by the program all the same.
            if mode == "allflags" {
                help.push_str(
                    "--tools LIST\n--agent\n--ui-mcp-proxy, --webui-mcp-proxy\n--mcp-config FILE\n--rpc SERVERS\n\
                     --props\n--slot-save-path PATH\n--cache-disk PATH\n--media-path PATH\n\
                     --chat-template NAME\n--chat-template-file FILE\n--mmproj FILE\n--jinja\n",
                );
            }
            if mode.starts_with("jsonl") {
                help.push_str("--log-jsonl, --no-log-jsonl\n");
            }
            return println!("{help}");
        }
        _ => {}
    }
    publish(&dir.join("argv"), &args.join("\n"));
    publish_env(&dir, "");
    let key = std::env::var("LLAMA_API_KEY").unwrap_or_default();
    if mode == "die" {
        println!("{}", "loading weights ".repeat(1000));
        println!("token in config: ghp_abcdefghijklmnopqrstuvwxyz0123456789");
        println!("key was {key}");
        println!("error: out of memory");
        eprintln!("api_keys: {key}");
        std::process::exit(3);
    }
    if mode == "jsonl-die" {
        println!("{}", entry("info", "loading weights\n"));
        println!("{}", entry("info", &format!("key was {key}\n")));
        println!("{}", entry("error", "error: out of memory\n"));
        eprintln!("a warning beside the log");
        std::process::exit(3);
    }
    let pictures = args.iter().any(|a| a == "--mmproj");
    if mode == "mmprojfails" && pictures {
        eprintln!("error: failed to load the vision model");
        std::process::exit(5);
    }
    // As llama-server says it, with no other program on the port.
    if mode == "cantbind" {
        eprintln!("main: couldn't bind HTTP server socket, hostname: 127.0.0.1, port: 1");
        std::process::exit(1);
    }
    if mode == "children" {
        std::process::Command::new(std::env::current_exe().unwrap()).arg("--sleeper").spawn().unwrap();
    }
    // Said on stderr as llama.cpp says it, then far more than TOOL keeps.
    if mode == "layers" {
        eprintln!("load_tensors: offloaded 28/40 layers to GPU");
        eprint!("{}", "loading a tensor of the model\n".repeat(1000));
    }
    if mode == "jsonl-layers" {
        println!("{}", entry("info", "load_tensors: offloaded 40/40 layers to GPU\n"));
    }
    let value = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone()).unwrap();
    let listener = TcpListener::bind(format!("{}:{}", value("--host"), value("--port"))).unwrap();
    let quit = dir.join("quit");
    std::thread::spawn(move || loop {
        if quit.exists() {
            std::process::exit(0);
        }
        std::thread::sleep(Duration::from_millis(20));
    });
    // Without the option it serves like any other build.
    let jsonl = args.iter().any(|a| a == "--log-jsonl");
    if jsonl {
        let port = listener.local_addr().unwrap().port();
        publish(&dir.join("port"), &port.to_string());
        let (dir, mode) = (dir.clone(), mode.clone());
        std::thread::spawn(move || announce(&dir, &mode, port));
    }
    for conn in listener.incoming().flatten() {
        if jsonl {
            let _ = std::fs::write(dir.join("hit"), "");
        }
        let (dir, mode, key) = (dir.clone(), mode.clone(), key.clone());
        std::thread::spawn(move || answer(conn, &dir, &mode, &key, pictures));
    }
}

/// One line of the log, as `--log-jsonl` writes it.
fn entry(level: &str, msg: &str) -> String {
    let msg = msg.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
    format!(r#"{{"type":"log","time":0,"level":"{level}","msg":"{msg}"}}"#)
}

fn listening(host: &str, port: u16) -> String {
    format!("srv  llama_server: listening on http://{host}:{port}\n")
}

/// A port that is not the server's, noting whether anything connects to it.
fn other_port(dir: &Path) -> u16 {
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = other.local_addr().unwrap().port();
    let hit = dir.join("other-hit");
    std::thread::spawn(move || {
        for _ in other.incoming() {
            let _ = std::fs::write(&hit, "");
        }
    });
    port
}

/// Writes the log lines for this mode.
fn announce(dir: &Path, mode: &str, port: u16) {
    let host = if mode == "jsonl-localhost" { "localhost" } else { "127.0.0.1" };
    let line = entry("info", &listening(host, port));
    match mode {
        "jsonl-loading" | "jsonl-mute" => {}
        // Still loading when a short deadline passes.
        "jsonl-slow" => {
            std::thread::sleep(Duration::from_secs(60));
            println!("{line}");
        }
        // The whole line but its end, then the end once the test says.
        "jsonl-split" => {
            print!("{line}");
            std::io::stdout().flush().unwrap();
            while !dir.join("say-end").exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
            println!();
        }
        // More than the kept output before the line and after it, at once.
        "jsonl-late" => {
            let other = format!("{}\n", entry("info", "loading a tensor of the model\n")).repeat(600);
            print!("{other}{line}\n{other}");
        }
        "jsonl-quoted" => {
            let words = listening("127.0.0.1", other_port(dir));
            for msg in [
                format!("srv  llama_server: an example address\n{words}"),
                format!("srv  llama_server: for example, {words}"),
                format!("\n{words}"),
                format!("{words}more\n"),
            ] {
                println!("{}", entry("info", &msg));
            }
            println!("{line}");
            println!("{}", entry("info", &words));
        }
        "jsonl-wrong" => {
            let words = listening("127.0.0.1", other_port(dir));
            eprintln!("{}", entry("info", &words));
            eprint!("{words}");
            println!("{}", entry("warn", &words));
            println!("{}", entry("info", &words).replace("\"log\"", "\"progress\""));
            print!("{words}");
        }
        _ => println!("{line}"),
    }
}

/// The variable names, and where the config folder points. No values besides.
fn publish_env(dir: &Path, prefix: &str) {
    let names: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
    publish(&dir.join(format!("{prefix}env")), &names.join("\n"));
    let config = std::env::var("XDG_CONFIG_HOME").unwrap_or_default();
    publish(&dir.join(format!("{prefix}config-home")), &config);
}

/// Write whole files, so a reader never sees half of one.
fn publish(path: &Path, text: &str) {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

fn answer(mut conn: TcpStream, dir: &Path, mode: &str, key: &str, pictures: bool) {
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
    let auth = header(&head, "authorization").unwrap_or_default();
    let keyed = auth == format!("Bearer {key}");
    let body = String::from_utf8_lossy(&data).to_string();
    let (status, extra, reply) = match path.as_str() {
        "/health" if mode == "hang" => ("503 Service Unavailable", String::new(), "{}".to_string()),
        "/health" => ("200 OK", String::new(), "{}".to_string()),
        "/props" if mode == "openkey" || (keyed && mode != "wrongkey") => {
            // A build that says nothing about pictures, or that it takes none.
            let modalities = match mode {
                "silentvision" => String::new(),
                _ => format!(r#","modalities":{{"vision":{}}}"#, pictures && mode != "novision"),
            };
            let text = format!(r#"{{"default_generation_settings":{{"n_ctx":4096}},"total_slots":2{modalities}}}"#);
            ("200 OK", String::new(), text)
        }
        "/metrics" if keyed => {
            let mut text = "llamacpp:predicted_tokens_seconds 12.5\n".to_string();
            if mode == "layers" {
                text.push_str("llamacpp:prompt_tokens_seconds 250.5\nllamacpp:requests_deferred 0\n");
            }
            ("200 OK", String::new(), text)
        }
        "/v1/chat/completions" => {
            let seen = if auth.is_empty() { "none".to_string() } else { auth.clone() };
            publish(&dir.join("chat-auth"), &seen);
            match std::fs::read_to_string(dir.join("redirect-to")) {
                Ok(to) => ("307 Temporary Redirect", format!("Location: {to}\r\n"), "{}".to_string()),
                Err(_) if body.contains("\"stream\":true") => {
                    ("200 OK", String::new(), "data: [DONE]\n\n".to_string())
                }
                Err(_) => (
                    "200 OK",
                    String::new(),
                    r#"{"choices":[{"message":{"content":"hi"}}]}"#.to_string(),
                ),
            }
        }
        // Unknown routes, as llama-server answers them when it has a key.
        _ => {
            if path.starts_with("/api/") {
                // A key seen once stays recorded.
                let file = dir.join("other-auth");
                if !auth.is_empty() {
                    publish(&file, "sent");
                } else if !file.exists() {
                    publish(&file, "none");
                }
            }
            ("401 Unauthorized", String::new(), "{}".to_string())
        }
    };
    let _ = write!(
        conn,
        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
    // Listens, says it is healthy, and then ends.
    if mode == "healthythendies" && path == "/health" {
        let _ = conn.flush();
        std::process::exit(4);
    }
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
    })
}
