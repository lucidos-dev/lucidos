use crate::llm::provider::LlmResponse;

pub use lucidos_events::llm::prefill::{
    cannot_prefill, BeatShape, PrefillBody, PrefillPair, ReplyShape,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub struct TurnRoute<'a> {
    pub wire_model: &'a str,
    pub reasoning_effort: Option<&'a str>,
    pub betas: &'a [&'static str],
}

#[derive(Debug, PartialEq)]
pub enum StableEnd {
    Part { item: usize, part: usize },
    Placeholder { keep: usize },
}

pub trait CutItem {
    fn role(&self) -> Option<&str>;
    fn content_mut(&mut self) -> Option<&mut serde_json::Value>;
    fn placeholder() -> Self;
}

impl CutItem for super::anthropic_wire::ClaudeMessage {
    fn role(&self) -> Option<&str> {
        Some(&self.role)
    }

    fn content_mut(&mut self) -> Option<&mut serde_json::Value> {
        Some(&mut self.content)
    }

    fn placeholder() -> Self {
        Self {
            role: "user".into(),
            content: serde_json::Value::String(".".into()),
            cache_anchor: None,
        }
    }
}

impl CutItem for serde_json::Value {
    fn role(&self) -> Option<&str> {
        self.get("role").and_then(serde_json::Value::as_str)
    }

    fn content_mut(&mut self) -> Option<&mut serde_json::Value> {
        self.get_mut("content")
    }

    fn placeholder() -> Self {
        serde_json::json!({"role": "user", "content": "."})
    }
}

pub fn pair_of<R, I>(
    request: &R,
    items: impl Fn(&mut R) -> Option<&mut Vec<I>>,
    end: StableEnd,
    shape: BeatShape,
    route: TurnRoute<'_>,
) -> Option<PrefillPair>
where
    R: Clone + serde::Serialize,
    I: CutItem,
{
    let closing = |items: &mut Vec<I>| match &shape.closing_part {
        Some(part) => append_part(items, part),
        None => Some(()),
    };
    let mut whole = request.clone();
    closing(items(&mut whole)?)?;
    let whole = serde_json::to_vec(&whole).ok()?;
    let mut stable = request.clone();
    let list = items(&mut stable)?;
    cut(list, end);
    closing(list)?;
    let stable = serde_json::to_vec(&stable).ok()?;
    let body = |bytes: Vec<u8>| PrefillBody {
        provider: None,
        model: route.wire_model.to_string(),
        reasoning_effort: route.reasoning_effort.map(str::to_string),
        stable_prefix_fingerprint: None,
        output_cap: shape.output_cap,
        reply: shape.reply,
        wire_model: route.wire_model.to_string(),
        betas: route.betas.to_vec(),
        body: bytes.into(),
    };
    Some(PrefillPair {
        stable: body(stable),
        whole: body(whole),
    })
}

fn cut<I: CutItem>(items: &mut Vec<I>, end: StableEnd) {
    match end {
        StableEnd::Part { item, part } => {
            items.truncate(item + 1);
            if let Some(parts) = items
                .get_mut(item)
                .and_then(CutItem::content_mut)
                .and_then(serde_json::Value::as_array_mut)
            {
                parts.truncate(part + 1);
            }
        }
        StableEnd::Placeholder { keep } => {
            items.truncate(keep);
            items.push(I::placeholder());
        }
    }
}

fn append_part<I: CutItem>(items: &mut [I], part: &serde_json::Value) -> Option<()> {
    let last = items.last_mut()?;
    if last.role() != Some("user") {
        return None;
    }
    match last.content_mut()? {
        serde_json::Value::Array(parts) => parts.push(part.clone()),
        content => {
            let text = serde_json::json!({"type": "text", "text": content.take()});
            *content = serde_json::Value::Array(vec![text, part.clone()]);
        }
    }
    Some(())
}

pub(crate) fn reply_usage(reply: &serde_json::Value) -> Result<LlmResponse, BoxError> {
    let usage = crate::llm::usage_wire::from_json(reply)
        .ok_or("the prefill reply carried no usage block")?;
    let text = |key: &str| reply.get(key).and_then(|v| v.as_str()).map(str::to_string);
    Ok(LlmResponse {
        usage: Some(usage),
        stop_reason: text("stop_reason"),
        served_model: text("model"),
        ..LlmResponse::default()
    })
}

