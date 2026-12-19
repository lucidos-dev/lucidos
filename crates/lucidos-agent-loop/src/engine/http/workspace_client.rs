use crate::engine::http::workspace_resolver::CrossWorkspaceTarget;
pub use crate::engine::ports::agent_loop::{
    merge_caller_fields, post_signed_call, post_through_gateway, GatewayReply, ThroughGateway,
    WorkspaceCallCtx, CROSS_WORKSPACE_TIMEOUT,
};
use crate::engine::thread_events::SpawnVerdict;
use reqwest::Client;
use serde_json::Value;
use std::sync::LazyLock;
use std::time::Duration;
use uuid::Uuid;

pub(crate) fn build_cross_workspace_client(timeout: Duration) -> reqwest::Result<Client> {
    lucidos_local_token::client::client_builder()
        .timeout(timeout)
        .build()
}

pub fn cross_workspace_http_client() -> &'static Client {
    static CLIENT: LazyLock<Client> = LazyLock::new(|| {
        build_cross_workspace_client(CROSS_WORKSPACE_TIMEOUT)
            .expect("cross-workspace HTTP client builder")
    });
    &CLIENT
}

pub async fn workspace_post<B: serde::Serialize>(
    client: &Client,
    url: &str,
    body: &B,
    ctx: &WorkspaceCallCtx,
    target_workspace: &str,
) -> Result<reqwest::Response, Box<dyn std::error::Error + Send + Sync>> {
    let body_json = serde_json::to_value(body)?;
    let merged = merge_caller_fields(body_json, ctx);
    Ok(client
        .post(url)
        .header(
            crate::core::subprocess_origin::HEADER_TARGET_WORKSPACE,
            target_workspace,
        )
        .json(&merged)
        .send()
        .await?)
}

pub struct CrossWorkspaceSpawn<'a> {
    pub hook_args: &'a crate::core::event_hooks::HookArgs,
    pub prompt: &'a str,
    pub title: Option<&'a str>,
    pub folder: Option<&'a str>,
    pub coding_agent: Option<crate::runtime::CodingAgent>,
    pub model: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
}

/// INVARIANT: Build the `/api/v1/chat/stream` body for a cross-workspace coding-agent spawn.
///
/// Pre-generates `thread_id` (caller-supplied) so the caller can return a
/// workspace-qualified link without a second request. Mirrors the body shape of
/// `lucidos spawn-thread --coding-agent <backend>` (see
/// `crates/lucidos-cli/src/spawn_thread.rs`) so both paths land equivalent
/// threads in the receiving engine.
pub(crate) fn build_cross_workspace_coding_agent_body(
    cc_thread_id: Uuid,
    spawn: &CrossWorkspaceSpawn<'_>,
) -> Value {
    let mut body = serde_json::json!({
        "message": spawn.prompt,
        "thread_id": cc_thread_id.to_string(),
        "use_coding_agent": true,
    });
    let obj = body.as_object_mut().expect("json! built an object");
    for (key, value) in [
        ("title", spawn.title),
        ("folder", spawn.folder),
        ("cc_model", spawn.model),
        ("reasoning_effort", spawn.reasoning_effort),
    ] {
        if let Some(v) = value.filter(|s| !s.is_empty()) {
            obj.insert(key.into(), Value::String(v.to_string()));
        }
    }
    if !spawn.hook_args.is_empty() {
        obj.insert("hook_args".into(), serde_json::json!(spawn.hook_args));
    }
    if let Some(agent) = spawn.coding_agent {
        obj.insert(
            "coding_agent".into(),
            Value::String(agent.as_str().to_string()),
        );
    }
    body
}

/// INVARIANT: Spawn a coding-agent thread in another workspace.
///
/// POSTs to the target workspace's `/api/v1/chat/stream` with `use_coding_agent:
/// true` and the caller_* / mode fields merged in, through the gateway with
/// `verdict` when it can ([`post_through_gateway`]), else via `workspace_post`.
/// Returns the pre-generated `thread_id` on success so the caller can build
/// the user-facing link.
///
/// `gateway_port` names this engine's gateway, as for [`post_through_gateway`].
///
/// `scheme` is never hardcoded. Production passes `CrossWorkspaceTarget::proto`,
/// which `workspace_resolver` reads from the target's `.lucidos/ports`
/// (`PROTO=`, defaulting to `https`). Plain HTTP peers stay reachable when the
/// packaged gateway strips TLS. Tests pass "http" against a plain axum listener.
pub async fn spawn_coding_agent_in_workspace(
    client: &Client,
    target: &CrossWorkspaceTarget,
    spawn: &CrossWorkspaceSpawn<'_>,
    ctx: &WorkspaceCallCtx,
    scheme: &str,
    gateway_port: Option<&str>,
    verdict: &SpawnVerdict,
) -> Result<Uuid, String> {
    let cc_thread_id = Uuid::new_v4();
    let body = build_cross_workspace_coding_agent_body(cc_thread_id, spawn);
    let target_workspace = target
        .workspace_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match post_through_gateway(gateway_port, &target_workspace, body.clone(), ctx, verdict).await? {
        ThroughGateway::Replied(reply) if reply.status.is_success() => return Ok(cc_thread_id),
        ThroughGateway::Replied(reply) => {
            let text = String::from_utf8_lossy(&reply.body);
            return Err(format!(
                "cross-workspace call to {} through the gateway returned HTTP {}: {}",
                target_workspace, reply.status, text
            ));
        }
        ThroughGateway::Unavailable { reason } => crate::log_legacy!(
            "[WorkspaceClient] No gateway carries the call to {} ({}): posting directly, \
             where it lands unattested",
            target_workspace,
            reason
        ),
    }
    let url = format!(
        "{}/api/v1/chat/stream",
        lucidos_local_token::client::engine_origin(scheme, target.api_port)
    );
    let resp = workspace_post(client, &url, &body, ctx, &target_workspace)
        .await
        .map_err(|e| {
            format!(
                "cross-workspace POST to {} failed: {}{}",
                url,
                e,
                target.assumed_proto_note()
            )
        })?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "cross-workspace POST to {} returned HTTP {}: {}",
            url, status, text
        ));
    }
    Ok(cc_thread_id)
}

#[cfg(test)]
#[path = "workspace_client_tests.rs"]
mod tests;
