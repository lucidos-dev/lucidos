pub mod api_usage;
pub mod auxiliary_prompts;
pub mod billing_provider;
pub mod cache_lifetime;
pub mod call_token;
pub mod call_trace;
pub mod chatgpt_plan_error;
pub mod claude_model;
pub mod coding_agent_models;
pub mod context_tokens;
pub mod intelligence_rungs;
pub mod model_prices;
pub mod model_registry;
pub mod not_served;
pub mod prefill;
pub mod provider;
pub mod provider_error;
pub mod reasoning;
pub mod served_model;
pub mod spend_cap;
pub mod tool_capabilities;
pub mod tool_names;
mod usage_reader;
pub mod usage_wire;
pub mod validate;

pub use call_token::CallToken;
pub use model_registry::{ModelRegistry, ProviderKind};
pub use not_served::{GenerationStepRefused, ModelNotServed};
pub use provider::{
    CacheMode, ContentBlock, LlmProvider, LlmResponse, Message, MessageContent, ModelSelection,
    ServiceTier, TokenCallback, ToolCall, ToolDefinition,
};
pub use provider_error::{ProviderError, ProviderErrorKind};
pub use reasoning::{supported_efforts, CODING_AGENT_EFFORTS, EFFORT_LADDER};
pub use tool_capabilities::{ToolCapabilities, NAVIGABLE_SETTINGS_VIEWS};

pub const ANSWER_TOOL: &str = "submit_answers";

use std::time::Duration;

pub const MAX_RETRIES: u32 = 3;

pub fn thinking_budget_for_effort(effort: &str) -> u32 {
    match effort {
        "low" => 4096,
        "medium" => 8192,
        "high" => 16384,
        "xhigh" => 24576,
        "max" => 32768,
        _ => 16384,
    }
}

pub fn is_retryable_status(status_code: u16) -> bool {
    status_code == 429 || status_code == 529 || status_code >= 500
}

fn contains_status_token(haystack: &str, code: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == code)
}

pub fn is_transient_error(err: &str) -> bool {
    if spend_cap::is_spend_cap_text(err) {
        return false;
    }
    let lower = err.to_lowercase();
    lower.contains("error sending request")
        || lower.contains("connection reset")
        || lower.contains("connection closed")
        || lower.contains("stream truncated")
        || lower.contains("broken pipe")
        || lower.contains("timed out")
        || lower.contains("temporarily unavailable")
        || lower.contains("network error")
        || lower.contains("rate limit")
        || lower.contains("overloaded")
        || contains_status_token(&lower, "529")
        || contains_status_token(&lower, "503")
        || contains_status_token(&lower, "502")
}

pub fn is_capacity_error(err: &str) -> bool {
    if spend_cap::is_spend_cap_text(err) {
        return false;
    }
    const PHRASES: &[&str] = &[
        "rate limit",
        "rate_limit",
        "too many requests",
        "overloaded",
        "resource_exhausted",
        "resource exhausted",
        "quota",
        "timed out",
    ];
    let lower = err.to_lowercase();
    PHRASES.iter().any(|p| lower.contains(p))
        || ["429", "529", "503"]
            .iter()
            .any(|code| contains_status_token(&lower, code))
}

pub fn is_retryable_error(err: &str) -> bool {
    if spend_cap::is_spend_cap_text(err) {
        return false;
    }
    if is_transient_error(err) {
        return true;
    }
    let lower = err.to_lowercase();
    lower.contains("error decoding response body")
        || lower.contains("stream read error")
        // INVARIANT: Vertex regional replica drift on Opus 4.7's `adaptive` thinking type.
        // Same call succeeds on retry; ~1 in 550 on global endpoint.
        || err.contains("Input tag 'adaptive' found")
}

pub fn should_retry_http(status: u16, body: &str, attempt: u32) -> bool {
    !spend_cap::is_spend_cap_http(status, body)
        && !(200..300).contains(&status)
        && (is_retryable_status(status)
            || ProviderError::from_http("", status, body)
                .kind
                .is_retryable()
            || is_retryable_error(body))
        && attempt <= MAX_RETRIES
}

pub fn retry_delay(attempt: u32, base_secs: u64) -> Duration {
    Duration::from_secs(base_secs << (attempt - 1))
}

pub fn error_is_retryable(err: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    match err.downcast_ref::<ProviderError>() {
        Some(ProviderError {
            kind: ProviderErrorKind::Unknown(_),
            message,
            ..
        }) => is_retryable_error(message),
        Some(provider) => provider.kind.is_retryable(),
        None => is_retryable_error(&err.to_string()),
    }
}

pub fn clamp_provider_token_count(n: u64, source: &str) -> u32 {
    match u32::try_from(n) {
        Ok(v) => v,
        Err(_) => {
            crate::warn_legacy!(
                "[{}] Token count {} exceeds u32::MAX; clamping (likely corrupt upstream usage block)",
                source,
                n
            );
            u32::MAX
        }
    }
}
