use std::time::Instant;

use serde_json::Value;

use super::{api_usage::ApiUsage, served_model::served_model_of, usage_wire};

const BUFFER_LIMIT: usize = 32 * 1024 * 1024;
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallUsage {
    Known(ApiUsage),
    CostUnknown,
}

impl CallUsage {
    pub fn api_usage(self) -> Option<ApiUsage> {
        match self {
            Self::Known(usage) => Some(usage),
            Self::CostUnknown => None,
        }
    }
}

pub struct UsageRead {
    pub usage: CallUsage,
    pub served_model: Option<String>,
    pub finish_reason_error: bool,
    pub bytes_relayed: usize,
    pub last_byte_at: Option<Instant>,
}

#[derive(Default)]
struct ObservedFrames {
    usage: Option<ApiUsage>,
    served_model: Option<String>,
    finish_reason_error: bool,
}

impl ObservedFrames {
    fn read(&mut self, frame: &Value) {
        if let Some(usage) = usage_wire::from_envelope(frame) {
            self.usage = Some(
                self.usage
                    .map_or(usage, |prior| usage_wire::merge(prior, usage)),
            );
        }
        if let Some(model) = served_model_of(frame)
            .or_else(|| frame.get("message").and_then(served_model_of))
            .or_else(|| frame.get("response").and_then(served_model_of))
        {
            self.served_model = Some(model);
        }
        self.finish_reason_error |=
            frame
                .get("choices")
                .and_then(Value::as_array)
                .is_some_and(|choices| {
                    choices.iter().any(|choice| {
                        choice.get("finish_reason").and_then(Value::as_str) == Some("error")
                    })
                });
    }

    fn read_json_bytes(&mut self, bytes: &[u8]) {
        match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Array(frames)) => {
                for frame in &frames {
                    self.read(frame);
                }
            }
            Ok(frame) => self.read(&frame),
            Err(_) => {}
        }
    }
}

// A discarded JSON body stays discarded. A discarded SSE line resets at its newline.
fn append(buffer: &mut Option<Vec<u8>>, bytes: &[u8]) {
    if let Some(pending) = buffer {
        if bytes.len() <= BUFFER_LIMIT - pending.len() {
            pending.extend_from_slice(bytes);
        } else {
            *buffer = None;
        }
    }
}

struct SseState {
    line: Option<Vec<u8>>,
    event: Option<Vec<u8>>,
    has_data: bool,
    after_cr: bool,
}

impl Default for SseState {
    fn default() -> Self {
        Self {
            line: Some(Vec::new()),
            event: Some(Vec::new()),
            has_data: false,
            after_cr: false,
        }
    }
}

impl SseState {
    fn flush_event(&mut self, observed: &mut ObservedFrames) {
        if self.has_data {
            if let Some(data) = &self.event {
                if let Ok(frame) = serde_json::from_slice::<Value>(data) {
                    observed.read(&frame);
                }
            }
        }
        if let Some(event) = &mut self.event {
            event.clear();
        } else {
            self.event = Some(Vec::new());
        }
        self.has_data = false;
    }

    fn finish_line(&mut self, observed: &mut ObservedFrames) {
        let Some(line) = self.line.as_mut() else {
            self.line = Some(Vec::new());
            self.event = Some(Vec::new());
            self.has_data = false;
            return;
        };
        if line.is_empty() {
            self.flush_event(observed);
            return;
        }
        if let Some(data) = line.strip_prefix(b"data:") {
            let data = data.strip_prefix(b" ").unwrap_or(data);
            if self.has_data {
                append(&mut self.event, b"\n");
            }
            append(&mut self.event, data);
            self.has_data = true;
        }
        line.clear();
    }
}

enum Body {
    Detect { bom_bytes: usize },
    Json(Option<Vec<u8>>),
    Sse(SseState),
}

impl Default for Body {
    fn default() -> Self {
        Self::Detect { bom_bytes: 0 }
    }
}

#[derive(Default)]
pub struct UsageReader {
    body: Body,
    observed: ObservedFrames,
    bytes_relayed: usize,
    last_byte_at: Option<Instant>,
}

