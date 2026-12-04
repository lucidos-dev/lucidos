use serde_json::Value;

use crate::engine::thread_events::billing_provider::{
    BillingAttribution, BillingEvidenceSource, BillingProvider, UnresolvedBillingReason,
};

pub(super) const ACCOUNT_READ: &str = "account/read";
pub(super) const MODEL_PROVIDER_LIST: &str = "modelProvider/list";
pub(super) const BILLING_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexModelProvider {
    OpenAi,
    Other,
}

impl CodexModelProvider {
    pub fn from_thread_response(response: &Value) -> Option<Self> {
        let provider = response
            .get("modelProvider")
            .or_else(|| response["thread"].get("modelProvider"))?
            .as_str()?;
        match provider {
            "" => None,
            "openai" => Some(Self::OpenAi),
            _ => Some(Self::Other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexEndpointConfig {
    Unknown,
    ExplicitDefaults,
    BuiltinCompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexProviderEndpoints {
    Unavailable,
    BuiltinDefaults,
    Other,
}

impl CodexEndpointConfig {
    pub fn read(response: &Value) -> Self {
        if codex_default_endpoints(response) {
            return Self::ExplicitDefaults;
        }
        let config = &response["config"];
        let optional_object = |v: &Value| v.is_null() || v.is_object();
        let optional_builtin = |v: &Value| {
            v.is_null()
                || v.as_str()
                    .is_some_and(|v| v.trim_end_matches('/') == "https://api.openai.com/v1")
        };
        if config.is_object()
            && config["chatgpt_base_url"]
                .as_str()
                .is_some_and(|v| v.trim_end_matches('/') == "https://chatgpt.com/backend-api")
            && optional_object(&config["model_providers"])
            && optional_object(&config["model_providers"]["openai"])
            && optional_builtin(&config["openai_base_url"])
            && optional_builtin(&config["model_providers"]["openai"]["base_url"])
        {
            Self::BuiltinCompatible
        } else {
            Self::Unknown
        }
    }

    pub fn is_default(self, providers: CodexProviderEndpoints) -> bool {
        matches!(
            (self, providers),
            (Self::ExplicitDefaults, CodexProviderEndpoints::Unavailable)
                | (
                    Self::ExplicitDefaults | Self::BuiltinCompatible,
                    CodexProviderEndpoints::BuiltinDefaults
                )
        )
    }
}

impl CodexProviderEndpoints {
    pub fn read(response: &Value) -> Self {
        let Some(data) = response["data"].as_array() else {
            return Self::Other;
        };
        let openai: Vec<_> = data.iter().filter(|row| row["id"] == "openai").collect();
        let [provider] = openai.as_slice() else {
            return Self::Other;
        };
        // INVARIANT: The typed builtin has no auth or routing settings. Its null baseUrl
        // selects the auth-dependent builtin endpoint, not a missing report.
        if response["defaultProviderId"] == "openai"
            && provider["settings"] == serde_json::json!({"type": "openai"})
            && provider.get("baseUrl").is_some_and(|url| {
                url.is_null()
                    || url
                        .as_str()
                        .is_some_and(|url| url.trim_end_matches('/') == "https://api.openai.com/v1")
            })
        {
            Self::BuiltinDefaults
        } else {
            Self::Other
        }
    }
}

// INVARIANT: Older servers can omit inherited endpoint overrides from config/read.
// Absence is not evidence of default routing.
pub fn codex_default_endpoints(response: &Value) -> bool {
    let config = &response["config"];
    if !config.is_object() {
        return false;
    }
    let builtin = |value: &Value, builtin: &str| match value {
        Value::String(value) => value.trim_end_matches('/') == builtin,
        _ => false,
    };
    builtin(&config["openai_base_url"], "https://api.openai.com/v1")
        && builtin(
            &config["model_providers"]["openai"]["base_url"],
            "https://api.openai.com/v1",
        )
        && builtin(
            &config["chatgpt_base_url"],
            "https://chatgpt.com/backend-api",
        )
}

pub fn codex_endpoint_checked(
    attribution: BillingAttribution,
    config_is_default: bool,
) -> BillingAttribution {
    if !config_is_default && matches!(attribution, BillingAttribution::Known { .. }) {
        BillingAttribution::unresolved(
            UnresolvedBillingReason::UnknownEndpoint,
            BillingEvidenceSource::CodexAccount,
        )
    } else {
        attribution
    }
}

pub fn codex_account(
    model_provider: Option<CodexModelProvider>,
    body: &Value,
) -> BillingAttribution {
    use UnresolvedBillingReason as R;
    let source = BillingEvidenceSource::CodexAccount;
    match model_provider {
        None => BillingAttribution::unresolved(R::MissingEvidence, source),
        Some(CodexModelProvider::OpenAi) => match body["account"]["type"].as_str() {
            Some("apiKey") if body["requiresOpenaiAuth"].as_bool() == Some(true) => {
                BillingAttribution::known(BillingProvider::Openai, source)
            }
            Some("chatgpt") if body["requiresOpenaiAuth"].as_bool() == Some(true) => {
                BillingAttribution::known(BillingProvider::ChatgptPlan, source)
            }
            _ => BillingAttribution::unresolved(R::UnknownAuthMethod, source),
        },
        Some(CodexModelProvider::Other) => {
            BillingAttribution::unresolved(R::UnsupportedBackend, source)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_thread_provider_without_guessing_from_the_model() {
        for (response, expected) in [
            (
                json!({"modelProvider":"openai"}),
                Some(CodexModelProvider::OpenAi),
            ),
            (
                json!({"thread":{"modelProvider":"openai"}}),
                Some(CodexModelProvider::OpenAi),
            ),
            (
                json!({"modelProvider":"custom","thread":{"modelProvider":"openai"}}),
                Some(CodexModelProvider::Other),
            ),
            (json!({"modelProvider":null}), None),
            (json!({"modelProvider":""}), None),
            (json!({"model":"gpt-5.4"}), None),
        ] {
            assert_eq!(
                CodexModelProvider::from_thread_response(&response),
                expected
            );
        }
    }

    #[test]
    fn codex_openai_transport_alone_does_not_prove_billing() {
        for (auth, expected) in [
            ("apiKey", "openai"),
            ("chatgpt", "chatgpt-plan"),
            ("future-auth", "unknown"),
        ] {
            let body = json!({"requiresOpenaiAuth": true, "account": {"type": auth}});
            assert_eq!(
                codex_account(Some(CodexModelProvider::OpenAi), &body).provider_id(),
                expected
            );
            assert_eq!(
                codex_account(Some(CodexModelProvider::Other), &body).provider_id(),
                "unknown"
            );
        }
        assert_eq!(
            codex_account(Some(CodexModelProvider::OpenAi), &json!({})).provider_id(),
            "unknown"
        );
    }

    #[test]
    fn codex_typed_builtin_report_resolves_sparse_native_config() {
        let config = CodexEndpointConfig::read(&json!({"config": {
            "chatgpt_base_url": "https://chatgpt.com/backend-api"
        }}));
        let providers = json!({"defaultProviderId":"openai", "data":[{
            "id":"openai", "baseUrl":null, "settings":{"type":"openai"}
        }]});
        assert!(config.is_default(CodexProviderEndpoints::read(&providers)));
        assert!(!config.is_default(CodexProviderEndpoints::Unavailable));
        for auth in ["apiKey", "chatgpt"] {
            let attribution = codex_endpoint_checked(
                codex_account(
                    Some(CodexModelProvider::OpenAi),
                    &json!({"requiresOpenaiAuth":true,"account":{"type":auth}}),
                ),
                config.is_default(CodexProviderEndpoints::read(&providers)),
            );
            assert_eq!(
                attribution.provider_id(),
                if auth == "apiKey" {
                    "openai"
                } else {
                    "chatgpt-plan"
                }
            );
        }
        for invalid in [
            json!({}),
            json!({"defaultProviderId":"custom","data":providers["data"]}),
            json!({"defaultProviderId":"openai","data":[]}),
            json!({"defaultProviderId":"openai","data":[providers["data"][0],providers["data"][0]]}),
            json!({"defaultProviderId":"openai","data":[{"id":"openai","settings":{"type":"openai"}}]}),
            json!({"defaultProviderId":"openai","data":[{"id":"openai","baseUrl":null,"settings":{"type":"customGateway"}}]}),
            json!({"defaultProviderId":"openai","data":[{"id":"openai","baseUrl":"https://example.com/v1","settings":{"type":"openai"}}]}),
        ] {
            assert!(!config.is_default(CodexProviderEndpoints::read(&invalid)));
        }
        for invalid in [
            json!({}),
            json!({"config":{}}),
            json!({"config":{"chatgpt_base_url":"https://example.com"}}),
            json!({"config":{"chatgpt_base_url":"https://chatgpt.com/backend-api","openai_base_url":"https://example.com/v1"}}),
            json!({"config":{"chatgpt_base_url":"https://chatgpt.com/backend-api","model_providers":[]}}),
            json!({"config":{"chatgpt_base_url":"https://chatgpt.com/backend-api","model_providers":{"openai":{"base_url":"https://example.com/v1"}}}}),
        ] {
            assert!(!CodexEndpointConfig::read(&invalid)
                .is_default(CodexProviderEndpoints::read(&providers)));
        }
    }

    #[test]
    fn codex_custom_endpoints_do_not_inherit_builtin_billing() {
        let account = json!({"requiresOpenaiAuth": true, "account": {"type": "apiKey"}});
        for config in [
            json!({}),
            json!({"config": {}}),
            json!({"config": {"openai_base_url": null}}),
            json!({"config": {"openai_base_url": "https://example.com/v1"}}),
            json!({"config": {"model_providers": {"openai": {"base_url": "https://example.com/v1"}}}}),
        ] {
            let evidence = codex_endpoint_checked(
                codex_account(Some(CodexModelProvider::OpenAi), &account),
                codex_default_endpoints(&config),
            );
            assert_eq!(evidence.provider_id(), "unknown");
        }
        let explicit = json!({"config": {
            "openai_base_url": "https://api.openai.com/v1",
            "model_providers": {"openai": {"base_url": "https://api.openai.com/v1"}},
            "chatgpt_base_url": "https://chatgpt.com/backend-api"
        }});
        assert!(codex_default_endpoints(&explicit));
        assert!(
            CodexEndpointConfig::read(&explicit).is_default(CodexProviderEndpoints::Unavailable)
        );
        assert!(!CodexEndpointConfig::read(&explicit).is_default(CodexProviderEndpoints::Other));
    }
}
