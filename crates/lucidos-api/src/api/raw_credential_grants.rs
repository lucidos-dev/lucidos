use super::*;
use crate::api::error::ApiError;
use crate::core::raw_credential_grants::{
    GrantSubject, RawCredentialGrant, RawCredentialGrantStore, RawUse,
};

#[derive(Serialize)]
pub(super) struct GrantsResponse {
    grants: Vec<DisplayGrant>,
}

#[derive(Serialize)]
struct DisplayGrant {
    #[serde(flatten)]
    grant: RawCredentialGrant,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_name: Option<String>,
}

pub(super) async fn list_grants(
    State(state): State<AppState>,
) -> Result<Json<GrantsResponse>, ApiError> {
    let grants = RawCredentialGrantStore::list(&state.pool)
        .await
        .map_err(|e| ApiError::internal(format!("Failed to list raw credential grants: {e}")))?;
    let mut display = Vec::with_capacity(grants.len());
    for grant in grants {
        let app_name = match &grant.subject {
            GrantSubject::App { app_id } => match state.app_manager.get_app(app_id) {
                Ok(app) => Some(app.name),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => {
                    return Err(ApiError::internal(format!(
                        "Could not read app {app_id:?}: {e}"
                    )))
                }
            },
        };
        display.push(DisplayGrant { grant, app_name });
    }
    Ok(Json(GrantsResponse { grants: display }))
}

#[derive(Serialize)]
pub(super) struct UsesResponse {
    uses: Vec<RawUse>,
}

pub(super) async fn list_uses(
    State(state): State<AppState>,
) -> Result<Json<UsesResponse>, ApiError> {
    let uses = crate::core::raw_credential_grants::inventory(&state.pool, &state.workspace_path)
        .await
        .map_err(|e| ApiError::internal(format!("Failed to read raw credential uses: {e}")))?;
    Ok(Json(UsesResponse { uses }))
}

#[derive(Deserialize)]
pub(super) struct RevokeQuery {
    id: Uuid,
}

fn require_owner_to_revoke(headers: &HeaderMap) -> Result<(), ApiError> {
    crate::api::actor::require_attested_owner(
        headers,
        "An agent cannot revoke a raw credential grant, since that changes an app's access. Ask the user to revoke it in Settings, Accounts, Credentials.",
    )
}

pub(super) async fn revoke(
    State(state): State<AppState>,
    Query(query): Query<RevokeQuery>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = crate::api::actor::require_user_actor(&headers, &state.pool, None).await?;
    require_owner_to_revoke(&headers)?;
    let revoked = RawCredentialGrantStore::revoke(
        &state.pool,
        &state.engine.event_bus,
        query.id,
        Some(actor),
    )
    .await
    .map_err(|e| ApiError::internal(format!("Failed to revoke the raw credential grant: {e}")))?;
    match revoked {
        Some(_) => Ok(Json(serde_json::json!({ "revoked": 1 }))),
        None => Err(ApiError::not_found("Raw credential grant not found")),
    }
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/raw-credential-grants", get(list_grants).delete(revoke))
        .route("/raw-credential-uses", get(list_uses))
}

#[cfg(test)]
#[path = "raw_credential_grants_tests.rs"]
mod tests;
