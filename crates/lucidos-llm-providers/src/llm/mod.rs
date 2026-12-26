pub mod openai;
pub mod vertex;

mod anthropic;
pub(crate) mod chatgpt_plan;
pub(crate) mod claude_gateway;
mod claude_prefill;
pub(crate) mod github_copilot;
pub(crate) mod image;
#[cfg(any(test, feature = "test-support"))]
mod mock_hold;
pub(crate) mod provider_build;
pub(crate) mod renewal;
mod web_search;

#[cfg(test)]
mod routing_plan_tests;
#[cfg(test)]
mod routing_tests;

pub use anthropic::AnthropicProvider;
pub use openai::OpenAiProvider;
pub use vertex::VertexProvider;

pub use lucidos_engine::llm::{
    anthropic_wire, api_usage, cache_lifetime, cache_probe, call_trace, chatgpt_plan_error,
    chatgpt_plan_pause, claude_model, metered, mock, model_prices, model_registry, not_served,
    openai_wire, prefill, provider, provider_credentials, provider_error, provider_factory,
    provider_preferences, reasoning, served_model, spend_cap, stable_prefix, tool_names,
    unconfigured, usage_wire, validate, vertex_auth, vertex_defaults,
};
pub use lucidos_engine::llm::{
    cap_attempt, clamp_provider_token_count, is_retryable_error, is_transient_error, log_retry,
    push_utf8_chunk, resolve_anthropic_auth, resolve_bearer_key, resolve_openai_api_key,
    retry_after_stream_error, retry_delay, retry_failure, select_provider, send_streaming_request,
    should_retry_http, stream_failure, thinking_budget_for_effort, with_retry_context,
    AnthropicAuth, AnthropicAuthSource, LlmProvider, ModelNotServed, OpenAiKeySource,
    ProviderError, ProviderKind, ProviderSelection, ProviderSelectionInputs, RoutingBackends,
    RoutingProvider, StreamSend, UnconfiguredProvider, ANTHROPIC_API_BASE_URL, MAX_RETRIES,
    OPENAI_DEFAULT_BASE_URL, OPENCODE_FREE_BASE_URL, OPENROUTER_BASE_URL, XAI_BASE_URL,
};

pub use lucidos_engine::llm::{
    error_is_retryable, is_retryable_status, lucidos_user_agent, CacheMode, ContentBlock, Message,
    MessageContent, ModelSelection, ServiceTier, OPENAI_API_KEY_ENV, OPENROUTER_API_KEY_ENV,
};