impl UsageReader {
    /// Parse a reply the transport has already buffered in full, without copying
    /// or capping JSON bodies at the streaming buffer limit.
    pub fn read_complete(reply: &[u8]) -> UsageRead {
        let trimmed = reply.strip_prefix(UTF8_BOM).unwrap_or(reply);
        let first = trimmed.iter().position(|byte| !byte.is_ascii_whitespace());
        if let Some(first) = first.filter(|&i| matches!(trimmed[i], b'{' | b'[')) {
            let mut observed = ObservedFrames::default();
            observed.read_json_bytes(&trimmed[first..]);
            return UsageRead {
                usage: observed
                    .usage
                    .filter(|u| u.input_tokens > 0)
                    .map_or(CallUsage::CostUnknown, CallUsage::Known),
                served_model: observed.served_model,
                finish_reason_error: observed.finish_reason_error,
                bytes_relayed: reply.len(),
                last_byte_at: (!reply.is_empty()).then(Instant::now),
            };
        }
        let mut reader = Self::default();
        reader.read(reply);
        reader.finish()
    }

    pub fn read(&mut self, mut chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.bytes_relayed = self.bytes_relayed.saturating_add(chunk.len());
        self.last_byte_at = Some(Instant::now());
        if let Body::Detect { bom_bytes } = &mut self.body {
            let remaining = &UTF8_BOM[*bom_bytes..];
            let n = remaining.len().min(chunk.len());
            if chunk[..n] == remaining[..n] {
                *bom_bytes += n;
                chunk = &chunk[n..];
            }
            if chunk.is_empty() {
                return;
            }
            *bom_bytes = UTF8_BOM.len();
            let Some(first) = chunk.iter().position(|byte| !byte.is_ascii_whitespace()) else {
                return;
            };
            chunk = &chunk[first..];
            self.body = match chunk[0] {
                b'{' | b'[' => Body::Json(Some(Vec::new())),
                _ => Body::Sse(SseState::default()),
            };
        }
        match &mut self.body {
            Body::Detect { .. } => unreachable!("body format is decided"),
            Body::Json(pending) => append(pending, chunk),
            Body::Sse(sse) => {
                for mut part in chunk.split_inclusive(|byte| matches!(byte, b'\r' | b'\n')) {
                    if sse.after_cr {
                        sse.after_cr = false;
                        if part == b"\n" {
                            continue;
                        }
                    }
                    match part.last() {
                        Some(b'\r') => {
                            part = &part[..part.len() - 1];
                            append(&mut sse.line, part);
                            sse.finish_line(&mut self.observed);
                            sse.after_cr = true;
                        }
                        Some(b'\n') => {
                            part = &part[..part.len() - 1];
                            append(&mut sse.line, part);
                            sse.finish_line(&mut self.observed);
                        }
                        _ => append(&mut sse.line, part),
                    }
                }
            }
        }
    }

