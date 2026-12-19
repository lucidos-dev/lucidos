use std::sync::Arc;

use crate::llm::model_registry::ProviderKind;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Debug)]
pub struct PrefillPair {
    pub stable: PrefillBody,
    pub whole: PrefillBody,
}

impl PrefillPair {
    pub fn routed(&mut self, provider: ProviderKind, model: &str) {
        for body in [&mut self.stable, &mut self.whole] {
            body.provider = Some(provider);
            body.model = model.to_string();
        }
    }
}

#[derive(Clone)]
pub struct PrefillBody {
    pub provider: Option<ProviderKind>,
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub stable_prefix_fingerprint: Option<String>,
    pub output_cap: Option<u32>,
    pub reply: ReplyShape,
    pub wire_model: String,
    pub betas: Vec<&'static str>,
    pub body: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReplyShape {
    Json,
    MessageStart,
}

pub struct BeatShape {
    pub output_cap: Option<u32>,
    pub reply: ReplyShape,
    /// INVARIANT: A content part appended after the last marker of both cuts, so it is
    /// part of no cache key. It goes to the last item, which must be the
    /// user's.
    pub closing_part: Option<serde_json::Value>,
}

impl BeatShape {
    pub fn json_reply(output_cap: u32) -> Self {
        Self {
            output_cap: Some(output_cap),
            reply: ReplyShape::Json,
            closing_part: None,
        }
    }
}

impl PrefillBody {
    #[doc(hidden)]
    pub fn for_test(provider: Option<ProviderKind>, model: &str) -> Self {
        Self {
            provider,
            model: model.into(),
            reasoning_effort: None,
            stable_prefix_fingerprint: None,
            output_cap: Some(0),
            reply: ReplyShape::Json,
            wire_model: model.into(),
            betas: Vec::new(),
            body: Arc::from(&b"{}"[..]),
        }
    }

    pub fn request_chars(&self) -> usize {
        self.body.len()
    }
}

impl std::fmt::Debug for PrefillBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrefillBody")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("reply", &self.reply)
            .field("bytes", &self.body.len())
            .finish()
    }
}

pub fn cannot_prefill(provider: Option<ProviderKind>) -> BoxError {
    match provider {
        Some(kind) => format!("{} cannot prefill a request", kind.as_str()).into(),
        None => "this provider cannot prefill a request".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cannot_prefill_keeps_expected_wording() {
        assert_eq!(
            cannot_prefill(Some(ProviderKind::OpenAi)).to_string(),
            "openai cannot prefill a request"
        );
        assert_eq!(
            cannot_prefill(None).to_string(),
            "this provider cannot prefill a request"
        );
    }
}
