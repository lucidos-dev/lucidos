use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, RETRY_AFTER};

pub use lucidos_events::llm::spend_cap::{
    is_spend_cap_http, is_spend_cap_text, SpendCapFallback, SpendCapHold, SpendCapHoldChange,
    SpendCapHoldEndCause, SpendCapHolds, SpendCapNotice, SpendCapPolicy, SpendCapReached,
    SpendCapSource, SPEND_CAP_HOLD_DEFAULT,
};

use super::ProviderKind;

/// INVARIANT: Read the provider's error structure, before any retry or auth decision.
pub fn spend_cap_from_http(
    provider: ProviderKind,
    status: u16,
    headers: &HeaderMap,
    body: &str,
) -> Option<SpendCapReached> {
    spend_cap_from_http_at(provider, status, headers, body, Utc::now())
}

fn spend_cap_from_http_at(
    provider: ProviderKind,
    status: u16,
    headers: &HeaderMap,
    body: &str,
    now: DateTime<Utc>,
) -> Option<SpendCapReached> {
    let retry_after = headers.get(RETRY_AFTER).and_then(|h| h.to_str().ok());
    SpendCapReached::from_http_at_str(provider, status, retry_after, body, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn now() -> DateTime<Utc> {
        "2026-11-10T23:00:00Z".parse().unwrap()
    }
    fn refusal(status: u16, headers: &HeaderMap, body: &str) -> Option<SpendCapReached> {
        spend_cap_from_http_at(ProviderKind::ClaudeGateway, status, headers, body, now())
    }

    #[test]
    fn model_provider_wire_values_match_canonical_ids() {
        for kind in ProviderKind::ALL {
            let json = serde_json::to_value(kind).unwrap();
            assert_eq!(json, kind.as_str());
            assert_eq!(serde_json::from_value::<ProviderKind>(json).unwrap(), kind);
        }
        assert!(
            serde_json::from_value::<ProviderKind>(serde_json::json!("retired-provider")).is_err()
        );
    }

    #[test]
    fn legacy_spend_cap_notices_keep_their_provider_and_agent_labels() {
        let generic = [
            (SpendCapFallback::Provider, "Provider"),
            (SpendCapFallback::CodingAgent, "Coding agent"),
        ];
        let agents = crate::core::coding_agent::CodingAgent::ALL
            .map(|agent| (agent.into(), agent.display_name()));
        for (source, label) in generic.into_iter().chain(agents) {
            let json =
                serde_json::json!({"provider": label, "resets_at": null, "message": "spent"});
            let notice = serde_json::from_value::<SpendCapNotice>(json.clone()).unwrap();
            assert_eq!(notice.provider, SpendCapSource::Fallback(source));
            assert_eq!(serde_json::to_value(&notice).unwrap(), json);
        }
        let json =
            serde_json::json!({"provider": "chatgpt-plan", "resets_at": null, "message": "spent"});
        let notice = serde_json::from_value::<SpendCapNotice>(json.clone()).unwrap();
        assert_eq!(
            notice.provider,
            SpendCapSource::Model(ProviderKind::ChatGptPlan)
        );
        assert_eq!(serde_json::to_value(&notice).unwrap(), json);
    }

    #[test]
    fn billing_refusal_is_not_capacity_or_transient() {
        let body = r#"{"type":"error","error":{"type":"billing_error","message":"spend limit reached (daily; resets 2026-11-11 00:00 UTC); raise your cap at https://spend.example.com/cap"}}"#;
        let cap = refusal(429, &HeaderMap::new(), body).unwrap();
        assert_eq!(cap.resets_at, Some("2026-11-11T00:00:00Z".parse().unwrap()));
        for text in [
            cap.to_string(),
            format!("Claude gateway API error (429 Too Many Requests): {body} (after 4 attempts)"),
        ] {
            assert!(!crate::llm::is_capacity_error(&text));
            assert!(!crate::llm::is_transient_error(&text));
            assert!(!crate::llm::is_retryable_error(&text));
        }
        assert!(!crate::llm::should_retry_http(429, body, 1));
    }

    #[test]
    fn structures_identify_spend_caps_at_any_status() {
        for (status, body) in [
            (
                400,
                r#"{"error":{"type":"billing_error","message":"spent"}}"#,
            ),
            (
                429,
                r#"{"error":{"code":"insufficient_quota","message":"spent"}}"#,
            ),
            (402, "Payment required"),
        ] {
            let cap = refusal(status, &HeaderMap::new(), body).unwrap();
            assert_eq!(cap.provider, ProviderKind::ClaudeGateway);
            assert!(cap.resets_at.is_none());
        }
        for (status, body) in [
            (429, r#"{"error":{"type":"rate_limit_error"}}"#),
            (529, "overloaded"),
            (429, r#"{"error":{"status":"RESOURCE_EXHAUSTED"}}"#),
            (403, "billing disabled"),
        ] {
            assert!(refusal(status, &HeaderMap::new(), body).is_none());
        }
    }

    #[test]
    fn reset_uses_later_of_clause_and_retry_after() {
        let body = r#"{"error":{"type":"billing_error","message":"resets 2026-11-11 00:00 UTC"}}"#;
        for (header, expected) in [
            ("30", "2026-11-11T00:00:00Z"),
            ("7200", "2026-11-11T01:00:00Z"),
            ("Wed, 11 Nov 2026 02:00:00 GMT", "2026-11-11T02:00:00Z"),
            ("bad", "2026-11-11T00:00:00Z"),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, header.parse().unwrap());
            assert_eq!(
                refusal(429, &headers, body).unwrap().resets_at,
                Some(expected.parse().unwrap())
            );
        }
    }
}
