use serde_json::Value;

use crate::engine::thread_events::billing_provider::{
    BillingAttribution, BillingEvidenceSource, BillingProvider, UnresolvedBillingReason,
};

pub const CLAUDE_INITIALIZE_SOURCE: &str = "claude-initialize";

pub fn claude_initialize_source() -> BillingEvidenceSource {
    BillingEvidenceSource::new(CLAUDE_INITIALIZE_SOURCE)
}

/// INVARIANT: The complete status section is built inside the serving CLI, after
/// wrapper and managed settings. Endpoint overrides appear as base URL
/// rows. Missing/changed schemas fail closed; no URL is retained.
pub fn claude_default_endpoint(status: &Value) -> bool {
    let Some(sections) = status["sections"].as_array() else {
        return false;
    };
    let sessions: Vec<_> = sections
        .iter()
        .filter(|s| s["title"] == "Session")
        .collect();
    let [session] = sessions.as_slice() else {
        return false;
    };
    let Some(rows) = session["rows"].as_array() else {
        return false;
    };
    rows.iter().all(|row| {
        row.is_object()
            && row["value"].is_string()
            && row.get("label").is_none_or(|label| {
                label
                    .as_str()
                    .is_some_and(|label| !label.to_ascii_lowercase().contains("base url"))
            })
    }) && ["Version", "Session ID", "cwd"].iter().all(|label| {
        rows.iter().any(|row| {
            row["label"] == *label && row["value"].as_str().is_some_and(|v| !v.is_empty())
        })
    })
}

pub fn claude_endpoint_checked(
    attribution: BillingAttribution,
    status_is_default: bool,
) -> BillingAttribution {
    if !status_is_default
        && matches!(attribution, BillingAttribution::Known { provider, .. } if provider != BillingProvider::ClaudeGateway)
    {
        BillingAttribution::unresolved(
            UnresolvedBillingReason::UnknownEndpoint,
            claude_initialize_source(),
        )
    } else {
        attribution
    }
}

/// INVARIANT: The account in the *running process's* initialize control reply.
/// Third-party transport wins over account/key fields: managed policy can
/// override a key or subscription present in the same environment.
pub fn claude_initialize(body: &Value) -> BillingAttribution {
    use BillingProvider as P;
    let source = claude_initialize_source();
    let account = &body["account"];
    let provider = match account["apiProvider"].as_str() {
        Some("gateway") => P::ClaudeGateway,
        Some("vertex") => P::Vertex,
        Some("bedrock") => P::Bedrock,
        Some("foundry") => P::Foundry,
        Some("firstParty") => {
            match account["apiKeySource"].as_str() {
                Some("ANTHROPIC_API_KEY" | "/login managed key") => P::Anthropic,
                None | Some("none" | "oauth")
                    if matches!(
                        account["tokenSource"].as_str(),
                        Some("claude-login" | "CLAUDE_CODE_OAUTH_TOKEN")
                    ) =>
                {
                    P::AnthropicSubscription
                }
                // INVARIANT: `none` alone also describes an unknown bearer token;
                // apiKeyHelper may front an arbitrary endpoint.
                _ => {
                    return BillingAttribution::unresolved(
                        UnresolvedBillingReason::UnknownAuthMethod,
                        source,
                    )
                }
            }
        }
        None => {
            return BillingAttribution::unresolved(UnresolvedBillingReason::MissingEvidence, source)
        }
        _ => {
            return BillingAttribution::unresolved(
                UnresolvedBillingReason::UnsupportedBackend,
                source,
            )
        }
    };
    BillingAttribution::known(provider, source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::thread_events::billing_provider::BillingMode;
    use serde_json::json;

    #[test]
    fn claude_endpoint_evidence_requires_a_complete_effective_status() {
        let session = |extra: Value| {
            json!({"sections":[{"title":"Session", "rows":[
                {"label":"Version", "value":"2.1.311"},
                {"label":"Session ID", "value":"fixture-session"},
                {"label":"cwd", "value":"/tmp/fixture"}, extra
            ]}]})
        };
        assert!(claude_default_endpoint(&session(
            json!({"label":"Auth token", "value":"fixture"})
        )));
        for status in [
            json!({}),
            json!({"sections":[]}),
            session(json!({"label":"Anthropic base URL","value":"https://example.com/private"})),
            session(json!({"label":"Vertex base URL","value":"https://example.com/private"})),
            session(json!(null)),
        ] {
            assert!(!claude_default_endpoint(&status));
        }
    }

    #[test]
    fn managed_transport_wins_over_a_subscription_or_key() {
        for (transport, expected) in [
            ("gateway", "claude-gateway"),
            ("vertex", "vertex"),
            ("bedrock", "bedrock"),
            ("foundry", "foundry"),
        ] {
            let evidence = claude_initialize(&json!({"account": {
                "apiProvider": transport, "apiKeySource": "ANTHROPIC_API_KEY",
                "subscriptionType": "max", "tokenSource": "claude-login"
            }}));
            assert_eq!(evidence.provider_id(), expected);
        }
    }

    #[test]
    fn first_party_auth_needs_positive_evidence() {
        for (key_source, subscription, expected) in [
            ("ANTHROPIC_API_KEY", "max", "anthropic"),
            ("/login managed key", "", "anthropic"),
            ("none", "max", "unknown"),
            ("oauth", "pro", "unknown"),
            ("none", "Claude API", "unknown"),
            ("apiKeyHelper", "max", "unknown"),
            ("", "", "unknown"),
        ] {
            let evidence = claude_initialize(&json!({"account": {
                "apiProvider": "firstParty", "apiKeySource": key_source,
                "subscriptionType": subscription
            }}));
            assert_eq!(evidence.provider_id(), expected);
        }
        for token_source in ["claude-login", "CLAUDE_CODE_OAUTH_TOKEN"] {
            let evidence = claude_initialize(&json!({"account": {
                "apiProvider": "firstParty", "apiKeySource": "none",
                "tokenSource": token_source, "subscriptionType": "Claude API"
            }}));
            assert_eq!(evidence.provider_id(), "anthropic-subscription");
            assert_eq!(evidence.billing_mode(), BillingMode::Plan);
        }
    }

    #[test]
    fn serialization_is_allowlisted_and_roundtrips() {
        let evidence = claude_initialize(&json!({"account": {
            "apiProvider": "gateway", "email": "person@example.com",
            "accessToken": "fixture-secret", "endpoint": "https://example.com/private"
        }}));
        let wire = serde_json::to_string(&evidence).unwrap();
        for forbidden in ["person@", "fixture-secret", "https:"] {
            assert!(!wire.contains(forbidden));
        }
        assert_eq!(
            serde_json::from_str::<BillingAttribution>(&wire).unwrap(),
            evidence
        );
    }
}
