use futures::{Stream, StreamExt};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

use super::responses::{http_failure_step, HttpFailureStep};
use super::{OpenAiProvider, CHUNK_TIMEOUT_SECS};
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::llm::chatgpt_plan::ChatGptPlanError;
use crate::llm::metered::CallToken;
use crate::llm::provider::{Message, MessageContent};
use crate::llm::web_search::{SearchAnswer, WebSearchResult, SEARCH_SYSTEM_PROMPT};
use crate::llm::{ModelSelection, ProviderKind};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

impl OpenAiProvider {
    pub(super) fn build_plan_search_body(&self, model: &str, query: &str) -> Value {
        let messages = [Message {
            role: "user".into(),
            content: MessageContent::Text(query.into()),
        }];
        let mut body = self.build_responses_body(
            model,
            &messages,
            &[],
            Some(SEARCH_SYSTEM_PROMPT),
            &ModelSelection::default(),
        );
        body["tools"] = json!([{"type": "web_search"}]);
        body
    }

    pub(crate) async fn search_plan(
        &self,
        model: &str,
        query: &str,
        max_results: usize,
        _call: CallToken,
    ) -> Result<WebSearchResult, BoxError> {
        let tokens = self
            .plan_tokens()
            .ok_or("ChatGPT plan search requires a plan endpoint")?;
        crate::llm::metered::check_provider(ProviderKind::ChatGptPlan).await?;
        let mut bearer = self
            .plan_bearer(model)
            .await?
            .ok_or("missing plan bearer")?;
        let body = self.build_plan_search_body(model, query);
        let mut refreshed = false;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let request = self
                .apply_headers(
                    self.streaming_client.post(&self.responses_url),
                    Some(&bearer),
                )
                .json(&body);
            let response =
                match crate::llm::send_streaming_request(request, model, attempt, None).await {
                    crate::llm::StreamSend::Got(response) => response,
                    crate::llm::StreamSend::Retry => continue,
                    crate::llm::StreamSend::Failed(error) => return Err(error),
                };
            let status = response.status();
            if !status.is_success() {
                let request_id = crate::llm::call_trace::request_id_of(response.headers());
                let error_headers = response.headers().clone();
                let error_body =
                    tokio::time::timeout(Duration::from_secs(CHUNK_TIMEOUT_SECS), response.text())
                        .await??;
                if let Some(cap) = crate::llm::metered::http_spend_cap(
                    ProviderKind::ChatGptPlan,
                    status.as_u16(),
                    &error_headers,
                    &error_body,
                )
                .await
                {
                    return Err(cap.into());
                }
                let plan_error =
                    ChatGptPlanError::from_http(status.as_u16(), &error_body, request_id);
                match http_failure_step(
                    true,
                    status.as_u16(),
                    plan_error.as_ref().map(|e| &e.failure),
                    refreshed,
                    attempt,
                ) {
                    HttpFailureStep::Refresh => {
                        bearer = tokens.after_rejection(&bearer).await?;
                        refreshed = true;
                        continue;
                    }
                    HttpFailureStep::Backoff => {
                        tokio::time::sleep(crate::llm::retry_delay(attempt, 1)).await;
                        continue;
                    }
                    HttpFailureStep::Fail => {}
                }
                if let Some(error) = plan_error {
                    self.observe_plan_failure(&error).await;
                    return Err(error.into());
                }
                return Err(crate::llm::ProviderError::from_http(
                    "ChatGPT plan",
                    status.as_u16(),
                    &error_body,
                )
                .into());
            }

            let parsed = read_search_stream(response.bytes_stream()).await;
            if let Err(error) = &parsed {
                if let Some(plan) = error.downcast_ref::<ChatGptPlanError>() {
                    self.observe_plan_failure(plan).await;
                }
            }
            let parsed = parsed?;
            let usage = crate::llm::usage_wire::from_json(&parsed);
            let answer = match crate::llm::web_search::openai::parse_response(&parsed, max_results)
            {
                Ok(answer) => answer,
                Err(error) => {
                    if usage.is_some() {
                        crate::llm::metered::record_failed_search_usage(WebSearchResult {
                            answer: SearchAnswer::Empty,
                            recovery: None,
                            usage,
                            model: model.to_string(),
                            provider: Some(BillingProvider::ChatgptPlan),
                        });
                    }
                    return Err(error);
                }
            };
            return Ok(WebSearchResult {
                answer,
                recovery: None,
                usage,
                model: model.to_string(),
                provider: Some(BillingProvider::ChatgptPlan),
            });
        }
    }
}

