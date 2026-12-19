use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

#[derive(Clone, Debug)]
pub enum ScriptedReply {
    Text(String),
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    DelayedText {
        delay_ms: u64,
        text: String,
    },
}

#[derive(Debug, Default)]
pub struct RecordedRequest {
    pub path: String,
    pub body: Value,
}

#[derive(Default)]
struct ServerState {
    replies: VecDeque<ScriptedReply>,
    requests: Vec<RecordedRequest>,
}

#[derive(Clone)]
pub struct MockLlmServer {
    addr: SocketAddr,
    state: Arc<Mutex<ServerState>>,
    request_notify: Arc<Notify>,
}

impl MockLlmServer {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let addr = listener.local_addr().expect("local addr");
        let state = Arc::new(Mutex::new(ServerState::default()));
        let request_notify = Arc::new(Notify::new());
        let bg_state = state.clone();
        let bg_notify = request_notify.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let s = bg_state.clone();
                let n = bg_notify.clone();
                tokio::spawn(async move {
                    let _ = handle_conn(stream, s, n).await;
                });
            }
        });
        Self {
            addr,
            state,
            request_notify,
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    pub fn push_reply(&self, reply: ScriptedReply) {
        self.state.lock().unwrap().replies.push_back(reply);
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .map(|r| RecordedRequest {
                path: r.path.clone(),
                body: r.body.clone(),
            })
            .collect()
    }

    pub fn clear(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.replies.clear();
        guard.requests.clear();
    }

    pub async fn wait_for_requests(&self, count: usize) {
        loop {
            if self.state.lock().unwrap().requests.len() >= count {
                return;
            }
            self.request_notify.notified().await;
        }
    }
}

async fn handle_conn(
    mut stream: TcpStream,
    state: Arc<Mutex<ServerState>>,
    notify: Arc<Notify>,
) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let first_line = header_str.lines().next().unwrap_or("");
    let path = first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();

    let content_length: usize = header_str
        .lines()
        .find_map(|line| {
            let lower = line.to_ascii_lowercase();
            lower
                .strip_prefix("content-length:")
                .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(0);

    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }

    let body_bytes = &buf[header_end..buf.len().min(header_end + content_length)];
    let body: Value = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);
    let wants_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let reply = {
        let mut guard = state.lock().unwrap();
        guard.requests.push(RecordedRequest { path, body });
        guard
            .replies
            .pop_front()
            .unwrap_or_else(|| ScriptedReply::Text("OK".to_string()))
    };
    notify.notify_waiters();

    if let ScriptedReply::DelayedText { delay_ms, .. } = &reply {
        tokio::time::sleep(std::time::Duration::from_millis(*delay_ms)).await;
    }

    if wants_stream {
        let sse = build_sse(&reply);
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse.len(),
            sse
        );
        stream.write_all(resp.as_bytes()).await?;
    } else {
        let payload = build_json(&reply).to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            payload.len(),
            payload
        );
        stream.write_all(resp.as_bytes()).await?;
    }
    stream.flush().await?;
    Ok(())
}

fn build_sse(reply: &ScriptedReply) -> String {
    let mut out = String::new();
    match reply {
        ScriptedReply::Text(text) | ScriptedReply::DelayedText { text, .. } => {
            let chunk1 = json!({
                "id": "chatcmpl-mock-1",
                "object": "chat.completion.chunk",
                "created": 1_700_000_000,
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "delta": { "role": "assistant", "content": text },
                    "finish_reason": Value::Null
                }]
            });
            let chunk2 = json!({
                "id": "chatcmpl-mock-1",
                "object": "chat.completion.chunk",
                "created": 1_700_000_000,
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "delta": {},
                    "finish_reason": "stop"
                }],
                "usage": {
                    "prompt_tokens": 120,
                    "completion_tokens": 15,
                    "total_tokens": 135
                }
            });
            out.push_str(&format!("data: {chunk1}\n\n"));
            out.push_str(&format!("data: {chunk2}\n\n"));
            out.push_str("data: [DONE]\n\n");
        }
        ScriptedReply::ToolCall {
            id,
            name,
            arguments,
        } => {
            let chunk1 = json!({
                "id": "chatcmpl-mock-tool",
                "object": "chat.completion.chunk",
                "created": 1_700_000_000,
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "delta": {
                        "role": "assistant",
                        "tool_calls": [{
                            "index": 0,
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": arguments.to_string()
                            }
                        }]
                    },
                    "finish_reason": Value::Null
                }]
            });
            let chunk2 = json!({
                "id": "chatcmpl-mock-tool",
                "object": "chat.completion.chunk",
                "created": 1_700_000_000,
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "delta": {},
                    "finish_reason": "tool_calls"
                }],
                "usage": {
                    "prompt_tokens": 140,
                    "completion_tokens": 25,
                    "total_tokens": 165
                }
            });
            out.push_str(&format!("data: {chunk1}\n\n"));
            out.push_str(&format!("data: {chunk2}\n\n"));
            out.push_str("data: [DONE]\n\n");
        }
    }
    out
}

fn build_json(reply: &ScriptedReply) -> Value {
    match reply {
        ScriptedReply::Text(text) | ScriptedReply::DelayedText { text, .. } => json!({
            "id": "chatcmpl-mock-1",
            "object": "chat.completion",
            "created": 1_700_000_000,
            "model": "mock-model",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": text },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 120,
                "completion_tokens": 15,
                "total_tokens": 135
            }
        }),
        ScriptedReply::ToolCall {
            id,
            name,
            arguments,
        } => json!({
            "id": "chatcmpl-mock-tool",
            "object": "chat.completion",
            "created": 1_700_000_000,
            "model": "mock-model",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": Value::Null,
                    "tool_calls": [{
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": arguments.to_string()
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {
                "prompt_tokens": 140,
                "completion_tokens": 25,
                "total_tokens": 165
            }
        }),
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
