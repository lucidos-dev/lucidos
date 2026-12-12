#![cfg(any(test, feature = "test-support"))]

pub struct ScriptedProvider {
    replies: std::sync::Mutex<std::vec::IntoIter<String>>,
    model: String,
    input_tokens: u32,
    output_tokens: u32,
    requests: std::sync::Mutex<Vec<RecordedRequest>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    pub system_prompt: Option<String>,
    pub messages: Vec<String>,
}

impl ScriptedProvider {
    pub fn new(model: &str, replies: Vec<&str>) -> Self {
        Self {
            replies: std::sync::Mutex::new(
                replies
                    .into_iter()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
                    .into_iter(),
            ),
            model: model.to_string(),
            input_tokens: 210,
            output_tokens: 4,
            requests: std::sync::Mutex::new(Vec::new()),
        }
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("recorded requests").clone()
    }

    pub fn reporting(mut self, input_tokens: u32, output_tokens: u32) -> Self {
        self.input_tokens = input_tokens;
        self.output_tokens = output_tokens;
        self
    }
}

#[async_trait::async_trait]
impl lucidos_events::llm::provider::LlmProvider for ScriptedProvider {
    async fn chat(
        &self,
        messages: Vec<lucidos_events::llm::provider::Message>,
        _tools: Vec<lucidos_events::llm::provider::ToolDefinition>,
        _selection: lucidos_events::llm::ModelSelection<'_>,
        system_prompt: Option<&str>,
        _on_token: Option<lucidos_events::llm::provider::TokenCallback>,
        _call: lucidos_events::llm::CallToken,
    ) -> Result<lucidos_events::llm::provider::LlmResponse, Box<dyn std::error::Error + Send + Sync>>
    {
        self.requests
            .lock()
            .expect("recorded requests")
            .push(RecordedRequest {
                system_prompt: system_prompt.map(str::to_string),
                messages: messages
                    .iter()
                    .map(|m| match &m.content {
                        lucidos_events::llm::provider::MessageContent::Text(text) => text.clone(),
                        other => format!("{other:?}"),
                    })
                    .collect(),
            });
        let next = self
            .replies
            .lock()
            .expect("scripted replies")
            .next()
            .ok_or("scripted provider ran out of replies")?;
        Ok(lucidos_events::llm::provider::LlmResponse {
            content: Some(next),
            tool_calls: vec![],
            stop_reason: Some("end_turn".to_string()),
            usage: Some(lucidos_events::llm::api_usage::ApiUsage {
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                ..Default::default()
            }),
            stable_prefix_fingerprint: None,
            served_model: None,
            provider: None,
            thinking_chars: None,
            thinking_blocks: None,
            unknown_sse_dropped: 0,
            model_only_text: None,
            progress_notes: Vec::new(),
            prefill: None,
        })
    }

    fn default_model(&self) -> &str {
        &self.model
    }
}

pub struct JudgmentChatStub {
    reply: Result<serde_json::Value, String>,
    model: String,
    pub sent: std::sync::Mutex<Vec<(String, Vec<lucidos_events::llm::provider::ToolDefinition>)>>,
}

impl JudgmentChatStub {
    fn new(reply: Result<serde_json::Value, String>) -> Self {
        Self {
            reply,
            model: crate::core::prefs::MODEL_COMMAND_JUDGE
                .default_text()
                .to_string(),
            sent: std::sync::Mutex::new(vec![]),
        }
    }

    pub fn answering(arguments: serde_json::Value) -> Self {
        Self::new(Ok(serde_json::json!({
            "content": null,
            "tool_calls": [{
                "id": "call-1",
                "name": lucidos_events::llm::ANSWER_TOOL,
                "arguments": arguments,
            }],
        })))
    }

    pub fn served_by(mut self, model: &str) -> Self {
        if let Ok(reply) = self.reply.as_mut() {
            reply["served_model"] = model.into();
        }
        self
    }

    pub fn replying(text: &str) -> Self {
        Self::new(Ok(serde_json::json!({ "content": text, "tool_calls": [] })))
    }

    pub fn failing(error: &str) -> Self {
        Self::new(Err(error.to_string()))
    }

    pub fn writing_the_1h_cache(mut self, tokens: u32) -> Self {
        if let Ok(reply) = &mut self.reply {
            reply["usage"]["cache_creation_tokens"] = tokens.into();
            reply["usage"]["cache_creation_1h_tokens"] = tokens.into();
        }
        self
    }

    pub fn messages(&self) -> Vec<String> {
        self.sent
            .lock()
            .expect("sent")
            .iter()
            .map(|(m, _)| m.clone())
            .collect()
    }
}

#[async_trait::async_trait]
impl lucidos_events::llm::provider::LlmProvider for JudgmentChatStub {
    async fn chat(
        &self,
        messages: Vec<lucidos_events::llm::provider::Message>,
        tools: Vec<lucidos_events::llm::provider::ToolDefinition>,
        _selection: lucidos_events::llm::ModelSelection<'_>,
        _system_prompt: Option<&str>,
        _on_token: Option<lucidos_events::llm::provider::TokenCallback>,
        _call: lucidos_events::llm::CallToken,
    ) -> Result<lucidos_events::llm::provider::LlmResponse, Box<dyn std::error::Error + Send + Sync>>
    {
        let text = messages
            .iter()
            .map(|m| match &m.content {
                lucidos_events::llm::provider::MessageContent::Text(t) => t.clone(),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.sent.lock().expect("sent").push((text, tools));
        let mut reply = self.reply.clone()?;
        let usage = &mut reply["usage"];
        usage["input_tokens"] = 210.into();
        usage["output_tokens"] = 4.into();
        for count in ["cache_read_tokens", "cache_creation_tokens"] {
            if usage[count].is_null() {
                usage[count] = 0.into();
            }
        }
        Ok(serde_json::from_value(reply)?)
    }

    fn default_model(&self) -> &str {
        &self.model
    }
}