fn find_refusal_in_parts(parts: &[Value]) -> Option<String> {
    parts.iter().find_map(|part| {
        (part["type"] == "refusal").then(|| {
            part["refusal"]
                .as_str()
                .unwrap_or("Web search refused")
                .to_string()
        })
    })
}

fn find_refusal_in_items(items: &[Value]) -> Option<String> {
    items.iter().find_map(|item| {
        let parts = item["content"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        find_refusal_in_parts(parts)
    })
}

fn has_usable_items(items: &[Value]) -> bool {
    let (answer, sources) = crate::llm::web_search::openai::extract_output_items(items, 1);
    !answer.trim().is_empty() || !sources.is_empty()
}

#[derive(Default)]
struct SearchStreamAccumulator {
    done_items: Vec<Value>,
    done_parts: Vec<Value>,
    done_texts: Vec<String>,
    text_deltas: String,
    annotations: Vec<Value>,
    event_counts: BTreeMap<String, usize>,
    refusal: Option<String>,
}

impl SearchStreamAccumulator {
    fn observe(&mut self, kind: &str, data: &Value) {
        if !kind.is_empty() {
            *self.event_counts.entry(kind.to_string()).or_insert(0) += 1;
        }
        match kind {
            "response.output_item.done" => {
                if let Some(item) = data.get("item") {
                    if self.refusal.is_none() {
                        let parts = item["content"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                        self.refusal = find_refusal_in_parts(parts);
                    }
                    self.done_items.push(item.clone());
                }
            }
            "response.content_part.done" => {
                if let Some(part) = data.get("part") {
                    if self.refusal.is_none() && part["type"] == "refusal" {
                        self.refusal = Some(
                            part["refusal"]
                                .as_str()
                                .unwrap_or("Web search refused")
                                .to_string(),
                        );
                    }
                    self.done_parts.push(part.clone());
                }
            }
            "response.output_text.done" => {
                if let Some(text) = data.get("text").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        self.done_texts.push(text.to_string());
                    }
                }
            }
            "response.output_text.delta" => {
                if let Some(delta) = data.get("delta").and_then(|v| v.as_str()) {
                    self.text_deltas.push_str(delta);
                }
            }
            "response.output_text.annotation.added" => {
                if let Some(annotation) = data.get("annotation") {
                    self.annotations.push(annotation.clone());
                }
            }
            "response.refusal.done" => {
                if self.refusal.is_none() {
                    self.refusal = Some(
                        data.get("refusal")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Web search refused")
                            .to_string(),
                    );
                }
            }
            _ => {}
        }
    }

    fn collect_streamed_citations(&self) -> Vec<Value> {
        let mut citations = Vec::new();
        for item in &self.done_items {
            for part in item["content"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                for note in part["annotations"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(&[])
                {
                    if note["type"].as_str() == Some("url_citation") {
                        citations.push(note.clone());
                    }
                }
            }
        }
        for part in &self.done_parts {
            for note in part["annotations"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
            {
                if note["type"].as_str() == Some("url_citation") {
                    citations.push(note.clone());
                }
            }
        }
        for note in &self.annotations {
            if note["type"].as_str() == Some("url_citation") {
                citations.push(note.clone());
            }
        }
        citations
    }

    fn finalize(&self, response: &Value) -> Result<Value, BoxError> {
        // INVARIANT: Refusals must never become a successful empty search.
        let terminal_items = response["output"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if let Some(message) =
            find_refusal_in_items(terminal_items).or_else(|| self.refusal.clone())
        {
            return Err(crate::llm::ProviderError::from_stream_error(
                "ChatGPT plan",
                &json!({
                    "code": "content_policy_violation",
                    "message": message,
                }),
            )
            .into());
        }

        let mut merged = response.clone();
        let (terminal_answer, terminal_sources) =
            crate::llm::web_search::openai::extract_output_items(terminal_items, 1);

        if terminal_answer.trim().is_empty() && terminal_sources.is_empty() {
            if has_usable_items(&self.done_items) {
                merged["output"] = Value::Array(self.done_items.clone());
            } else if !self.done_parts.is_empty() {
                let synth = vec![json!({
                    "type": "message",
                    "role": "assistant",
                    "content": self.done_parts,
                })];
                if has_usable_items(&synth) {
                    merged["output"] = Value::Array(synth);
                }
            }
            let merged_items = merged["output"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if !has_usable_items(merged_items)
                && (!self.done_texts.is_empty()
                    || !self.text_deltas.trim().is_empty()
                    || !self.annotations.is_empty())
            {
                let text = if !self.done_texts.is_empty() {
                    self.done_texts.join("\n")
                } else {
                    self.text_deltas.clone()
                };
                merged["output"] = json!([{
                    "type": "message",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": text,
                        "annotations": self.annotations,
                    }]
                }]);
            }
        }

        let merged_items = merged["output"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let (_, merged_sources) =
            crate::llm::web_search::openai::extract_output_items(merged_items, 1);
        if merged_sources.is_empty() {
            let extra_citations = self.collect_streamed_citations();
            if !extra_citations.is_empty() {
                if let Some(output) = merged["output"].as_array_mut() {
                    output.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": "",
                            "annotations": extra_citations,
                        }]
                    }));
                }
            }
        }

        let final_items = merged["output"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if !has_usable_items(final_items)
            && merged["usage"]["output_tokens"].as_u64().unwrap_or(0) > 0
        {
            crate::log_legacy!(
                "[Search] chatgpt-plan stream had no usable output after merge (events={:?}, done_items={}, done_parts={}, done_texts={}, delta_chars={}, annotations={}, shape={})",
                self.event_counts,
                self.done_items.len(),
                self.done_parts.len(),
                self.done_texts.len(),
                self.text_deltas.len(),
                self.annotations.len(),
                crate::llm::web_search::openai::describe_response_shape(&merged),
            );
        }

        Ok(merged)
    }
}