const PREFILL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// INVARIANT: Send one prefill, once. A refused beat is not retried: the next tick
/// decides afresh. `label` names the provider in the error.
///
/// A [`ReplyShape::MessageStart`] beat streams like the turn did. This reads
/// until `message_start` and drops the response, so it reads no content block.
pub async fn send(
    builder: reqwest::RequestBuilder,
    body: &PrefillBody,
    label: &str,
) -> Result<LlmResponse, BoxError> {
    use crate::llm::call_trace::{self, CallFailure};
    call_trace::attempt_began();
    let response = builder
        .header("Content-Type", "application/json")
        .timeout(PREFILL_TIMEOUT)
        .body(body.body.to_vec())
        .send()
        .await
        .inspect_err(|error| {
            call_trace::transport_failed(if error.is_timeout() {
                CallFailure::Timeout
            } else {
                CallFailure::Connection
            });
        })?;
    let status = response.status();
    let request_id = response
        .headers()
        .get("request-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    call_trace::response_received(status.as_u16(), request_id.as_deref());
    if !status.is_success() {
        let headers = response.headers().clone();
        let reply = response.text().await?;
        if let Some(provider) = body.provider {
            if let Some(cap) =
                crate::llm::metered::http_spend_cap(provider, status.as_u16(), &headers, &reply)
                    .await
            {
                return Err(cap.into());
            }
        }
        if PrefillRefused::is_refusal(status.as_u16()) {
            return Err(Box::new(PrefillRefused::new(format!(
                "{label} refused the prefill ({status}): {reply}"
            ))));
        }
        return Err(format!("{label} could not serve the prefill ({status}): {reply}").into());
    }
    let message = match body.reply {
        ReplyShape::Json => serde_json::from_str(&response.text().await?)?,
        ReplyShape::MessageStart => message_start(response).await?,
    };
    reply_usage(&message)
}

async fn message_start(response: reqwest::Response) -> Result<serde_json::Value, BoxError> {
    use futures::StreamExt;
    let mut stream = response.bytes_stream();
    let mut pending = Vec::new();
    while let Some(chunk) = stream.next().await {
        pending.extend_from_slice(&chunk?);
        while let Some(end) = pending.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim_end().strip_prefix("data: ") else {
                continue;
            };
            let mut event: serde_json::Value = serde_json::from_str(data)?;
            match event["type"].as_str() {
                Some("message_start") => return Ok(event["message"].take()),
                Some("error") => return Err(format!("the prefill stream failed: {data}").into()),
                _ => {}
            }
        }
    }
    Err("the prefill stream ended before message_start".into())
}

#[derive(Debug)]
pub struct PrefillRefused {
    message: String,
}

impl PrefillRefused {
    pub fn new(message: String) -> Self {
        Self { message }
    }

    fn is_refusal(status: u16) -> bool {
        (400..500).contains(&status) && status != 408 && status != 429
    }
}

impl std::fmt::Display for PrefillRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PrefillRefused {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::ProviderKind;

    async fn read_request_headers(stream: &mut tokio::net::TcpStream) {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
    }

