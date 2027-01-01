use crate::engine::event_bus::EventBus;
use crate::engine::permission::menu::DONT_ALLOW_LABEL;
use crate::engine::permission::{
    one_line, raise_request, Action, PermissionChoice, RequestCard, RequestOption,
};
use crate::engine::question_park_sql::{
    card_first_asked_sql, open_posted_card_sql, waiting_queued_card_sql,
};
use crate::engine::thread_events::EventChannel;

const APP_TOKEN_BREADTH: &str = "app-token";

/// The app an app-token card asks for.
pub(super) fn card_app_id(breadth: &str) -> Option<String> {
    let (kind, app_id, _provider): (String, String, String) = serde_json::from_str(breadth).ok()?;
    (kind == APP_TOKEN_BREADTH).then_some(app_id)
}

/// INVARIANT: Ask once while an app/provider card is open or queued, across
/// concurrent calls. Uses a non-blocking advisory xact lock so a retry never
/// holds a pool connection waiting for the first caller's bus write.
pub async fn request_app_access(
    bus: &EventBus,
    provider: &str,
    app_id: &str,
    app_name: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use crate::core::raw_credential_grants::{app_last_ended, RawCredentialGrantStore};
    let breadth = serde_json::to_string(&(APP_TOKEN_BREADTH, app_id, provider))?;
    let mut lock = bus.pool().begin().await?;
    let acquired: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("raw-app:{breadth}"))
            .fetch_one(&mut *lock)
            .await?;
    if !acquired {
        lock.commit().await?;
        return Ok(());
    }
    if RawCredentialGrantStore::app_allowed(bus.pool(), provider, app_id).await? {
        lock.commit().await?;
        return Ok(());
    }
    let home = crate::engine::home_thread::ensure_home_thread(bus, bus.pool()).await?;
    let open: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM events q \
         WHERE (({open}) OR (q.aggregate_id = $1 AND {queued})) \
           AND q.payload->'permission_request'->>'action' = 'use-raw-credential' \
           AND q.payload->'permission_request'->>'breadth' = $2 \
           AND ($3::timestamptz IS NULL OR {asked} > $3))",
        open = open_posted_card_sql("q", "$1"),
        queued = waiting_queued_card_sql("q"),
        asked = card_first_asked_sql("q"),
    ))
    .bind(home.to_string())
    .bind(&breadth)
    .bind(app_last_ended(bus.pool(), app_id).await?)
    .fetch_one(&mut *lock)
    .await?;
    if !open {
        raise_request(
            bus,
            home,
            RequestCard {
                question: format!(
                    "**Let app “{}” read the {provider} access token?**\n\nA browser library may need the token in the page. The app can send it anywhere. Prefer `lucidos.proxy({provider:?}).fetch`, which keeps it inside the engine.",
                    one_line(app_name)
                ),
                header: "Credential",
                action: Action::UseRawCredential,
                breadth: Some(breadth),
                options: vec![
                    RequestOption {
                        label: "Always for this app".into(),
                        description: "This app gets the token until you revoke access in Settings."
                            .into(),
                        choice: PermissionChoice::GrantAppToken {
                            provider: provider.into(),
                            app_id: app_id.into(),
                        },
                    },
                    RequestOption {
                        label: DONT_ALLOW_LABEL.into(),
                        description: "The app must use the proxy instead.".into(),
                        choice: PermissionChoice::Refuse,
                    },
                ],
                batch: None,
            },
            EventChannel::Chat,
        )
        .await?;
    }
    lock.commit().await?;
    Ok(())
}