    pub fn finish(mut self) -> UsageRead {
        match &mut self.body {
            Body::Sse(sse) => {
                if sse.line.as_ref().is_some_and(|line| !line.is_empty()) {
                    sse.finish_line(&mut self.observed);
                }
                sse.flush_event(&mut self.observed);
            }
            Body::Json(Some(pending)) => self.observed.read_json_bytes(pending),
            _ => {}
        }
        UsageRead {
            usage: self
                .observed
                .usage
                .filter(|u| u.input_tokens > 0)
                .map_or(CallUsage::CostUnknown, CallUsage::Known),
            served_model: self.observed.served_model,
            finish_reason_error: self.observed.finish_reason_error,
            bytes_relayed: self.bytes_relayed,
            last_byte_at: self.last_byte_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(chunks: &[&[u8]]) -> UsageRead {
        let mut reader = UsageReader::default();
        for chunk in chunks {
            reader.read(chunk);
        }
        reader.finish()
    }

    fn assert_counts(outcome: CallUsage, input: u32, output: u32) {
        let CallUsage::Known(usage) = outcome else {
            panic!("expected usage, got {outcome:?}");
        };
        assert_eq!((usage.input_tokens, usage.output_tokens), (input, output));
    }

    #[test]
    fn usage_from_split_sse_with_or_without_a_bom_and_crlf() {
        for (bom, newline) in [("", "\n"), ("\u{feff}", "\r\n")] {
            let body = format!(
                "{bom}  {newline}: heartbeat{newline}{newline}\
                 data: {{\"message\":{{\"model\":\"served\",\"usage\":{{\"input_tokens\":21}}}}}}{newline}{newline}\
                 data: {{\"usage\":{{\"output_tokens\":8}}}}"
            );
            let chunks: Vec<_> = body.as_bytes().chunks(1).collect();
            let capture = read(&chunks);
            assert_counts(capture.usage, 21, 8);
            assert_eq!(capture.served_model.as_deref(), Some("served"));
            assert_eq!(capture.bytes_relayed, body.len());
            assert!(capture.last_byte_at.is_some());
            assert!(!capture.finish_reason_error);
        }
    }

    #[test]
    fn usage_from_nested_responses_frames_and_finish_reason() {
        let capture = read(&[
            b"event: response.completed\ndata: {\"response\":{\"model\":\"served\",\"usage\":{\"input_tokens\":22,\"output_tokens\":10}}}\n\n",
            b"data: {\"choices\":[{\"finish_reason\":\"error\"}]}\n\ndata: [DONE]\n\n",
        ]);
        assert_counts(capture.usage, 22, 10);
        assert_eq!(capture.served_model.as_deref(), Some("served"));
        assert!(capture.finish_reason_error);
    }

    #[test]
    fn usage_from_a_json_object_or_array() {
        let single = read(&[
            b"\xef\xbb",
            b"\xbf\r\n  ",
            br#"{"model":"served","usage":{"prompt_tokens":12,"completion_tokens":5}}"#,
        ]);
        assert_counts(single.usage, 12, 5);
        assert_eq!(single.served_model.as_deref(), Some("served"));
        let array = read(&[
            br#"[{"modelVersion":"served","usageMetadata":{"promptTokenCount":15}},"#,
            br#"{"usageMetadata":{"candidatesTokenCount":6}},{}]"#,
        ]);
        assert_counts(array.usage, 15, 6);
        assert_eq!(array.served_model.as_deref(), Some("served"));
    }

    #[test]
    fn usage_is_unknown_when_the_answer_has_no_usage() {
        for body in [
            b"".as_slice(),
            b"\xef\xbb\xbf \n",
            b"data: {\"choices\":[]}\n\ndata: [DONE]\n\n",
            br#"{"usage":null}"#,
            br#"[{"usage":{}}]"#,
            br#"{"usage":{"output_tokens":10}}"#,
        ] {
            let capture = read(&[body]);
            assert_eq!(capture.usage, CallUsage::CostUnknown);
            assert_eq!(capture.bytes_relayed, body.len());
            assert_eq!(capture.last_byte_at.is_some(), !body.is_empty());
        }
    }

    #[test]
    fn usage_bounds_parsing_without_losing_the_next_sse_line() {
        let oversized = vec![b' '; BUFFER_LIMIT];
        let json = read(&[b"{", &oversized, br#""usage":{"input_tokens":7}}"#]);
        assert_eq!(json.usage, CallUsage::CostUnknown);
        assert!(json.bytes_relayed > BUFFER_LIMIT);

        let sse = read(&[
            b"data: ",
            &oversized,
            b"\ndata: {\"usage\":{\"input_tokens\":7,\"output_tokens\":1}}\n",
        ]);
        assert_counts(sse.usage, 7, 1);
        assert!(sse.bytes_relayed > BUFFER_LIMIT);
    }

    #[test]
    fn usage_from_multiline_sse_data_events() {
        for newline in ["\n", "\r\n"] {
            let body = format!(
                "data: {{\"model\":\"served\",{newline}\
                 data: \"usage\":{{\"input_tokens\":33,\"output_tokens\":9}}}}{newline}{newline}"
            );
            let chunks: Vec<_> = body.as_bytes().chunks(3).collect();
            let capture = read(&chunks);
            assert_counts(capture.usage, 33, 9);
            assert_eq!(capture.served_model.as_deref(), Some("served"));
        }
    }

    #[test]
    fn read_complete_parses_json_larger_than_streaming_buffer_limit() {
        let mut body = Vec::with_capacity(BUFFER_LIMIT + 128);
        body.extend_from_slice(b"{");
        body.resize(BUFFER_LIMIT + 64, b' ');
        body.extend_from_slice(
            br#""model":"gpt-image-1","usage":{"input_tokens":14,"output_tokens":2}}"#,
        );
        let capture = UsageReader::read_complete(&body);
        assert_counts(capture.usage, 14, 2);
        assert_eq!(capture.served_model.as_deref(), Some("gpt-image-1"));
    }
}
