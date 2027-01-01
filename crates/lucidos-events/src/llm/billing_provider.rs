use serde::{Deserialize, Serialize};

use super::ProviderKind;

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
    #[serde(rename = "openrouter")]
    OpenRouter,
    #[serde(rename = "xai")]
    XAi,
    OpencodeFree,
    Local,
    Typesafe,
    CloudflareWorkersAi,
    SystemOneCustom,
    GoogleAi,
}

impl From<ProviderKind> for BillingProvider {
    fn from(kind: ProviderKind) -> Self {
        match kind {
            ProviderKind::Vertex => Self::Vertex,
            ProviderKind::Anthropic => Self::Anthropic,
            ProviderKind::OpenAi => Self::Openai,
            ProviderKind::OpenRouter => Self::OpenRouter,
            ProviderKind::XAi => Self::XAi,
            ProviderKind::OpenCodeFree => Self::OpencodeFree,
            ProviderKind::Local => Self::Local,
            ProviderKind::ClaudeGateway => Self::ClaudeGateway,
            ProviderKind::ChatGptPlan => Self::ChatgptPlan,
            ProviderKind::GitHubCopilot => Self::GithubCopilot,
        }
    }
}

impl BillingProvider {
    pub const fn id(self) -> &'static str {
        match self {
            Self::ClaudeGateway => ProviderKind::ClaudeGateway.as_str(),
            Self::Vertex => ProviderKind::Vertex.as_str(),
            Self::Bedrock => "bedrock",
            Self::Foundry => "foundry",
            Self::Anthropic => ProviderKind::Anthropic.as_str(),
            Self::AnthropicSubscription => "anthropic-subscription",
            Self::Openai => ProviderKind::OpenAi.as_str(),
            Self::ChatgptPlan => ProviderKind::ChatGptPlan.as_str(),
            Self::GithubCopilot => ProviderKind::GitHubCopilot.as_str(),
            Self::OpenRouter => ProviderKind::OpenRouter.as_str(),
            Self::XAi => ProviderKind::XAi.as_str(),
            Self::OpencodeFree => ProviderKind::OpenCodeFree.as_str(),
            Self::Local => ProviderKind::Local.as_str(),
            Self::Typesafe => "typesafe",
            Self::CloudflareWorkersAi => "cloudflare-workers-ai",
            Self::SystemOneCustom => "system-one-custom",
            Self::GoogleAi => "google-ai",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ClaudeGateway => ProviderKind::ClaudeGateway.label(),
            Self::Vertex => ProviderKind::Vertex.label(),
            Self::Bedrock => "Amazon Bedrock",
            Self::Foundry => "Azure AI Foundry",
            Self::Anthropic => ProviderKind::Anthropic.label(),
            Self::AnthropicSubscription => "Claude subscription",
            Self::Openai => ProviderKind::OpenAi.label(),
            Self::ChatgptPlan => ProviderKind::ChatGptPlan.label(),
            Self::GithubCopilot => ProviderKind::GitHubCopilot.label(),
            Self::OpenRouter => ProviderKind::OpenRouter.label(),
            Self::XAi => ProviderKind::XAi.label(),
            Self::OpencodeFree => ProviderKind::OpenCodeFree.label(),
            Self::Local => ProviderKind::Local.label(),
            Self::Typesafe => "TypeSafe",
            Self::CloudflareWorkersAi => "Cloudflare Workers AI",
            Self::SystemOneCustom => "Custom System One",
            Self::GoogleAi => "Google AI",
        }
    }

    pub fn is_plan(self) -> bool {
        matches!(
            self,
            Self::AnthropicSubscription | Self::ChatgptPlan | Self::GithubCopilot
        )
    }
}