/// INVARIANT: Read the streamed search events and terminal response, merging
/// streamed items, text deltas, and annotations when the terminal response
/// omits or empties `output`.
async fn read_search_stream<S, B>(mut stream: S) -> Result<Value, BoxError>
where
    S: Stream<Item = Result<B, reqwest::Error>> + Unpin,
    B: AsRef<[u8]>,
{
    let mut buffer = String::new();
    let mut carry = Vec::new();
    let mut event = String::new();
    let mut acc = SearchStreamAccumulator::default();
    while let Some(chunk) =
        tokio::time::timeout(Duration::from_secs(CHUNK_TIMEOUT_SECS), stream.next()).await?
    {
        crate::llm::push_utf8_chunk(&mut carry, chunk?.as_ref(), &mut buffer);
        while let Some(end) = buffer.find('\n') {
            let line = buffer[..end].trim_end_matches('\r').to_string();
            buffer.drain(..=end);
            if let Some(kind) = line.strip_prefix("event:") {
                event = kind.trim().to_string();
            } else if let Some(data) = line.strip_prefix("data:") {
                let payload = data.trim();
                if payload.is_empty() || payload == "[DONE]" {
                    continue;
                }
                let data: Value = serde_json::from_str(payload)?;
                let kind = data["type"].as_str().unwrap_or(&event);
                acc.observe(kind, &data);
                match kind {
                    "response.completed" | "response.incomplete" => {
                        let response = data
                            .get("response")
                            .ok_or("ChatGPT plan search omitted the response")?;
                        return acc.finalize(response);
                    }
                    "response.failed" | "error" => {
                        let error = data
                            .pointer("/response/error")
                            .or_else(|| data.get("error"))
                            .unwrap_or(&data);
                        if let Some(plan) = ChatGptPlanError::from_error_object(error) {
                            return Err(plan.into());
                        }
                        return Err(crate::llm::ProviderError::from_stream_error(
                            "ChatGPT plan",
                            error,
                        )
                        .into());
                    }
                    _ => {}
                }
            } else if line.is_empty() {
                event.clear();
            }
        }
    }
    Err("ChatGPT plan search stream ended before its terminal response".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fragmented_search_stream_preserves_terminal_citations_and_usage() {
        let terminal = json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [
                    {"type": "web_search_call", "id": "ws_1", "status": "completed",
                     "action": {"type": "search", "query": "news", "sources": [
                         {"type": "url", "url": "https://example.com/news"}
                     ]}},
                    {"type": "message", "role": "assistant", "status": "completed", "content": [
                        {"type": "output_text", "text": "News café", "annotations": [
                            {"type": "url_citation", "url": "https://example.com/news",
                             "title": "News", "start_index": 0, "end_index": 9},
                            {"type": "url_citation", "url": "https://example.com/news",
                             "title": "News", "start_index": 0, "end_index": 4}
                        ]}
                    ]}
                ],
                "usage": {"input_tokens": 12, "output_tokens": 4}
            }
        });
        let wire = format!(
            "data: {{\"type\":\"response.web_search_call.in_progress\",\"item_id\":\"ws_1\"}}\r\n\r\n\
             data: {{\"type\":\"response.web_search_call.completed\",\"item_id\":\"ws_1\"}}\r\n\r\n\
             data: {{\"type\":\"response.output_text.delta\",\"delta\":\"News café\"}}\r\n\r\n\
             data: {terminal}\r\n\r\ndata: [DONE]\r\n\r\n"
        );
        let stream = futures::stream::iter(wire.as_bytes().chunks(1).map(Ok::<_, reqwest::Error>));
        let response = read_search_stream(stream).await.unwrap();
        let text = crate::llm::web_search::openai::parse_response(&response, 2).unwrap();
        let text = text.as_str();
        assert!(text.contains("News café"));
        assert!(text.contains("Sources:"));
        assert_eq!(text.matches("https://example.com/news").count(), 1);
        assert_eq!(
            crate::llm::usage_wire::from_json(&response)
                .unwrap()
                .input_tokens,
            12
        );
    }

    #[tokio::test(start_paused = true)]
    async fn progressing_search_can_run_longer_than_a_minute() {
        let chunks = [
            ": heartbeat\n\n",
            "event: response.completed\ndata: {\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n",
        ];
        let stream = futures::stream::iter(chunks).then(|chunk| async move {
            tokio::time::sleep(Duration::from_secs(45)).await;
            Ok::<_, reqwest::Error>(chunk.as_bytes())
        });
        let started = tokio::time::Instant::now();
        let response = read_search_stream(Box::pin(stream)).await.unwrap();
        assert_eq!(response["status"], "completed");
        assert_eq!(started.elapsed(), Duration::from_secs(90));
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_search_times_out_without_waiting_forever() {
        let stream = futures::stream::pending::<Result<&[u8], reqwest::Error>>();
        let started = tokio::time::Instant::now();
        let error = read_search_stream(stream).await.unwrap_err();
        assert!(error.is::<tokio::time::error::Elapsed>());
        assert_eq!(started.elapsed(), Duration::from_secs(CHUNK_TIMEOUT_SECS));
    }

    #[tokio::test]
    async fn recovers_answer_and_citations_from_output_item_done_when_completed_omits_output() {
        let wire = concat!(
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Claude Code is Anthropic's agentic coding tool.\",\"annotations\":[{\"type\":\"url_citation\",\"url\":\"https://docs.anthropic.com/en/docs/claude-code/overview\",\"title\":\"Claude Code overview\"}]}]}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":17084,\"output_tokens\":487}}}\n\n",
        );
        let stream = futures::stream::iter([Ok::<_, reqwest::Error>(wire.as_bytes())]);
        let response = read_search_stream(stream).await.unwrap();
        let text = crate::llm::web_search::openai::parse_response(&response, 2).unwrap();
        let text = text.as_str();
        assert!(text.contains("agentic coding tool"), "{text}");
        assert!(
            text.contains("https://docs.anthropic.com/en/docs/claude-code/overview"),
            "{text}"
        );
        assert_eq!(
            crate::llm::usage_wire::from_json(&response)
                .unwrap()
                .output_tokens,
            487
        );
    }

    #[tokio::test]
    async fn recovers_answer_and_citations_from_deltas_and_annotations_when_completed_omits_output()
    {
        let wire = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Claude Code \"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"overview.\"}\n\n",
            "data: {\"type\":\"response.output_text.annotation.added\",\"annotation\":{\"type\":\"url_citation\",\"url\":\"https://docs.anthropic.com/en/docs/claude-code/overview\",\"title\":\"Claude Code overview\"}}\n\n",
            "data: {\"type\":\"response.output_text.annotation.added\",\"annotation\":{\"type\":\"url_citation\",\"url\":\"https://docs.anthropic.com/en/docs/claude-code/overview\",\"title\":\"Claude Code overview\"}}\n\n",
            "data: {\"type\":\"response.output_text.annotation.added\",\"annotation\":{\"type\":\"url_citation\",\"url\":\"https://www.anthropic.com/claude-code\",\"title\":\"Anthropic Claude Code\"}}\n\n",
            "data: {\"type\":\"response.output_text.annotation.added\",\"annotation\":{\"type\":\"url_citation\",\"url\":\"https://example.com/third\",\"title\":\"Third\"}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":17084,\"output_tokens\":487}}}\n\n",
        );
        let stream = futures::stream::iter([Ok::<_, reqwest::Error>(wire.as_bytes())]);
        let response = read_search_stream(stream).await.unwrap();
        let text = crate::llm::web_search::openai::parse_response(&response, 2).unwrap();
        let text = text.as_str();
        assert!(text.contains("Claude Code overview."), "{text}");
        assert!(
            text.contains("https://docs.anthropic.com/en/docs/claude-code/overview"),
            "{text}"
        );
        assert!(
            text.contains("https://www.anthropic.com/claude-code"),
            "{text}"
        );
        assert!(!text.contains("https://example.com/third"), "{text}");
        assert_eq!(
            text.matches("https://docs.anthropic.com/en/docs/claude-code/overview")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn attaches_streamed_citations_when_completed_text_lacks_annotations() {
        let wire = concat!(
            "data: {\"type\":\"response.output_text.annotation.added\",\"annotation\":{\"type\":\"url_citation\",\"url\":\"https://docs.anthropic.com/en/docs/claude-code/overview\",\"title\":\"Claude Code overview\"}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Claude Code overview.\",\"annotations\":[]}]}],\"usage\":{\"input_tokens\":100,\"output_tokens\":20}}}\n\n",
        );
        let stream = futures::stream::iter([Ok::<_, reqwest::Error>(wire.as_bytes())]);
        let response = read_search_stream(stream).await.unwrap();
        let text = crate::llm::web_search::openai::parse_response(&response, 2).unwrap();
        let text = text.as_str();
        assert!(text.starts_with("Claude Code overview."), "{text}");
        assert_eq!(text.matches("Claude Code overview.").count(), 1);
        assert!(
            text.contains("https://docs.anthropic.com/en/docs/claude-code/overview"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn empty_stream_with_nonzero_output_tokens_errors_instead_of_claiming_no_results() {
        let wire = concat!(
            "data: {\"type\":\"response.web_search_call.completed\",\"item_id\":\"ws_1\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"reasoning\",\"summary\":[]},{\"type\":\"web_search_call\",\"status\":\"completed\"}],\"usage\":{\"input_tokens\":17084,\"output_tokens\":487}}}\n\n",
        );
        let stream = futures::stream::iter([Ok::<_, reqwest::Error>(wire.as_bytes())]);
        let response = read_search_stream(stream).await.unwrap();
        let err = crate::llm::web_search::openai::parse_response(&response, 2)
            .expect_err("nonzero output tokens with no text/sources must fail");
        let msg = err.to_string();
        assert!(msg.contains("487 output tokens"), "{msg}");
        assert!(!msg.contains("No search results found"), "{msg}");
    }

    #[tokio::test]
    async fn attaches_streamed_citations_when_recovered_done_item_lacks_annotations() {
        let wire = concat!(
            "data: {\"type\":\"response.output_text.annotation.added\",\"annotation\":{\"type\":\"url_citation\",\"url\":\"https://docs.anthropic.com/en/docs/claude-code/overview\",\"title\":\"Claude Code overview\"}}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Claude Code overview.\",\"annotations\":[]}]}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":100,\"output_tokens\":20}}}\n\n",
        );
        let stream = futures::stream::iter([Ok::<_, reqwest::Error>(wire.as_bytes())]);
        let response = read_search_stream(stream).await.unwrap();
        let text = crate::llm::web_search::openai::parse_response(&response, 2).unwrap();
        let text = text.as_str();
        assert!(text.starts_with("Claude Code overview."), "{text}");
        assert!(
            text.contains("https://docs.anthropic.com/en/docs/claude-code/overview"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn refusal_in_output_item_done_still_fails_when_completed_omits_output() {
        let wire = concat!(
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"refusal\",\"refusal\":\"Cannot comply\"}]}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":50,\"output_tokens\":10}}}\n\n",
        );
        let stream = futures::stream::iter([Ok::<_, reqwest::Error>(wire.as_bytes())]);
        let err = read_search_stream(stream)
            .await
            .expect_err("streamed refusal must not become an empty search");
        assert!(err.to_string().contains("Cannot comply"), "{err}");
    }
}
