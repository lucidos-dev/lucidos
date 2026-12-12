//! INVARIANT: Billing observations identify the backend without retaining account details.
//! A caller must bind observations to the process or route that produced the usage.

use serde::{Deserialize, Serialize};

pub use crate::llm::billing_provider::BillingProvider;
use crate::llm::ProviderKind;

/// The observed billing provider, or `unknown` when the evidence is inconclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RecordedProvider {
    Known(BillingProvider),
    Unresolved(UnknownRecordedProvider),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnknownRecordedProvider {
    #[serde(other)]
    Unknown,
}

impl RecordedProvider {
    pub const UNKNOWN: Self = Self::Unresolved(UnknownRecordedProvider::Unknown);

    pub const fn id(self) -> &'static str {
        match self {
            Self::Known(provider) => provider.id(),
            Self::Unresolved(UnknownRecordedProvider::Unknown) => "unknown",
        }
    }
}

impl Default for RecordedProvider {
    fn default() -> Self {
        Self::UNKNOWN
    }
}

impl From<BillingProvider> for RecordedProvider {
    fn from(provider: BillingProvider) -> Self {
        Self::Known(provider)
    }
}

impl From<ProviderKind> for RecordedProvider {
    fn from(kind: ProviderKind) -> Self {
        Self::Known(kind.into())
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BillingEvidenceSource {
    CodexAccount,
    ClaudeInitialize,
    PiModelRoute,
    CopilotAccount,
    Unavailable,
    #[serde(other)]
    Unknown,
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
            source: BillingEvidenceSource::Unavailable,
        }
    }
}

impl BillingAttribution {
    pub fn billing_mode(&self) -> BillingMode {
        match self {
            Self::Known { provider, .. } if provider.is_plan() => BillingMode::Plan,
            Self::Known {
                provider:
                    BillingProvider::ClaudeGateway
                    | BillingProvider::Local
                    | BillingProvider::OpencodeFree
                    | BillingProvider::SystemOneCustom,
                ..
            }
            | Self::Unresolved { .. } => BillingMode::Unknown,
            Self::Known { .. } => BillingMode::TokenMetered,
        }
    }

    pub fn recorded_provider(&self) -> RecordedProvider {
        match self {
            Self::Known { provider, .. } => RecordedProvider::Known(*provider),
            Self::Unresolved { .. } => RecordedProvider::UNKNOWN,
        }
    }

    pub fn provider_id(&self) -> &'static str {
        self.recorded_provider().id()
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
    fn billing_sources_read_legacy_values_without_retaining_them() {
        for (wire, expected) in [
            ("codex-account", BillingEvidenceSource::CodexAccount),
            ("claude-initialize", BillingEvidenceSource::ClaudeInitialize),
            ("pi-model-route", BillingEvidenceSource::PiModelRoute),
            ("copilot-account", BillingEvidenceSource::CopilotAccount),
            ("unavailable", BillingEvidenceSource::Unavailable),
            ("agent-initialize", BillingEvidenceSource::Unknown),
        ] {
            let json = serde_json::json!(wire);
            let source = serde_json::from_value::<BillingEvidenceSource>(json.clone()).unwrap();
            assert_eq!(source, expected);
            assert_eq!(
                serde_json::to_value(source).unwrap(),
                if source == BillingEvidenceSource::Unknown {
                    serde_json::json!("unknown")
                } else {
                    json
                }
            );
        }
    }

    #[test]
    fn recorded_providers_keep_their_canonical_ids() {
        use BillingProvider as P;
        let billing_only = [
            P::Bedrock,
            P::Foundry,
            P::AnthropicSubscription,
            P::Typesafe,
            P::CloudflareWorkersAi,
            P::SystemOneCustom,
            P::GoogleAi,
        ];
        for kind in ProviderKind::ALL {
            assert_eq!(BillingProvider::from(kind).id(), kind.as_str());
        }
        for provider in ProviderKind::ALL
            .map(P::from)
            .into_iter()
            .chain(billing_only)
        {
            let recorded = RecordedProvider::Known(provider);
            let wire = serde_json::to_value(recorded).unwrap();
            assert_eq!(wire, provider.id());
            assert_eq!(
                serde_json::from_value::<RecordedProvider>(wire).unwrap(),
                recorded
            );
        }
        assert_eq!(
            serde_json::to_value(RecordedProvider::UNKNOWN).unwrap(),
            "unknown"
        );
    }

    #[test]
    fn serialization_is_allowlisted_and_roundtrips() {
        let evidence = BillingAttribution::known(
            BillingProvider::ClaudeGateway,
            BillingEvidenceSource::ClaudeInitialize,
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
