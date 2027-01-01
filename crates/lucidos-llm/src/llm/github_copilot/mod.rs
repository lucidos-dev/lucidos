use chrono::{DateTime, Utc};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GitHubCopilotAccountInfo {
    pub enterprise_domain: Option<String>,
    pub github_login: Option<String>,
    pub signed_in_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct CopilotSessionToken {
    pub token: String,
    pub api_base_url: String,
    pub expires_at: DateTime<Utc>,
}

impl std::fmt::Debug for CopilotSessionToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopilotSessionToken")
            .field("token", &"<redacted>")
            .field("api_base_url", &self.api_base_url)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopilotTokenError {
    NotSignedIn,
    Unauthorized(String),
    NoCopilotSeat(String),
    Transport(String),
}

impl std::fmt::Display for CopilotTokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSignedIn => write!(
                f,
                "GitHub Copilot is not signed in ({SIGN_IN_LOCATION})."
            ),
            Self::Unauthorized(detail) => write!(
                f,
                "GitHub Copilot sign-in expired or was revoked. Sign in again in {SIGN_IN_LOCATION}: {detail}"
            ),
            Self::NoCopilotSeat(detail) => write!(
                f,
                "This GitHub account has no active Copilot subscription: {detail}"
            ),
            Self::Transport(detail) => write!(
                f,
                "Failed to refresh GitHub Copilot session token: {detail}"
            ),
        }
    }
}

impl std::error::Error for CopilotTokenError {}

pub const DEFAULT_GITHUB_DOMAIN: &str = "github.com";
const ENTERPRISE_DOMAIN_SUFFIX: &str = ".ghe.com";

pub const COPILOT_USER_AGENT: &str = "GitHubCopilotChat/0.35.0";
pub const COPILOT_EDITOR_VERSION: &str = "vscode/1.107.0";
pub const COPILOT_EDITOR_PLUGIN_VERSION: &str = "copilot-chat/0.35.0";
pub const COPILOT_INTEGRATION_ID: &str = "vscode-chat";

const SIGN_IN_LOCATION: &str = providers_settings!();

pub const fn copilot_headers() -> [(&'static str, &'static str); 4] {
    [
        ("User-Agent", COPILOT_USER_AGENT),
        ("Editor-Version", COPILOT_EDITOR_VERSION),
        ("Editor-Plugin-Version", COPILOT_EDITOR_PLUGIN_VERSION),
        ("Copilot-Integration-Id", COPILOT_INTEGRATION_ID),
    ]
}

/// INVARIANT: Copilot counts `X-Initiator: user` as a user-initiated premium
/// request and `X-Initiator: agent` as a tool-loop continuation, and requires
/// `Copilot-Vision-Request: true` when any image is present.
pub fn copilot_request_headers(
    is_agent_turn: bool,
    has_images: bool,
) -> Vec<(&'static str, &'static str)> {
    let mut headers = Vec::with_capacity(3);
    headers.push(("X-Initiator", if is_agent_turn { "agent" } else { "user" }));
    headers.push(("Openai-Intent", "conversation-edits"));
    if has_images {
        headers.push(("Copilot-Vision-Request", "true"));
    }
    headers
}

pub fn is_copilot_agent_turn(messages: &[crate::llm::provider::Message]) -> bool {
    let Some(last) = messages.last() else {
        return false;
    };
    if last.role != "user" {
        return true;
    }
    match &last.content {
        crate::llm::provider::MessageContent::Text(_) => false,
        crate::llm::provider::MessageContent::Blocks(blocks) => {
            !blocks.is_empty()
                && blocks
                    .iter()
                    .all(|b| matches!(b, crate::llm::provider::ContentBlock::ToolResult { .. }))
        }
    }
}

