use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const GATEWAY_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct ListedWorkspace {
    pub id: String,
    pub name: String,
    path: String,
    port: u16,
    #[doc(hidden)]
    pub health: String,
    autostart: bool,
    /// INVARIANT: Who made it, as the gateway's registry records it. An older gateway
    /// sends none, which reads as `unknown`: protected.
    #[serde(default = "unknown_origin")]
    #[doc(hidden)]
    pub origin: String,
    #[serde(default)]
    pub machine_made: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<WorkspaceCreator>,
}

/// The workspace and thread that made a workspace, from the gateway registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCreator {
    pub workspace_id: String,
    pub thread_id: String,
}

fn unknown_origin() -> String {
    "unknown".into()
}

pub async fn list_from_gateway(
    gateway_port: &str,
    deadline: Duration,
) -> Result<Vec<ListedWorkspace>, WorkspaceListError> {
    let fetch = crate::engine::gateway_control::fetch_control(gateway_port, "/workspaces");
    let body = match tokio::time::timeout(deadline, fetch).await {
        Ok(Ok(body)) => body,
        Ok(Err(why)) => return Err(list_error(StatusCode::BAD_GATEWAY, why)),
        Err(_) => {
            return Err(list_error(
                StatusCode::GATEWAY_TIMEOUT,
                format!("gateway on :{gateway_port} did not answer within {deadline:?}"),
            ))
        }
    };
    project(&body).map_err(|why| list_error(StatusCode::BAD_GATEWAY, why))
}

#[doc(hidden)]
pub fn project(listing: &str) -> Result<Vec<ListedWorkspace>, String> {
    #[derive(Deserialize)]
    struct Listing {
        workspaces: Vec<ListedWorkspace>,
    }
    serde_json::from_str::<Listing>(listing)
        .map(|listing| listing.workspaces)
        .map_err(|e| format!("the gateway listing is not one this engine reads ({e})"))
}

fn list_error(status: StatusCode, detail: String) -> WorkspaceListError {
    crate::log_legacy!("[Workspaces] {}", detail);
    WorkspaceListError {
        status,
        message: format!("Could not list workspaces: {detail}"),
    }
}

#[derive(Debug)]
pub struct WorkspaceListError {
    pub status: StatusCode,
    pub message: String,
}
