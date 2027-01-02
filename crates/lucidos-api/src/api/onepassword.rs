//! INVARIANT: Settings, 1Password: the workspace's service account, which reads every
//! *secret reference*.
//!
//! The token is a credential of type `onepassword_service_account`. These
//! routes own it, not the generic credential routes. So a new `op` path keeps
//! the stored token, and the token never goes back out. Every route is
//! host-only (`app_reach`), and the three that write or use the token take
//! only the owner at a registered device.

use super::error::ApiError;
use super::secret_reveal::{reveal_request_allowed, RefererRule};
use super::*;
use crate::core::secret_reference::op::{list_vaults, ServiceAccount, VaultCheck, OP_TIMEOUT};
use crate::core::secret_reference::ResolveFailure;
use crate::core::{AuthType, CredentialStore};
use crate::engine::thread_events::MessageOrigin;

const SERVICE_NAME: &str = "1password-service-account";

#[derive(Serialize)]
pub(super) struct OnepasswordStatus {
    saved: bool,
    cli_path: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct SaveOnepasswordRequest {
    #[serde(default)]
    token: String,
    #[serde(default)]
    cli_path: String,
}

pub(super) async fn require_owner(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<MessageOrigin, ApiError> {
    let act = "manage the 1Password service account";
    if !reveal_request_allowed(headers, RefererRule::Required) {
        log_legacy!("[1Password] refused a service account request from an app document");
        return Err(crate::api::actor::OwnerGateRefusal::AppDocument.render(act));
    }
    crate::api::actor::require_owner_device(
        headers,
        &state.pool,
        &state.engine.event_bus,
        None,
        act,
    )
    .await
}

async fn stored_account(pool: &PgPool) -> Result<Option<ServiceAccount>, ApiError> {
    CredentialStore::onepassword_service_account(pool)
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to read the 1Password service account: {e}"),
            )
        })
}

async fn get_onepassword(
    State(state): State<AppState>,
) -> Result<Json<OnepasswordStatus>, ApiError> {
    let account = stored_account(&state.pool).await?;
    Ok(Json(OnepasswordStatus {
        saved: account.is_some(),
        cli_path: account.and_then(|account| account.cli_path),
    }))
}

async fn save_onepassword(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SaveOnepasswordRequest>,
) -> Result<StatusCode, ApiError> {
    let actor = require_owner(&state, &headers).await?;
    let token = match request.token.trim() {
        "" => stored_account(&state.pool)
            .await?
            .map(|account| account.token)
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "Paste the service account token first",
                )
            })?,
        pasted => pasted.to_string(),
    };
    let cli_path = Some(request.cli_path.trim().to_string()).filter(|path| !path.is_empty());
    let payload = serde_json::to_string(&ServiceAccount { token, cli_path })
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    crate::core::credentials::check_secret_references(
        &state.pool,
        AuthType::OnepasswordServiceAccount,
        &payload,
    )
    .await
    .map_err(|reason| ApiError::new(StatusCode::BAD_REQUEST, reason))?;
    CredentialStore::upsert(
        &state.pool,
        &state.engine.event_bus,
        SERVICE_NAME,
        &[],
        AuthType::OnepasswordServiceAccount,
        &payload,
        None,
        None,
        Some(actor),
    )
    .await
    .map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to save the 1Password service account: {e}"),
        )
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_onepassword(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let actor = require_owner(&state, &headers).await?;
    let failed = |e: sqlx::Error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to remove the 1Password service account: {e}"),
        )
    };
    let accounts = CredentialStore::list(&state.pool)
        .await
        .map_err(failed)?
        .into_iter()
        .filter(|credential| credential.auth_type == AuthType::OnepasswordServiceAccount);
    for account in accounts {
        CredentialStore::delete(
            &state.pool,
            &state.engine.event_bus,
            account.id,
            Some(actor.clone()),
        )
        .await
        .map_err(failed)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn test_onepassword(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<VaultCheck>, ApiError> {
    require_owner(&state, &headers).await?;
    let account = stored_account(&state.pool).await?.ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "No 1Password service account is saved",
        )
    })?;
    list_vaults(&account, OP_TIMEOUT)
        .await
        .map(Json)
        .map_err(|failure| {
            let status = match failure {
                ResolveFailure::Definitive(_) => StatusCode::UNPROCESSABLE_ENTITY,
                ResolveFailure::Transport(_) => StatusCode::BAD_GATEWAY,
            };
            ApiError::new(status, failure.to_string())
        })
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/onepassword",
            get(get_onepassword)
                .put(save_onepassword)
                .delete(delete_onepassword),
        )
        .route("/onepassword/test", post(test_onepassword))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::permission_requests::test_fixtures::agent_headers;
    use crate::api::permission_requests::tests::permission_test_state;
    use crate::test_support::{boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db};
    use tower::ServiceExt;

    #[tokio::test]
    async fn every_token_route_refuses_a_caller_that_is_not_the_owner() {
        if !in_engine_child(
            "api::onepassword::tests::every_token_route_refuses_a_caller_that_is_not_the_owner",
        )
        .await
        {
            return;
        }
        let (_pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
        let headers = HeaderMap::new();
        let gate = require_owner(&state, &headers)
            .await
            .expect_err("a caller naming no device is not the owner");

        let save = save_onepassword(
            State(state.clone()),
            headers.clone(),
            Json(SaveOnepasswordRequest {
                token: "ops_pasted".to_string(),
                cli_path: String::new(),
            }),
        )
        .await
        .expect_err("save must be gated");
        let delete = delete_onepassword(State(state.clone()), headers.clone())
            .await
            .expect_err("delete must be gated");
        let test = match test_onepassword(State(state.clone()), headers.clone()).await {
            Err(refusal) => refusal,
            Ok(_) => panic!("test must be gated"),
        };
        for refusal in [save, delete, test] {
            assert_eq!(refusal.status, gate.status);
            assert_eq!(refusal.message, gate.message);
        }
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn the_general_delete_route_never_removes_the_service_account() {
        let (pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let mut ids = Vec::new();
        for (name, auth_type) in [
            (SERVICE_NAME, AuthType::OnepasswordServiceAccount),
            ("example", AuthType::Bearer),
        ] {
            let saved = CredentialStore::upsert(
                &pool,
                &engine.event_bus,
                name,
                &[],
                auth_type,
                "value",
                None,
                None,
                None,
            );
            ids.push(saved.await.unwrap());
        }
        let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
        let app = crate::api::settings::router().with_state(state);
        let delete = |id: uuid::Uuid| {
            let request = axum::http::Request::delete(format!("/credentials?id={id}"));
            let app = app.clone();
            async move {
                let mut request = request.body(axum::body::Body::empty()).unwrap();
                *request.headers_mut() = agent_headers(Some(uuid::Uuid::new_v4()));
                let response = app.oneshot(request).await.unwrap();
                let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
                serde_json::from_slice::<serde_json::Value>(&body.unwrap()).unwrap()
            }
        };

        let account = delete(ids[0]).await;
        let other = delete(ids[1]).await;
        let kept = CredentialStore::get_by_id(&pool, ids[0]).await.unwrap();

        pool.close().await;
        teardown_test_db(&db).await;
        assert_eq!(account["success"], false, "{account}");
        let reason = account["error"].as_str().unwrap();
        assert!(reason.contains("Settings, Accounts, 1Password"), "{reason}");
        assert!(kept.is_some());
        assert_eq!(other["success"], true, "{other}");
    }
}
