//! A scripted OpenAI-style server on loopback. It records every request.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub struct Reply {
    pub status: u16,
    pub location: Option<String>,
    pub body: Value,
}

impl Reply {
    pub fn text(text: &str) -> Reply {
        Reply::message(json!({"role": "assistant", "content": text}), "stop")
    }

    pub fn tool_call(id: &str, name: &str, arguments: &str) -> Reply {
        Reply::message(
            json!({"role": "assistant", "content": null, "tool_calls": [{
                "id": id, "type": "function",
                "function": {"name": name, "arguments": arguments}
            }]}),
            "tool_calls",
        )
    }

    pub fn error(status: u16, code: &str, message: &str) -> Reply {
        Reply {
            status,
            location: None,
            body: json!({"error": {"code": code, "message": message}}),
        }
    }

    pub fn redirect(location: String) -> Reply {
        Reply {
            status: 307,
            location: Some(location),
            body: json!({}),
        }
    }

    fn message(message: Value, finish: &str) -> Reply {
        Reply {
            status: 200,
            location: None,
            body: json!({
                "id": "spike", "object": "chat.completion", "created": 0, "model": "spike-model",
                "choices": [{"index": 0, "message": message, "finish_reason": finish}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }),
        }
    }
}

pub struct Fake {
    pub base: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    /// `script` gets the zero-based request number and the raw request body.
    pub async fn start(
        script: impl Fn(usize, &str) -> Reply + Send + Sync + 'static,
    ) -> anyhow::Result<Fake> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut data = Vec::new();
                let mut chunk = [0u8; 8192];
                let body = loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    data.extend_from_slice(&chunk[..n]);
                    let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                    let length: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if data.len() >= end + 4 + length {
                        break Some(String::from_utf8_lossy(&data[end + 4..]).into_owned());
                    }
                };
                let Some(body) = body else { continue };
                let index = {
                    let mut log = log.lock().unwrap();
                    log.push(body.clone());
                    log.len() - 1
                };
                let reply = script(index, &body);
                let payload = reply.body.to_string();
                let location = reply
                    .location
                    .map(|l| format!("location: {l}\r\n"))
                    .unwrap_or_default();
                let response = format!(
                    "HTTP/1.1 {} X\r\ncontent-type: application/json\r\n{location}content-length: {}\r\nconnection: close\r\n\r\n{payload}",
                    reply.status,
                    payload.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        Ok(Fake { base, seen })
    }

    pub fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    pub fn messages(&self, index: usize) -> Vec<Value> {
        let body: Value = serde_json::from_str(&self.requests()[index]).expect("JSON body");
        body["messages"].as_array().expect("messages").clone()
    }
}