pub fn has_copilot_images(messages: &[crate::llm::provider::Message]) -> bool {
    messages.iter().any(|msg| match &msg.content {
        crate::llm::provider::MessageContent::Text(_) => false,
        crate::llm::provider::MessageContent::Blocks(blocks) => blocks
            .iter()
            .any(|b| matches!(b, crate::llm::provider::ContentBlock::Image { .. })),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopilotWireApi {
    AnthropicMessages,
    OpenAiResponses,
    OpenAiCompletions,
}

/// INVARIANT: Copilot serves Claude on Anthropic Messages, GPT and Grok on OpenAI
/// Responses, and Gemini on OpenAI Chat Completions (verified against pinned pi 1.7.0).
pub fn wire_api_for_model(wire_id: &str) -> CopilotWireApi {
    if wire_id.starts_with("claude-") {
        CopilotWireApi::AnthropicMessages
    } else if wire_id.starts_with("gpt-") || wire_id.starts_with("grok-") {
        CopilotWireApi::OpenAiResponses
    } else {
        CopilotWireApi::OpenAiCompletions
    }
}

/// INVARIANT: Copilot signs in only on a host GitHub owns: `github.com`, or a
/// subdomain of `ghe.com` (ADR 0960). Blank or `github.com` returns `Ok(None)`.
pub fn normalize_enterprise_domain(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host = without_scheme.trim_end_matches('/').to_ascii_lowercase();
    if host.is_empty() || host == DEFAULT_GITHUB_DOMAIN {
        return Ok(None);
    }
    let is_tenant = host
        .strip_suffix(ENTERPRISE_DOMAIN_SUFFIX)
        .is_some_and(|tenant| tenant.split('.').all(is_dns_label));
    if is_tenant {
        return Ok(Some(host));
    }
    Err(format!(
        "'{trimmed}' is not a GitHub address. GitHub Copilot signs in on {DEFAULT_GITHUB_DOMAIN} \
         or on your company's own address, such as company{ENTERPRISE_DOMAIN_SUFFIX}."
    ))
}

fn is_dns_label(label: &str) -> bool {
    !label.is_empty()
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Where the workspace's saved Copilot account signs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedCopilotHost {
    SignedOut,
    GitHub {
        enterprise_domain: Option<String>,
    },
    /// The saved address is not GitHub's. The account counts as signed out.
    Unusable {
        reason: String,
    },
}

impl SavedCopilotHost {
    pub fn of_saved_domain(saved: Option<&str>) -> Self {
        match normalize_enterprise_domain(saved) {
            Ok(enterprise_domain) => Self::GitHub { enterprise_domain },
            Err(_) => Self::Unusable {
                reason: format!(
                    "Lucidos stopped using the saved GitHub Copilot sign-in, because its address \
                     '{}' does not belong to GitHub. Sign in again.",
                    saved.unwrap_or_default()
                ),
            },
        }
    }

    pub async fn read(pool: &sqlx::PgPool) -> Result<Self, sqlx::Error> {
        let row: Option<Option<String>> =
            sqlx::query_scalar("SELECT enterprise_domain FROM github_copilot_accounts")
                .fetch_optional(pool)
                .await?;
        Ok(row.map_or(Self::SignedOut, |saved| {
            Self::of_saved_domain(saved.as_deref())
        }))
    }

    pub fn is_signed_in(&self) -> bool {
        matches!(self, Self::GitHub { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_domain_handles_default_and_ghe_hosts() {
        assert_eq!(normalize_enterprise_domain(None).unwrap(), None);
        assert_eq!(normalize_enterprise_domain(Some("")).unwrap(), None);
        assert_eq!(normalize_enterprise_domain(Some("   ")).unwrap(), None);
        assert_eq!(
            normalize_enterprise_domain(Some("github.com")).unwrap(),
            None
        );
        assert_eq!(
            normalize_enterprise_domain(Some("https://GitHub.com/")).unwrap(),
            None
        );
        assert_eq!(
            normalize_enterprise_domain(Some("https://Company.GHE.com/")).unwrap(),
            Some("company.ghe.com".to_string())
        );
        assert_eq!(
            normalize_enterprise_domain(Some("company.ghe.com")).unwrap(),
            Some("company.ghe.com".to_string())
        );
    }

    #[test]
    fn normalize_domain_rejects_paths_ports_and_invalid_hosts() {
        for bad in [
            "company.ghe.com/org",
            "company.ghe.com:8443",
            "user@company.ghe.com",
            "company.ghe.com?foo=1",
            "localhost",
            ".ghe.com",
            "company..ghe.com",
        ] {
            assert!(normalize_enterprise_domain(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn normalize_domain_accepts_only_hosts_github_owns() {
        for foreign in [
            "evil.example",
            "evilghe.com",
            "ghe.com",
            "company.ghe.com.evil.example",
            "github.com.evil.example",
            "api.github.com",
            "https://evil.example/",
            "-.ghe.com",
        ] {
            let error = normalize_enterprise_domain(Some(foreign)).expect_err(foreign);
            assert!(error.contains("github.com"), "{error}");
            assert!(error.contains(".ghe.com"), "{error}");
        }
    }

    #[test]
    fn wire_api_maps_each_model_family() {
        assert_eq!(
            wire_api_for_model("claude-opus-5.5"),
            CopilotWireApi::AnthropicMessages
        );
        assert_eq!(
            wire_api_for_model("gpt-6.2-sol"),
            CopilotWireApi::OpenAiResponses
        );
        assert_eq!(
            wire_api_for_model("grok-4.6"),
            CopilotWireApi::OpenAiResponses
        );
        assert_eq!(
            wire_api_for_model("gemini-4-neon"),
            CopilotWireApi::OpenAiCompletions
        );
    }
}
