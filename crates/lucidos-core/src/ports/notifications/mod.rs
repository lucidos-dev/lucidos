use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::core::secret_store::{PushAuth, Secret};

pub mod store;
pub use store::*;

pub use crate::engine::thread_events::notification::{
    NavigateTarget, NavigateUi, PushGroup, SettingsPage, Tap, UNWATCH_PUSH_ACTION,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceOutcome {
    Shown,
    AutoRead,
    Silenced,
    NotShown,
}

impl PresenceOutcome {
    /// INVARIANT: Strongest first: the order a shared connection merges its documents'
    /// answers in. The SDK reads it from the generated `engine-constants.ts`.
    pub const BY_STRENGTH: [Self; 4] =
        [Self::Shown, Self::AutoRead, Self::Silenced, Self::NotShown];

    pub fn suppresses_push(self) -> bool {
        !matches!(self, Self::NotShown)
    }
}

pub fn now_epoch_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// INVARIANT: Spec §3: the engine waits this long for pongs before deciding push.
///
/// Sized for the slowest real band, a first packet after the phone radio
/// resumes from idle over a tunnel (1100-1800 ms observed). A deadline inside
/// that band fires an OS push on top of a toast the page already rendered.
///
/// The wait only blocks fan-out when a candidate fails to pong. The short
/// circuit in `run_presence_check` wakes at the first pong that suppresses
/// the push, or once every expected device has answered. So a longer deadline
/// costs latency only when a `device_presence` row is stale.
pub const DEADLINE_MS: u32 = 2000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub device_id: Option<String>,
    pub scope_url: Option<String>,
}

pub const PUSH_ENABLED_FROM: &str = "FROM push_subscriptions ps
     LEFT JOIN devices d ON ps.device_id = d.id
     WHERE ps.device_id IS NULL OR d.push_enabled = true";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VapidKeys {
    pub private_key_pem: String,
    pub public_key: String,
}

pub struct PushSubscriptionStore;

impl PushSubscriptionStore {
    pub async fn subscribe(
        pool: &PgPool,
        sub: &PushSubscription,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if let Some(device_id) = &sub.device_id {
            sqlx::query("DELETE FROM push_subscriptions WHERE device_id = $1")
                .bind(device_id)
                .execute(pool)
                .await?;
        }
        sqlx::query(
            "INSERT INTO push_subscriptions (endpoint, p256dh, auth, device_id, scope_url)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (endpoint) DO UPDATE SET p256dh = $2, auth = $3, device_id = $4, scope_url = COALESCE($5, push_subscriptions.scope_url)",
        )
        .bind(&sub.endpoint)
        .bind(&sub.p256dh)
        .bind(Secret::<PushAuth>::new(sub.auth.as_str()))
        .bind(&sub.device_id)
        .bind(&sub.scope_url)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn unsubscribe(
        pool: &PgPool,
        endpoint: &str,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let result = sqlx::query("DELETE FROM push_subscriptions WHERE endpoint = $1")
            .bind(endpoint)
            .execute(pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn get_push_enabled(
        pool: &PgPool,
    ) -> Result<Vec<(PushSubscription, Option<String>)>, Box<dyn std::error::Error + Send + Sync>>
    {
        let rows = sqlx::query_as::<
            _,
            (
                String,
                String,
                Secret<PushAuth>,
                Option<String>,
                Option<String>,
                Option<String>,
            ),
        >(&format!(
            "SELECT ps.endpoint, ps.p256dh, ps.auth, ps.device_id, ps.scope_url, d.user_agent \
             {PUSH_ENABLED_FROM}"
        ))
        .fetch_all(pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(endpoint, p256dh, auth, device_id, scope_url, user_agent)| {
                    (
                        PushSubscription {
                            endpoint,
                            p256dh,
                            auth: auth.into_inner(),
                            device_id,
                            scope_url,
                        },
                        user_agent,
                    )
                },
            )
            .collect())
    }

    pub async fn get_push_enabled_for_device(
        pool: &PgPool,
        device_id: &str,
    ) -> Result<Vec<PushSubscription>, Box<dyn std::error::Error + Send + Sync>> {
        let rows = sqlx::query_as::<
            _,
            (
                String,
                String,
                Secret<PushAuth>,
                Option<String>,
                Option<String>,
            ),
        >(
            "SELECT ps.endpoint, ps.p256dh, ps.auth, ps.device_id, ps.scope_url
             FROM push_subscriptions ps
             LEFT JOIN devices d ON ps.device_id = d.id
             WHERE ps.device_id = $1
               AND (d.push_enabled IS NULL OR d.push_enabled = true)",
        )
        .bind(device_id)
        .fetch_all(pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(endpoint, p256dh, auth, device_id, scope_url)| PushSubscription {
                    endpoint,
                    p256dh,
                    auth: auth.into_inner(),
                    device_id,
                    scope_url,
                },
            )
            .collect())
    }
}

pub async fn record_push_receipt(
    pool: &PgPool,
    id: uuid::Uuid,
    target: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    sqlx::query("INSERT INTO user_only_message_push_receipts (notification_id, target) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(id)
        .bind(target)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn emit_native_push_dismiss_requested(
    event_bus: &crate::engine::event_bus::EventBus,
    notification_id: Option<uuid::Uuid>,
    reader: &crate::gateway_users::Reader,
) {
    let sent_at_ms = now_epoch_millis();
    if let Err(e) = event_bus
        .emit(crate::engine::event_bus::BusEvent::System(
            crate::engine::event_bus::SystemEvent::NativePushDismissRequested {
                notification_id,
                sent_at_ms,
                audience: reader.devices().map(<[String]>::to_vec),
            },
        ))
        .await
    {
        crate::log_legacy!(
            "[Push] Failed to broadcast NativePushDismissRequested for {:?}: {}",
            notification_id,
            e
        );
    }
}
