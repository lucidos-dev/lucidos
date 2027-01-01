use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderError {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderErrorCode {
    MisalignmentPolicyViolation,
    CyberPolicy,
    BioPolicy,
    ContextWindowExceeded,
    UsageLimitExceeded,
    RateLimitExceeded,
    ModelNotFound,
    PolicyCapacityUnavailable,
    FlexUnavailable,
    SessionBudgetExceeded,
    Other(String),
}

impl ProviderErrorCode {
    fn from_wire(code: &str) -> Self {
        match code {
            "misalignment_policy_violation" => Self::MisalignmentPolicyViolation,
            "cyber_policy" => Self::CyberPolicy,
            "bio_policy" => Self::BioPolicy,
            "context_window_exceeded" => Self::ContextWindowExceeded,
            "usage_limit_exceeded" => Self::UsageLimitExceeded,
            "rate_limit_exceeded" => Self::RateLimitExceeded,
            "model_not_found" => Self::ModelNotFound,
            "policy_capacity_unavailable" => Self::PolicyCapacityUnavailable,
            "flex_unavailable" => Self::FlexUnavailable,
            "session_budget_exceeded" => Self::SessionBudgetExceeded,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn is_policy_block(&self) -> bool {
        self.policy_name().is_some()
    }

    pub fn policy_name(&self) -> Option<&'static str> {
        match self {
            Self::MisalignmentPolicyViolation => Some("potentially unintended activity"),
            Self::CyberPolicy => Some("cybersecurity policy"),
            Self::BioPolicy => Some("biosecurity policy"),
            _ => None,
        }
    }
}

impl ProviderError {
    pub fn kind(&self) -> ProviderErrorCode {
        ProviderErrorCode::from_wire(&self.code)
    }

    pub fn is_policy_block(&self) -> bool {
        self.kind().is_policy_block()
    }

    pub fn policy_name(&self) -> Option<&'static str> {
        self.kind().policy_name()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_policy_code_has_a_policy_name() {
        let named = |code: &str| {
            ProviderError {
                code: code.to_string(),
                detail: None,
                status: None,
            }
            .policy_name()
        };
        assert_eq!(
            named("misalignment_policy_violation"),
            Some("potentially unintended activity")
        );
        assert_eq!(named("cyber_policy"), Some("cybersecurity policy"));
        assert_eq!(named("bio_policy"), Some("biosecurity policy"));
        assert_eq!(named("rate_limit_exceeded"), None);
        assert_eq!(named("brand_new_failure"), None);
    }

    #[test]
    fn an_old_payload_without_detail_or_status_deserializes() {
        let provider_error: ProviderError =
            serde_json::from_value(json!({ "code": "cyber_policy" })).unwrap();
        assert_eq!(provider_error.detail, None);
        assert_eq!(provider_error.status, None);
        assert_eq!(
            serde_json::to_value(&provider_error).unwrap(),
            json!({ "code": "cyber_policy" })
        );
    }
}
