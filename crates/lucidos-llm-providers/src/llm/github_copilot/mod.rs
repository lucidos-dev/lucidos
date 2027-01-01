mod account;
pub(crate) mod device_flow;
mod provider;

pub(crate) use account::tokens::{
    exchange_copilot_token, CopilotAccountReplacement, GitHubCopilotTokenCache,
};
pub(crate) use account::GitHubCopilotAccountStore;
pub(crate) use device_flow::{DeviceAuthorization, GitHubDeviceEndpoints, PollOutcome};
pub(crate) use provider::GitHubCopilotProvider;

use lucidos_engine::llm::github_copilot::{
    copilot_headers, copilot_request_headers, has_copilot_images, is_copilot_agent_turn,
    wire_api_for_model, CopilotSessionToken, CopilotWireApi, DEFAULT_GITHUB_DOMAIN,
};
pub(crate) use lucidos_engine::llm::github_copilot::{
    normalize_enterprise_domain, CopilotTokenError, GitHubCopilotAccountInfo, SavedCopilotHost,
};

use lucidos_engine::llm::provider_factory::CopilotSessionAccess;

const GITHUB_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
