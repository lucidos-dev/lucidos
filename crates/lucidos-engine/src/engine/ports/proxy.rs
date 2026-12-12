//! Tier-4 port for `lucidos-api-proxy` (Wave D).
//!
//! Registered once at boot by `lucidos-engine-bin/src/wiring/proxy.rs`.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use uuid::Uuid;

use crate::api_shared::{ModelProxyInfo, ModelProxyProtocol};
use crate::engine::LucidosEngine;
use crate::llm::judgment::TYPESAFE_CREDENTIAL_SERVICE;
use crate::llm::ProviderKind;

/// Who owns a billable model call forwarded through the proxy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CostOwner {
    pub thread: Option<Uuid>,
    pub trigger: Option<String>,
}

/// Live configuration state of one engine-owned builtin provider proxy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuiltinProxyState {
    Configured {
        base_url: String,
        injects_auth: bool,
    },
    NotConfigured,
    Unknown,
}

pub const BUILTIN_PROXY_SPECS: &[(&str, &[&str])] = &[
    ("anthropic", &["claude"]),
    ("claude-gateway", &[]),
    ("local", &[]),
    ("openai", &["gpt", "chatgpt"]),
    ("openrouter", &[]),
    (TYPESAFE_CREDENTIAL_SERVICE, &["jev"]),
    ("vertex", &["vertexai", "googlevertex"]),
    ("xai", &["grok"]),
];

pub fn normalized_service_name(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub fn builtin_proxy_name_for_service(service_name: &str) -> Option<&'static str> {
    let wanted = normalized_service_name(service_name);
    if wanted.is_empty() {
        return None;
    }
    BUILTIN_PROXY_SPECS
        .iter()
        .find(|(name, aliases)| {
            std::iter::once(*name)
                .chain(aliases.iter().copied())
                .any(|spelling| normalized_service_name(spelling) == wanted)
        })
        .map(|(name, _)| *name)
}

pub fn model_proxy_info(provider: &str, wire_id: &str) -> Option<ModelProxyInfo> {
    let kind = ProviderKind::from_name(provider)?;
    let proxy_name = builtin_proxy_name_for_service(kind.as_str())?;
    let protocol = match kind {
        ProviderKind::Anthropic | ProviderKind::ClaudeGateway => {
            ModelProxyProtocol::AnthropicMessages
        }
        ProviderKind::OpenAi if crate::llm::openai_wire::uses_responses_api(wire_id) => {
            ModelProxyProtocol::OpenaiResponses
        }
        ProviderKind::OpenAi
        | ProviderKind::OpenRouter
        | ProviderKind::XAi
        | ProviderKind::Local => ModelProxyProtocol::OpenaiChatCompletions,
        ProviderKind::Vertex if crate::llm::claude_model::is_vertex_claude_model(wire_id) => {
            ModelProxyProtocol::VertexAnthropic
        }
        ProviderKind::Vertex => ModelProxyProtocol::VertexGoogle,
        ProviderKind::OpenCodeFree | ProviderKind::ChatGptPlan | ProviderKind::GitHubCopilot => {
            return None
        }
    };
    Some(ModelProxyInfo {
        name: proxy_name.to_string(),
        protocol,
        request_defaults: std::iter::once(None)
            .chain(
                crate::llm::reasoning::supported_efforts(kind, wire_id)
                    .iter()
                    .map(|effort| Some(*effort)),
            )
            .map(|effort| {
                let defaults = match protocol {
                    ModelProxyProtocol::AnthropicMessages | ModelProxyProtocol::VertexAnthropic => {
                        crate::llm::anthropic_wire::sdk_request_defaults(
                            wire_id,
                            effort,
                            protocol == ModelProxyProtocol::VertexAnthropic,
                        )
                    }
                    ModelProxyProtocol::VertexGoogle => {
                        crate::llm::vertex_defaults::sdk_request_defaults(wire_id, effort)
                    }
                    _ => serde_json::json!({ "body": {}, "headers": {} }),
                };
                (effort.unwrap_or("").to_string(), defaults)
            })
            .collect(),
    })
}

pub fn base_includes_v1(base_url: &str) -> bool {
    reqwest::Url::parse(base_url)
        .ok()
        .and_then(|url| url.path_segments().map(|mut s| s.any(|seg| seg == "v1")))
        .unwrap_or(false)
}

pub fn request_path_has_traversal(path: &str) -> bool {
    path.split('/').any(segment_is_parent) || path.contains('\\')
}

fn segment_is_parent(segment: &str) -> bool {
    segment.to_ascii_lowercase().replace("%2e", ".") == ".."
}

#[async_trait]
pub trait ProxyPort: Send + Sync {
    fn handshake_script_paths(&self, workspace_path: &Path) -> Vec<String>;

    async fn reload_proxy_modules(
        &self,
        engine: &LucidosEngine,
        workspace_path: &Path,
    ) -> Result<Vec<String>, String>;

    fn builtin_proxy_name_for_service(&self, service_name: &str) -> Option<&'static str>;

    async fn builtin_proxy_state_by_name(
        &self,
        engine: &Arc<LucidosEngine>,
        proxy_name: &str,
    ) -> BuiltinProxyState;

    async fn render_builtin_proxies_block(&self, engine: &Arc<LucidosEngine>) -> String;

    fn model_proxy_info(&self, provider: &str, wire_id: &str) -> Option<ModelProxyInfo>;

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_named_proxy(
        &self,
        engine: &Arc<LucidosEngine>,
        workspace_path: &Path,
        name: &str,
        method: Method,
        path: String,
        query: Option<String>,
        headers: HeaderMap,
        body: Bytes,
        cost_owner: CostOwner,
    ) -> Result<Response, (StatusCode, String)>;
}

impl LucidosEngine {
    pub fn register_proxy_port(&self, port: Arc<dyn ProxyPort>) {
        let _ = self.proxy_port.set(port);
    }

    pub fn proxy_port(&self) -> Option<&Arc<dyn ProxyPort>> {
        self.proxy_port.get()
    }
}
