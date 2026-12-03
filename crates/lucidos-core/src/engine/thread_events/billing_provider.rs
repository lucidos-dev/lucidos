//! INVARIANT: Secret-free evidence of the backend a coding-agent process reports.
//!
//! Model ids, account directories and the engine's own provider settings are
//! deliberately not inputs. A caller must bind observations to the process
//! that produced the usage; these types establish no historical scope.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BillingProvider {
    ClaudeGateway,
    Vertex,
    Bedrock,
    Foundry,
    Anthropic,
    AnthropicSubscription,
    Openai,
    ChatgptPlan,
    GithubCopilot,
}

impl BillingProvider {
    pub fn id(self) -> &'static str {
        match self {
            Self::ClaudeGateway => "claude-gateway",
            Self::Vertex => "vertex",
            Self::Bedrock => "bedrock",
            Self::Foundry => "foundry",
            Self::Anthropic => "anthropic",
            Self::AnthropicSubscription => "anthropic-subscription",
            Self::Openai => "openai",
            Self::ChatgptPlan => "chatgpt-plan",
            Self::GithubCopilot => "github-copilot",
        }
    }

    pub fn is_plan(self) -> bool {
        matches!(
            self,
            Self::AnthropicSubscription | Self::ChatgptPlan | Self::GithubCopilot
        )
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BillingMode {
    TokenMetered,
    Plan,
    #[default]
    Unknown,
}

/// Opaque kebab-case tag naming the driver mechanism that produced a
/// [`BillingAttribution`], or `"unavailable"` when none was observed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BillingEvidenceSource(String);

impl BillingEvidenceSource {
    pub const UNAVAILABLE: &'static str = "unavailable";

    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn unavailable() -> Self {
        Self(Self::UNAVAILABLE.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnresolvedBillingReason {
    MissingEvidence,
    UnsupportedBackend,
    UnknownAuthMethod,
    UnknownEndpoint,
    ConflictingEvidence,
}

/// INVARIANT: Only allowlisted values survive parsing: no raw response, credential,
/// account identifier, email or endpoint is serializable through this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum BillingAttribution {
    Known {
        provider: BillingProvider,
        source: BillingEvidenceSource,
    },
    Unresolved {
        reason: UnresolvedBillingReason,
        source: BillingEvidenceSource,
    },
}

impl Default for BillingAttribution {
    fn default() -> Self {
        Self::Unresolved {
            reason: UnresolvedBillingReason::MissingEvidence,
            source: BillingEvidenceSource::unavailable(),
        }
    }
}

impl BillingAttribution {
    pub fn billing_mode(&self) -> BillingMode {
        match self {
            Self::Known { provider, .. } if provider.is_plan() => BillingMode::Plan,
            Self::Known {
                provider: BillingProvider::ClaudeGateway,
                ..
            }
            | Self::Unresolved { .. } => BillingMode::Unknown,
            Self::Known { .. } => BillingMode::TokenMetered,
        }
    }

    pub fn provider_id(&self) -> &'static str {
        match self {
            Self::Known { provider, .. } => provider.id(),
            Self::Unresolved { .. } => "unknown",
        }
    }

    pub fn known(provider: BillingProvider, source: BillingEvidenceSource) -> Self {
        Self::Known { provider, source }
    }

    pub fn unresolved(reason: UnresolvedBillingReason, source: BillingEvidenceSource) -> Self {
        Self::Unresolved { reason, source }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialization_is_allowlisted_and_roundtrips() {
        let evidence = BillingAttribution::known(
            BillingProvider::ClaudeGateway,
            BillingEvidenceSource::new("agent-initialize"),
        );
        let wire = serde_json::to_string(&evidence).unwrap();
        assert_eq!(
            serde_json::from_str::<BillingAttribution>(&wire).unwrap(),
            evidence
        );
        assert!(BillingProvider::ChatgptPlan.is_plan());
        assert!(BillingProvider::AnthropicSubscription.is_plan());
        assert!(!BillingProvider::Openai.is_plan());
        assert_eq!(BillingAttribution::default().provider_id(), "unknown");
    }
}