    #[tokio::test]
    async fn billing_refusals_from_prefill_preserve_the_provider_and_reset() {
        use tokio::io::AsyncWriteExt;
        for (status, reply) in [
            (402u16, "Payment required"),
            (
                429u16,
                r#"{"error":{"type":"billing_error","message":"spent"}}"#,
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                if let Ok((mut stream, _)) = listener.accept().await {
                    read_request_headers(&mut stream).await;
                    let response = format!(
                        "HTTP/1.1 {status} Error\r\nretry-after: 60\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                }
            });
            let mut body = streamed_body();
            body.provider = Some(ProviderKind::ClaudeGateway);
            let before = chrono::Utc::now();
            let error = send(
                reqwest::Client::new().post(format!("http://{address}")),
                &body,
                "Claude gateway",
            )
            .await
            .unwrap_err();
            let cap = error
                .downcast_ref::<crate::llm::spend_cap::SpendCapReached>()
                .expect("a billing refusal keeps its typed error");
            assert_eq!(cap.provider, ProviderKind::ClaudeGateway);
            assert!(cap.resets_at.unwrap() >= before + chrono::Duration::seconds(60));
            assert!(!error.is::<PrefillRefused>());
            server.abort();
        }
    }

    #[test]
    fn a_reply_reads_its_usage_and_never_its_stop_reason_as_failure() {
        let reply = serde_json::json!({
            "model": "claude-opus-5-5",
            "stop_reason": "refusal",
            "content": [],
            "usage": {
                "input_tokens": 3,
                "cache_read_input_tokens": 90_000,
                "cache_creation_input_tokens": 0,
                "output_tokens": 0
            }
        });
        let beat = reply_usage(&reply).expect("a usage block");
        let usage = beat.usage.expect("the usage");
        assert_eq!(usage.input_tokens, 90_003);
        assert_eq!(usage.cache_read_tokens, 90_000);
        assert_eq!(usage.cache_creation_tokens, 0);
        assert_eq!(usage.output_tokens, 0);
        assert_eq!(beat.stop_reason.as_deref(), Some("refusal"));
        assert_eq!(beat.served_model.as_deref(), Some("claude-opus-5-5"));
    }

    #[test]
    fn a_beat_keeps_the_write_split() {
        let reply = serde_json::json!({
            "usage": {
                "input_tokens": 3,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 4_000,
                "cache_creation": {"ephemeral_1h_input_tokens": 4_000},
                "output_tokens": 0
            }
        });
        let response = reply_usage(&reply).expect("a usage block");
        let usage = response.usage.expect("usage");
        assert_eq!(usage.cache_creation_1h_tokens, Some(4_000));
    }

    #[test]
    fn a_reply_with_no_usage_block_is_a_failed_beat() {
        let reply = serde_json::json!({"stop_reason": "content_filter"});
        assert!(reply_usage(&reply).is_err());
    }

    #[test]
    fn only_a_lasting_4xx_is_a_refusal() {
        for status in [400, 401, 403, 404, 422] {
            assert!(PrefillRefused::is_refusal(status), "{status}");
        }
        for status in [200, 408, 429, 500, 529] {
            assert!(!PrefillRefused::is_refusal(status), "{status}");
        }
    }

    const START: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-test\",\"stop_reason\":null,\"usage\":{\"input_tokens\":2,\"cache_read_input_tokens\":500,\"cache_creation_input_tokens\":0,\"output_tokens\":1}}}\n\n";

    fn streamed_body() -> PrefillBody {
        PrefillBody {
            provider: None,
            model: "m".into(),
            reasoning_effort: None,
            stable_prefix_fingerprint: None,
            output_cap: None,
            reply: ReplyShape::MessageStart,
            wire_model: "m".into(),
            betas: Vec::new(),
            body: std::sync::Arc::from(&b"{}"[..]),
        }
    }

    async fn serve_then_stall(chunks: Vec<&'static str>) -> String {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                read_request_headers(&mut stream).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n",
                    )
                    .await;
                for chunk in chunks {
                    let frame = format!("{:x}\r\n{chunk}\r\n", chunk.len());
                    let _ = stream.write_all(frame.as_bytes()).await;
                    let _ = stream.flush().await;
                }
                futures::future::pending::<()>().await;
            }
        });
        format!("http://{addr}/")
    }

    async fn beat_to(url: &str) -> Result<LlmResponse, BoxError> {
        send(reqwest::Client::new().post(url), &streamed_body(), "Test").await
    }

    #[tokio::test]
    async fn a_beat_hangs_up_at_message_start() {
        let url = serve_then_stall(vec!["event: ping\ndata: {\"type\":\"ping\"}\n\n", START]).await;
        let beat = tokio::time::timeout(std::time::Duration::from_secs(10), beat_to(&url))
            .await
            .expect("the beat does not wait for the answer")
            .expect("message_start carries the usage");
        assert_eq!(beat.usage.map(|u| u.cache_read_tokens), Some(500));
        assert_eq!(beat.served_model.as_deref(), Some("claude-test"));
    }

    #[tokio::test]
    async fn an_error_event_before_message_start_is_a_failed_beat() {
        let url = serve_then_stall(vec![
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n",
            START,
        ])
        .await;
        let error = beat_to(&url)
            .await
            .expect_err("an error event fails the beat");
        assert!(error.to_string().contains("overloaded_error"), "{error}");
    }

    #[tokio::test]
    async fn a_stream_with_no_message_start_is_a_failed_beat() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                read_request_headers(&mut stream).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
                let _ = stream.shutdown().await;
            }
        });
        let error = beat_to(&format!("http://{addr}/"))
            .await
            .expect_err("an empty stream fails the beat");
        assert!(error.to_string().contains("message_start"), "{error}");
    }

    #[test]
    fn debug_never_prints_the_body() {
        let body = PrefillBody {
            provider: None,
            model: "m".into(),
            reasoning_effort: None,
            stable_prefix_fingerprint: None,
            output_cap: Some(0),
            reply: ReplyShape::Json,
            wire_model: "m".into(),
            betas: Vec::new(),
            body: std::sync::Arc::from(&b"{\"secret\":1}"[..]),
        };
        let printed = format!("{body:?}");
        assert!(!printed.contains("secret"), "{printed}");
        assert!(printed.contains("bytes: 12"), "{printed}");
    }
}
