//! Translation of Copilot `assistant.usage` events to Lucidos usage and cost accounting
//! (ADR 0242, ADR 0525, ADR 0881).
//!
//! INVARIANT: Copilot's `input_tokens` INCLUDES `cache_read_tokens` and `cache_write_tokens`.
//! `AgentEvent::Usage.input_tokens` carries ONLY uncached input tokens (because the engine's
//! `coding_agent_capture` adds `cache_read_tokens + cache_creation_tokens` back when building
//! `ApiUsage`). Subtracting cache tokens here prevents double-counting cached input.
//!
//! INVARIANT: `reported_cost_micro_usd` is populated from `copilot_usage.total_nano_aiu`
//! (`total_nano_aiu / 100_000`, since 1 AIU = $0.01 = 10_000 micro-USD), falling back to
//! `cost * 10_000` only when `copilot_usage` is absent. `ApiUsage::usd_on` uses the list
//! price table for registered models (ADR 0525) and falls back to `reported_cost_micro_usd`
//! only for unregistered Fusion sub-models (ADR 0242).

use copilot_sdk::session_events::AssistantUsageData;

use crate::engine::ApiUsage;
use crate::runtime::AgentEvent;

/// 1 AIU = $0.01 = 10_000 micro-USD, and 1 AIU = 1_000_000_000 nano-AIU,
/// so 1 micro-USD = 100_000 nano-AIU.
const NANO_AIU_PER_MICRO_USD: f64 = 100_000.0;

/// 1 AI credit (`cost = 1.0`) = $0.01 = 10_000 micro-USD.
const MICRO_USD_PER_AI_CREDIT: f64 = 10_000.0;

fn clamp_u32(val: Option<i64>) -> u32 {
    val.unwrap_or(0).max(0).min(i64::from(u32::MAX)) as u32
}

/// Convert Copilot's reported billing metadata to micro-USD (1 USD = 1_000_000).
pub fn fallback_cost_micro_usd(data: &AssistantUsageData) -> Option<u64> {
    if let Some(nano_aiu) = data
        .copilot_usage
        .as_ref()
        .map(|u| u.total_nano_aiu)
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        return Some((nano_aiu / NANO_AIU_PER_MICRO_USD).round() as u64);
    }
    if let Some(cost) = data.cost.filter(|v| v.is_finite() && *v > 0.0) {
        return Some((cost * MICRO_USD_PER_AI_CREDIT).round() as u64);
    }
    None
}

/// Choose the most specific model identifier reported by an `assistant.usage` call.
pub fn usage_model_name(data: &AssistantUsageData) -> Option<String> {
    data.response_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let m = data.model.trim();
            (!m.is_empty()).then_some(m)
        })
        .map(str::to_string)
}

/// Translate one Copilot `assistant.usage` event into a Lucidos `AgentEvent::Usage`.
///
/// Prefers the per-call `max_prompt_tokens` reported by Copilot on the usage
/// payload itself, falling back to `fallback_context_window` (the latest
/// `session.usage_info.token_limit` observed on the session).
pub fn to_agent_event(
    data: &AssistantUsageData,
    fallback_effort: Option<&str>,
    fallback_context_window: Option<usize>,
) -> AgentEvent {
    let raw_input = clamp_u32(data.input_tokens);
    let cache_read_tokens = clamp_u32(data.cache_read_tokens);
    let cache_creation_tokens = clamp_u32(data.cache_write_tokens);
    let uncached_input = raw_input
        .saturating_sub(cache_read_tokens)
        .saturating_sub(cache_creation_tokens);
    let output_tokens = clamp_u32(data.output_tokens);
    let duration_ms = data.duration.and_then(|d| u64::try_from(d).ok());
    let api_call_id = data
        .api_call_id
        .clone()
        .or_else(|| data.provider_call_id.clone());
    let reasoning_effort = data
        .reasoning_effort
        .clone()
        .or_else(|| fallback_effort.map(str::to_string));
    let context_window = data
        .max_prompt_tokens
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n > 0)
        .or_else(|| fallback_context_window.filter(|&n| n > 0));

    AgentEvent::Usage {
        model: usage_model_name(data),
        input_tokens: uncached_input,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
        cache_creation_1h_tokens: None,
        parent_tool_use_id: None,
        api_call_id,
        duration_ms,
        reasoning_effort,
        reported_cost_micro_usd: fallback_cost_micro_usd(data),
        context_window,
    }
}

/// Accumulate one `assistant.usage` call into an `ApiUsage` total (used for
/// side questions, where `ApiUsage.input_tokens` is TOTAL input including cache).
pub fn accumulate_api_usage(total: &mut ApiUsage, data: &AssistantUsageData) {
    let raw_input = clamp_u32(data.input_tokens);
    let cache_read = clamp_u32(data.cache_read_tokens);
    let cache_write = clamp_u32(data.cache_write_tokens);
    let output = clamp_u32(data.output_tokens);

    total.input_tokens = total.input_tokens.saturating_add(raw_input);
    total.output_tokens = total.output_tokens.saturating_add(output);
    total.cache_read_tokens = total.cache_read_tokens.saturating_add(cache_read);
    total.cache_creation_tokens = total.cache_creation_tokens.saturating_add(cache_write);
    if let Some(cost) = fallback_cost_micro_usd(data) {
        total.reported_cost_micro_usd = Some(
            total
                .reported_cost_micro_usd
                .unwrap_or(0)
                .saturating_add(cost),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use copilot_sdk::session_events::AssistantUsageCopilotUsage;

    #[test]
    fn subtracts_cache_tokens_and_converts_nano_aiu_to_micro_usd() {
        let mut copilot_usage = AssistantUsageCopilotUsage::default();
        copilot_usage.model = Some("MAI-Code-2".into());
        copilot_usage.total_nano_aiu = 1_500_000_000.0; // 1.5 AIU = $0.015 = 15_000 micro_usd

        let mut data = AssistantUsageData::default();
        data.model = "MAI-Code-2".into();
        data.response_model = None;
        data.input_tokens = Some(10_000);
        data.output_tokens = Some(500);
        data.cache_read_tokens = Some(6_000);
        data.cache_write_tokens = Some(1_000);
        data.cost = Some(2.0); // premium multiplier — must NOT override nano_aiu
        data.copilot_usage = Some(copilot_usage);
        data.duration = Some(420);
        data.api_call_id = Some("chatcmpl-123".into());

        let event = to_agent_event(&data, Some("high"), Some(272_000));
        match event {
            AgentEvent::Usage {
                model,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                duration_ms,
                api_call_id,
                reasoning_effort,
                reported_cost_micro_usd,
                context_window,
                ..
            } => {
                assert_eq!(model.as_deref(), Some("MAI-Code-2"));
                assert_eq!(input_tokens, 3_000);
                assert_eq!(output_tokens, 500);
                assert_eq!(cache_read_tokens, 6_000);
                assert_eq!(cache_creation_tokens, 1_000);
                assert_eq!(duration_ms, Some(420));
                assert_eq!(api_call_id.as_deref(), Some("chatcmpl-123"));
                assert_eq!(reasoning_effort.as_deref(), Some("high"));
                assert_eq!(reported_cost_micro_usd, Some(15_000));
                assert_eq!(context_window, Some(272_000));

                // Reconstructing ApiUsage (as run.rs does) prices unregistered sub-models
                // via reported_cost_micro_usd = $0.015.
                let api_usage = ApiUsage {
                    input_tokens: input_tokens + cache_read_tokens + cache_creation_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    reported_cost_micro_usd,
                    ..Default::default()
                };
                assert_eq!(api_usage.uncached_input_tokens(), 3_000);
                let day = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
                let usd = api_usage.usd_on("MAI-Code-2", day).unwrap();
                assert!((usd - 0.015).abs() < 1e-9, "got {usd}");
            }
            other => panic!("expected AgentEvent::Usage, got {other:?}"),
        }
    }

    #[test]
    fn registered_model_uses_list_price_over_reported_fallback() {
        let mut data = AssistantUsageData::default();
        data.model = "claude-opus-5-5".into();
        data.response_model = Some("claude-opus-5-5".into());
        data.input_tokens = Some(1_000_000);
        data.output_tokens = Some(0);
        data.cache_read_tokens = Some(0);
        data.cache_write_tokens = Some(0);
        data.cost = Some(1.0); // $0.01 fallback — must be ignored for registered model

        let mut usage = ApiUsage::default();
        accumulate_api_usage(&mut usage, &data);
        assert_eq!(usage.reported_cost_micro_usd, Some(10_000));

        let day = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        let usd = usage.usd_on("claude-opus-5-5", day).unwrap();
        assert!(
            usd > 1.0,
            "registered model must use list price table, not $0.01 fallback (got {usd})"
        );
    }

    #[test]
    fn falls_back_to_cost_credits_when_copilot_usage_is_absent() {
        let mut data = AssistantUsageData::default();
        data.model = "MAI-Code-2".into();
        data.cost = Some(0.5);
        assert_eq!(fallback_cost_micro_usd(&data), Some(5_000));
    }

    #[test]
    fn ignores_zero_and_non_finite_costs() {
        let mut zero = AssistantUsageData::default();
        zero.model = "MAI-Code-2".into();
        zero.cost = Some(0.0);
        assert_eq!(fallback_cost_micro_usd(&zero), None);

        let mut nan = AssistantUsageData::default();
        nan.model = "MAI-Code-2".into();
        nan.cost = Some(f64::NAN);
        assert_eq!(fallback_cost_micro_usd(&nan), None);
    }

    #[test]
    fn context_window_prefers_per_call_max_prompt_tokens_over_session_fallback() {
        let mut data = AssistantUsageData::default();
        data.model = "gpt-6.1-terra".into();
        data.max_prompt_tokens = Some(272_000);

        match to_agent_event(&data, None, Some(200_000)) {
            AgentEvent::Usage { context_window, .. } => {
                assert_eq!(context_window, Some(272_000));
            }
            other => panic!("expected AgentEvent::Usage, got {other:?}"),
        }

        data.max_prompt_tokens = Some(0);
        match to_agent_event(&data, None, Some(200_000)) {
            AgentEvent::Usage { context_window, .. } => {
                assert_eq!(context_window, Some(200_000));
            }
            other => panic!("expected AgentEvent::Usage, got {other:?}"),
        }

        data.max_prompt_tokens = None;
        match to_agent_event(&data, None, Some(0)) {
            AgentEvent::Usage { context_window, .. } => {
                assert_eq!(context_window, None);
            }
            other => panic!("expected AgentEvent::Usage, got {other:?}"),
        }
    }
}
