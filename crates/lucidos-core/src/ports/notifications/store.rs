use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::engine::event_bus::{
    BusEvent, EmittedEvent, EventBus, LagReplay, ReplayScope, SystemEvent,
};
use crate::engine::question_park_sql::PERMISSION_PROMPT_EVENT_TYPES;
use crate::engine::thread_events::{MessageOrigin, ThreadEvent};
use crate::gateway_users::Reader;

pub use crate::engine::thread_events::notification::{
    NavigateTarget, NavigateUi, PushGroup, Tap, UNWATCH_PUSH_ACTION,
};

/// INVARIANT: The tap a producer gets when it supplied none.
///
/// `Navigate` to the source event when the notification names one, `Modal`
/// otherwise. An `event_id` is the producer saying there is a specific thing to
/// look at: a question, a permission request, a failure card. Landing on it is
/// what the reader wanted, and the card in between was a second tap for nothing.
///
/// A `thread_id` alone is NOT enough, and deliberately so. The engine stamps it
/// on every `send_notification` from the origin thread, so it is provenance
/// rather than intent. Navigating on it would drop a daily-summary notification
/// into the middle of that trigger's agent transcript. That is worse than the
/// card the summary was written for.
pub fn default_tap(link_thread: Option<Uuid>, link_event: Option<Uuid>) -> Tap {
    match (link_thread, link_event) {
        (Some(thread), Some(event)) => Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::Thread,
                id: Some(thread.to_string()),
                event_id: Some(event.to_string()),
                ..Default::default()
            }),
        },
        _ => Tap::Modal,
    }
}

/// INVARIANT: Settle a thread-targeted tap's `id` before the notification is written.
///
/// A notification is persisted AND pushed, so a tap naming no real thread is
/// already wrong by the time anyone can see it: the OS banner carries it to a
/// device that cannot repair anything, and the reader meets it as
/// `Thread "<id>" no longer exists`. So this runs at every producer, and the
/// notification is refused rather than written with a dead target.
///
/// `caller` is the thread the producer is working in. It resolves the
/// `current` / `this` alias an agent reaches for, because the sibling `events`
/// tool takes it. `None` refuses the alias; [`crate::engine::thread_events::resolve_thread_id_arg`]
/// says why a surface with no ambient thread must not guess one.
///
/// Scoped to [`NavigateTarget::Thread`], the one target whose id the alias can
/// mean. An ABSENT id is refused too, unlike the transient navigate event's:
/// this one is stored and pushed, so leaving it to the page-side router means
/// the reader meets `Navigation target missing thread id` on a banner instead.
/// Reading stays untouched, since rows written before this guard have to stay
/// readable to be repaired
/// (`docs/plans/2026-09-18-notification-tap-thread-id-is-a-uuid.md`).
pub fn resolve_thread_tap_id(tap: &mut Tap, caller: Option<Uuid>) -> Result<(), String> {
    let Tap::Navigate { to } = tap else {
        return Ok(());
    };
    if to.target != NavigateTarget::Thread {
        return Ok(());
    }
    let Some(raw) = to.id.as_deref() else {
        return Err(
            "a tap on a thread needs that thread's id in `to.id`, and this one has none."
                .to_string(),
        );
    };
    to.id = Some(crate::engine::thread_events::resolve_thread_id_arg(raw, caller)?.to_string());
    Ok(())
}

/// INVARIANT: Refuse a tap kind that only the engine may write. A caller-written
/// `RestoreSnapshot` would put any snapshot behind the "Undo restore"
/// confirmation, and an `UndoConfigChange` any event behind "Undo". A
/// `JudgeGate` would claim a judge failure that never happened. The engine
/// emits its own straight to the bus.
pub fn refuse_engine_only_tap(tap: &Tap) -> Result<(), String> {
    match tap {
        Tap::RestoreSnapshot { .. } => Err(
            "a `restore-snapshot` tap is written only by the engine after a restore.".to_string(),
        ),
        Tap::UndoConfigChange { .. } => Err(
            "an `undo-config-change` tap is written only by the engine after a config change."
                .to_string(),
        ),
        Tap::JudgeGate => Err(
            "a `judge-gate` tap is written only by the engine when the command judge fails."
                .to_string(),
        ),
        Tap::Modal | Tap::Navigate { .. } => Ok(()),
    }
}

/// INVARIANT: Refuse a notification that points at an event its thread does not hold.
///
/// The page resolves an anchor only inside the thread it opens, so any other
/// event can never render there. A trigger fired by a domain event hit this: it
/// passed that event's id, and a domain event lives in no thread. Refused here,
/// the producer hears why and can retry. Written, the reader meets a dead tap.
///
/// Two pairs are checked, each on its own. The row's `link_thread` and
/// `link_event` drive the inbox card's "Open thread". A thread tap's `to.id` and
/// `to.event_id` drive the tap. A missing half means no anchor, as before.
///
/// The outer `Err` is a lookup that could not run. The inner one is a verdict.
pub async fn verify_event_anchors(
    pool: &PgPool,
    link_thread: Option<Uuid>,
    link_event: Option<Uuid>,
    tap: &Tap,
) -> Result<Result<(), String>, sqlx::Error> {
    let mut anchors: Vec<(Uuid, Uuid)> = Vec::new();
    if let (Some(thread), Some(event)) = (link_thread, link_event) {
        anchors.push((thread, event));
    }
    if let Tap::Navigate { to } = tap {
        if let (NavigateTarget::Thread, Some(id), Some(event)) =
            (to.target, to.id.as_deref(), to.event_id.as_deref())
        {
            let Ok(thread) = Uuid::parse_str(id) else {
                return Ok(Err(format!("the tap's thread id `{id}` is not a uuid.")));
            };
            let Ok(event) = Uuid::parse_str(event.trim()) else {
                return Ok(Err(format!("the tap's event_id `{event}` is not a uuid.")));
            };
            if !anchors.contains(&(thread, event)) {
                anchors.push((thread, event));
            }
        }
    }

    for (thread, event) in anchors {
        let location: Option<(Option<Uuid>, String)> =
            sqlx::query_as("SELECT thread_id, event_type FROM events WHERE id = $1")
                .bind(event)
                .fetch_optional(pool)
                .await?;
        let refusal = match location {
            None => format!("event_id {event} names no event."),
            Some((None, event_type)) => format!(
                "event_id {event} is a {event_type} event, which belongs to no thread, so no \
                 tap can land on it. Omit event_id: the tap then opens the notification card."
            ),
            Some((Some(home), _)) if home != thread => format!(
                "event_id {event} is in thread {home}, not in thread {thread} that this \
                 notification opens. Omit event_id, or tap to thread {home} instead."
            ),
            Some(_) => continue,
        };
        return Ok(Err(refusal));
    }
    Ok(Ok(()))
}

pub use crate::engine::thread_events::notification::SettingsPage;

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Notification {
    pub id: Uuid,
    pub task_id: Option<Uuid>,
    pub app_id: Option<String>,
    pub thread_id: Option<Uuid>,
    pub event_id: Option<Uuid>,
    pub title: String,
    pub message: String,
    pub read: bool,
    pub created_at: DateTime<Utc>,
    #[sqlx(json)]
    pub tap: Tap,
}

pub struct NotificationStore;

impl NotificationStore {
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_with_timestamp(
        pool: &PgPool,
        title: &str,
        message: &str,
        task_id: Option<Uuid>,
        app_id: Option<&str>,
        thread_id: Option<Uuid>,
        event_id: Option<Uuid>,
        tap: Tap,
        created_at: DateTime<Utc>,
    ) -> Result<Notification, sqlx::Error> {
        let id = Uuid::new_v4();

        sqlx::query(
            r#"
            INSERT INTO notifications (id, task_id, app_id, thread_id, event_id, title, message, read, created_at, tap)
            VALUES ($1, $2, $3, $4, $5, $6, $7, false, $8, $9)
            "#,
        )
        .bind(id)
        .bind(task_id)
        .bind(app_id)
        .bind(thread_id)
        .bind(event_id)
        .bind(title)
        .bind(message)
        .bind(created_at)
        .bind(sqlx::types::Json(&tap))
        .execute(pool)
        .await?;

        Ok(Notification {
            id,
            task_id,
            app_id: app_id.map(|s| s.to_string()),
            thread_id,
            event_id,
            title: title.to_string(),
            message: message.to_string(),
            read: false,
            created_at,
            tap,
        })
    }

    pub async fn is_read(pool: &PgPool, id: Uuid, reader: &Reader) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT {} FROM notifications n WHERE n.id = $1",
            read_by("$2")
        ))
        .bind(id)
        .bind(reader.devices())
        .fetch_optional(pool)
        .await?
        .unwrap_or(true))
    }

    pub async fn count_unread(pool: &PgPool, reader: &Reader) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM notifications n WHERE NOT {}",
            read_by("$1")
        ))
        .bind(reader.devices())
        .fetch_one(pool)
        .await
    }

    pub async fn get_filtered(
        pool: &PgPool,
        reader: &Reader,
        filter: &str,
        limit: i64,
        before_ts: Option<DateTime<Utc>>,
    ) -> Result<Vec<Notification>, sqlx::Error> {
        sqlx::query_as::<_, Notification>(&format!(
            "SELECT * FROM ({}) s \
             WHERE (NOT $2 OR NOT s.read) AND ($3::timestamptz IS NULL OR s.created_at < $3) \
             ORDER BY s.created_at DESC LIMIT $4",
            select_as_read_by("$1")
        ))
        .bind(reader.devices())
        .bind(filter == "unread")
        .bind(before_ts)
        .bind(limit)
        .fetch_all(pool)
        .await
    }

    pub async fn get_all_before(
        pool: &PgPool,
        reader: &Reader,
        before: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<Notification>, sqlx::Error> {
        sqlx::query_as::<_, Notification>(&format!(
            "SELECT * FROM ({}) s WHERE s.created_at <= $2 ORDER BY s.created_at DESC LIMIT $3",
            select_as_read_by("$1")
        ))
        .bind(reader.devices())
        .bind(before)
        .bind(limit)
        .fetch_all(pool)
        .await
    }

    async fn mark_read_row(
        pool: &PgPool,
        reader: &Reader,
        notification_id: Uuid,
    ) -> Result<bool, sqlx::Error> {
        let result = match reader {
            Reader::Team => {
                sqlx::query("UPDATE notifications SET read = true WHERE id = $1 AND read = false")
                    .bind(notification_id)
                    .execute(pool)
                    .await?
            }
            Reader::User { device_id, devices } => {
                sqlx::query(&format!(
                    "INSERT INTO notification_reads (notification_id, device_id) \
                     SELECT n.id, $2 FROM notifications n WHERE n.id = $1 AND NOT {} \
                     ON CONFLICT DO NOTHING",
                    read_by("$3")
                ))
                .bind(notification_id)
                .bind(device_id)
                .bind(devices)
                .execute(pool)
                .await?
            }
        };
        Ok(result.rows_affected() > 0)
    }

    async fn mark_all_read_rows(pool: &PgPool, reader: &Reader) -> Result<u64, sqlx::Error> {
        let result = match reader {
            Reader::Team => {
                sqlx::query("UPDATE notifications SET read = true WHERE read = false")
                    .execute(pool)
                    .await?
            }
            Reader::User { device_id, devices } => {
                sqlx::query(&format!(
                    "INSERT INTO notification_reads (notification_id, device_id) \
                     SELECT n.id, $1 FROM notifications n WHERE NOT {} \
                     ON CONFLICT DO NOTHING",
                    read_by("$2")
                ))
                .bind(device_id)
                .bind(devices)
                .execute(pool)
                .await?
            }
        };
        Ok(result.rows_affected())
    }

    /// INVARIANT: Mark a notification read for `reader` and announce it. The only way to
    /// flip one.
    ///
    /// `NotificationRead` fires only when the row really moved from unread to
    /// read, so a redundant write (the service worker POSTs read on tap AND the
    /// in-app dispatch also marks read) cannot fan out a duplicate SSE frame.
    pub async fn mark_read(
        pool: &PgPool,
        event_bus: &EventBus,
        reader: &Reader,
        notification_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, sqlx::Error> {
        let marked = Self::mark_read_row(pool, reader, notification_id).await?;
        if marked {
            event_bus
                .emit_or_log(
                    BusEvent::System(SystemEvent::NotificationRead {
                        id: notification_id.to_string(),
                        actor,
                    }),
                    "[Notifications] NotificationRead",
                )
                .await;
        }
        Ok(marked)
    }

    pub async fn mark_all_read(
        pool: &PgPool,
        event_bus: &EventBus,
        reader: &Reader,
        actor: Option<MessageOrigin>,
    ) -> Result<u64, sqlx::Error> {
        let count = Self::mark_all_read_rows(pool, reader).await?;
        if count > 0 {
            event_bus
                .emit_or_log(
                    BusEvent::System(SystemEvent::NotificationsAllRead { actor }),
                    "[Notifications] NotificationsAllRead",
                )
                .await;
        }
        Ok(count)
    }

    /// INVARIANT: Mark every unread notification anchored to `event_id` read.
    ///
    /// Matches either `notifications.event_id` or a `navigate` tap's
    /// `to.event_id`. Announces `NotificationRead` and
    /// `NativePushDismissRequested` for each row that moved from unread to
    /// read.
    pub async fn mark_read_for_event(
        pool: &PgPool,
        event_bus: &EventBus,
        reader: &Reader,
        event_id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<u64, sqlx::Error> {
        let ids: Vec<Uuid> = sqlx::query_scalar(&format!(
            "SELECT n.id FROM notifications n \
             WHERE (n.event_id = $1 \
                    OR (n.tap->>'kind' = 'navigate' AND n.tap->'to'->>'event_id' = $2)) \
               AND NOT {}",
            read_by("$3")
        ))
        .bind(event_id)
        .bind(event_id.to_string())
        .bind(reader.devices())
        .fetch_all(pool)
        .await?;

        let mut marked = 0u64;
        for id in ids {
            if Self::mark_read(pool, event_bus, reader, id, actor.clone()).await? {
                super::emit_native_push_dismiss_requested(event_bus, Some(id), reader).await;
                marked += 1;
            }
        }
        Ok(marked)
    }

    /// INVARIANT: Resolving a question or permission card clears its unread
    /// notifications for everyone.
    ///
    /// Matches every card event sharing `(thread_id, id_field, id_value)` so
    /// notifications anchored to an earlier `UserQuestionQueued` row clear too.
    pub async fn mark_read_for_answered_card(
        pool: &PgPool,
        event_bus: &EventBus,
        thread_id: Uuid,
        event_types: &[&str],
        id_field: &str,
        id_value: &str,
        actor: Option<MessageOrigin>,
    ) {
        let card_event_ids: Result<Vec<Uuid>, sqlx::Error> = sqlx::query_scalar(
            "SELECT id FROM events \
             WHERE thread_id = $1 AND event_type = ANY($2) \
               AND payload->>$3 = $4",
        )
        .bind(thread_id)
        .bind(event_types)
        .bind(id_field)
        .bind(id_value)
        .fetch_all(pool)
        .await;

        match card_event_ids {
            Ok(ids) => {
                for card_event_id in ids {
                    if let Err(e) = Self::mark_read_for_event(
                        pool,
                        event_bus,
                        &Reader::Team,
                        card_event_id,
                        actor.clone(),
                    )
                    .await
                    {
                        crate::log_legacy!(
                            "[Notifications] Could not mark notifications read for answered card \
                             {id_value} ({card_event_id}) on {thread_id}: {e}"
                        );
                    }
                }
            }
            Err(e) => {
                crate::log_legacy!(
                    "[Notifications] Could not look up card event {id_value} on {thread_id}: {e}"
                );
            }
        }
    }

    pub async fn get_by_id(
        pool: &PgPool,
        reader: &Reader,
        notification_id: Uuid,
    ) -> Result<Option<Notification>, sqlx::Error> {
        sqlx::query_as::<_, Notification>(&format!(
            "SELECT * FROM ({}) s WHERE s.id = $2",
            select_as_read_by("$1")
        ))
        .bind(reader.devices())
        .bind(notification_id)
        .fetch_optional(pool)
        .await
    }

    pub async fn audience(
        pool: &PgPool,
        notification_id: Uuid,
    ) -> Result<Option<Vec<String>>, sqlx::Error> {
        Ok(
            sqlx::query_scalar("SELECT audience FROM notifications WHERE id = $1")
                .bind(notification_id)
                .fetch_optional(pool)
                .await?
                .flatten(),
        )
    }

    pub async fn push_group(
        pool: &PgPool,
        notification_id: Uuid,
    ) -> Result<Option<PushGroup>, sqlx::Error> {
        let group: Option<sqlx::types::Json<PushGroup>> =
            sqlx::query_scalar("SELECT push_group FROM notifications WHERE id = $1")
                .bind(notification_id)
                .fetch_optional(pool)
                .await?
                .flatten();
        Ok(group.map(|g| g.0))
    }
}

fn read_by(devices: &str) -> String {
    format!(
        "(CASE WHEN {devices}::text[] IS NULL THEN n.read ELSE ( \
             n.read \
             OR (n.audience IS NOT NULL AND NOT (n.audience && {devices}::text[])) \
             OR EXISTS (SELECT 1 FROM notification_reads r \
                        WHERE r.notification_id = n.id AND r.device_id = ANY({devices}::text[])) \
         ) END)"
    )
}

fn select_as_read_by(devices: &str) -> String {
    format!(
        "SELECT n.id, n.task_id, n.app_id, n.thread_id, n.event_id, n.title, n.message, \
                {} AS read, n.created_at, n.tap \
         FROM notifications n",
        read_by(devices)
    )
}

fn card_resolved_event_types() -> Vec<&'static str> {
    PERMISSION_PROMPT_EVENT_TYPES
        .iter()
        .map(|(_, resolved)| *resolved)
        .chain(["UserQuestionAnswered"])
        .collect()
}

/// Subscribe to card-resolution events and mark notifications anchored to
/// each resolved question or permission card read.
pub fn spawn_answered_card_read_subscriber(
    bus: EventBus,
    pool: PgPool,
) -> tokio::task::JoinHandle<()> {
    let (mut rx, mut replay) = LagReplay::subscribe(
        &bus,
        ReplayScope::Workspace,
        Some(card_resolved_event_types()),
    );
    tokio::spawn(async move {
        while let Some(frames) = replay.read(rx.recv().await, &pool).await {
            for frame in frames {
                mark_read_for_resolved_frame(&pool, &bus, &frame).await;
            }
        }
    })
}

async fn mark_read_for_resolved_frame(pool: &PgPool, bus: &EventBus, frame: &EmittedEvent) {
    let BusEvent::Thread {
        thread_id,
        event,
        meta,
    } = &frame.typed
    else {
        return;
    };
    let actor = meta.actor.clone();
    match event {
        ThreadEvent::UserQuestionAnswered { tool_use_id, .. } => {
            NotificationStore::mark_read_for_answered_card(
                pool,
                bus,
                *thread_id,
                &["UserQuestionAsked", "UserQuestionQueued"],
                "tool_use_id",
                tool_use_id,
                actor,
            )
            .await;
        }
        ThreadEvent::CommandPermissionResolved { request_id, .. }
        | ThreadEvent::CodingAgentPermissionResolved { request_id, .. }
        | ThreadEvent::McpPermissionResolved { request_id, .. } => {
            let resolved_type = event.event_type();
            if let Some((request_type, _)) = PERMISSION_PROMPT_EVENT_TYPES
                .iter()
                .find(|(_, resolved)| *resolved == resolved_type)
            {
                NotificationStore::mark_read_for_answered_card(
                    pool,
                    bus,
                    *thread_id,
                    &[request_type],
                    "request_id",
                    request_id,
                    actor,
                )
                .await;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[test]
    fn restore_tap_is_a_validated_recovery_target() {
        let wire = serde_json::json!({
            "kind": "restore-snapshot", "workspace_id": "example",
            "handle": "snap_00000000000000000000000000",
        });
        let tap: Tap = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(tap).unwrap(), wire);
        for handle in ["../keys", "snap_invalid", ""] {
            let mut invalid = wire.clone();
            invalid["handle"] = handle.into();
            assert!(serde_json::from_value::<Tap>(invalid).is_err());
        }
    }

    #[test]
    fn tap_modal_serializes_with_kind_only() {
        let v = serde_json::to_value(Tap::Modal).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "modal"}));
    }

    #[test]
    fn tap_navigate_thread_with_id_and_event_id() {
        let t = Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::Thread,
                id: Some("11111111-2222-3333-4444-555555555555".into()),
                event_id: Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into()),
                ..Default::default()
            }),
        };
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["kind"], "navigate");
        assert_eq!(v["to"]["target"], "thread");
        assert_eq!(v["to"]["id"], "11111111-2222-3333-4444-555555555555");
        assert_eq!(v["to"]["event_id"], "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        assert!(v["to"].get("settings_view").is_none());
        assert!(v["to"].get("file_path").is_none());
    }

    #[test]
    fn tap_navigate_app_uses_app_id() {
        let t = Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::App,
                app_id: Some("habit-tracker".into()),
                ..Default::default()
            }),
        };
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["kind"], "navigate");
        assert_eq!(v["to"]["target"], "app");
        assert_eq!(v["to"]["app_id"], "habit-tracker");
        assert!(v["to"].get("fragment").is_none());
    }

    #[test]
    fn tap_navigate_app_round_trips_a_fragment() {
        let t = Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::App,
                app_id: Some("habit-tracker".into()),
                fragment: Some("day-2026-08-28".into()),
                ..Default::default()
            }),
        };
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["to"]["fragment"], "day-2026-08-28");
        assert_eq!(serde_json::from_value::<Tap>(v).unwrap(), t);
    }

    #[test]
    fn tap_navigate_new_chat_round_trips_its_destination() {
        let t = Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::NewChat,
                prompt: Some("Work on the change".into()),
                coding_agent: Some("codex".into()),
                folder: Some("example-repo".into()),
                ..Default::default()
            }),
        };
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(v["to"]["coding_agent"], "codex");
        assert_eq!(v["to"]["folder"], "example-repo");
        assert_eq!(serde_json::from_value::<Tap>(v).unwrap(), t);
    }

    #[test]
    fn tap_navigate_app_deserializes_without_a_fragment() {
        let t: Tap = serde_json::from_value(serde_json::json!({
            "kind": "navigate",
            "to": {"target": "app", "app_id": "habit-tracker"}
        }))
        .unwrap();
        let Tap::Navigate { to } = t else {
            panic!("expected a navigate tap");
        };
        assert_eq!(to.fragment, None);
    }

    #[test]
    fn tap_navigate_kebab_case_targets() {
        for (target, wire) in [
            (NavigateTarget::NewApp, "new-app"),
            (NavigateTarget::NewTrigger, "new-trigger"),
            (NavigateTarget::NewChat, "new-chat"),
            (NavigateTarget::ThreadQueue, "thread-queue"),
        ] {
            let v = serde_json::to_value(target).unwrap();
            assert_eq!(v, serde_json::Value::String(wire.into()));
        }
    }

    #[test]
    fn tap_deserialize_modal() {
        let t: Tap = serde_json::from_value(serde_json::json!({"kind": "modal"})).unwrap();
        assert_eq!(t, Tap::Modal);
    }

    #[test]
    fn tap_deserialize_none_coerces_to_modal() {
        let t: Tap = serde_json::from_value(serde_json::json!({"kind": "none"})).unwrap();
        assert_eq!(t, Tap::Modal);
        assert_eq!(
            serde_json::to_value(&t).unwrap(),
            serde_json::json!({"kind": "modal"})
        );
    }

    #[test]
    fn tap_deserialize_navigate() {
        let v = serde_json::json!({
            "kind": "navigate",
            "to": {"target": "thread", "id": "abc"}
        });
        let t: Tap = serde_json::from_value(v).unwrap();
        match t {
            Tap::Navigate { to } => {
                assert_eq!(to.target, NavigateTarget::Thread);
                assert_eq!(to.id.as_deref(), Some("abc"));
            }
            _ => panic!("expected Navigate"),
        }
    }

    #[test]
    fn tap_deserializes_canonical_modal_object() {
        let v: Tap = serde_json::from_str(r#"{"kind":"modal"}"#).unwrap();
        assert_eq!(v, Tap::Modal);
    }

    #[test]
    fn tap_deserializes_canonical_navigate_object() {
        let v: Tap = serde_json::from_str(
            r#"{"kind":"navigate","to":{"target":"thread","id":"t-9","event_id":"e-7"}}"#,
        )
        .unwrap();
        match v {
            Tap::Navigate { to } => {
                assert_eq!(to.target, NavigateTarget::Thread);
                assert_eq!(to.id.as_deref(), Some("t-9"));
                assert_eq!(to.event_id.as_deref(), Some("e-7"));
            }
            _ => panic!("expected Navigate"),
        }
    }

    #[test]
    fn tap_rejects_legacy_bare_string_modal() {
        let r: Result<Tap, _> = serde_json::from_str("\"modal\"");
        assert!(
            r.is_err(),
            "expected legacy bare-string `\"modal\"` to be rejected"
        );
    }

    #[test]
    fn tap_rejects_legacy_bare_string_open_thread() {
        let r: Result<Tap, _> = serde_json::from_str("\"open_thread\"");
        assert!(
            r.is_err(),
            "expected legacy bare-string `\"open_thread\"` to be rejected"
        );
    }

    #[test]
    fn tap_rejects_legacy_bare_string_none_but_coerces_the_object() {
        let bare: Result<Tap, _> = serde_json::from_str("\"none\"");
        assert!(
            bare.is_err(),
            "expected legacy bare-string `\"none\"` to be rejected"
        );
        let obj: Tap = serde_json::from_str(r#"{"kind":"none"}"#).unwrap();
        assert_eq!(
            obj,
            Tap::Modal,
            "the `{{kind:none}}` object must coerce to Modal"
        );
    }

    #[test]
    fn tap_rejects_unknown_kind() {
        let r: Result<Tap, _> = serde_json::from_str(r#"{"kind":"open_anywhere"}"#);
        assert!(r.is_err());
    }

    #[test]
    fn tap_serializes_to_canonical_form_only() {
        assert_eq!(
            serde_json::to_string(&Tap::Modal).unwrap(),
            r#"{"kind":"modal"}"#
        );
    }

    #[test]
    fn tap_default_is_modal() {
        assert_eq!(Tap::default(), Tap::Modal);
    }

    #[test]
    fn default_tap_navigates_to_the_named_source_event() {
        let thread = Uuid::new_v4();
        let event = Uuid::new_v4();
        match default_tap(Some(thread), Some(event)) {
            Tap::Navigate { to } => {
                assert_eq!(to.target, NavigateTarget::Thread);
                assert_eq!(to.id.as_deref(), Some(thread.to_string().as_str()));
                assert_eq!(to.event_id.as_deref(), Some(event.to_string().as_str()));
            }
            other => panic!("expected a navigate tap, got {:?}", other),
        }
    }

    #[test]
    fn default_tap_needs_both_a_thread_and_an_event() {
        let id = Uuid::new_v4();
        assert_eq!(default_tap(Some(id), None), Tap::Modal);
        assert_eq!(default_tap(None, Some(id)), Tap::Modal);
        assert_eq!(default_tap(None, None), Tap::Modal);
    }

    fn thread_tap(id: &str) -> Tap {
        Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::Thread,
                id: Some(id.into()),
                ..Default::default()
            }),
        }
    }

    fn tap_id(tap: &Tap) -> Option<&str> {
        match tap {
            Tap::Navigate { to } => to.id.as_deref(),
            Tap::Modal
            | Tap::RestoreSnapshot { .. }
            | Tap::UndoConfigChange { .. }
            | Tap::JudgeGate => None,
        }
    }

    #[test]
    fn the_alias_resolves_to_the_calling_thread() {
        let caller = Uuid::new_v4();
        for alias in ["current", "this", "  Current  ", "THIS"] {
            let mut tap = thread_tap(alias);
            resolve_thread_tap_id(&mut tap, Some(caller))
                .unwrap_or_else(|e| panic!("{alias} must resolve, got: {e}"));
            assert_eq!(tap_id(&tap), Some(caller.to_string().as_str()));
        }
    }

    #[test]
    fn the_alias_is_refused_without_a_calling_thread() {
        let mut tap = thread_tap("current");
        let err = resolve_thread_tap_id(&mut tap, None).expect_err("must refuse");
        assert!(err.contains("current"), "must name the value, got: {err}");
        assert_eq!(tap_id(&tap), Some("current"), "refused means unchanged");
    }

    #[test]
    fn a_non_uuid_thread_id_is_refused_at_the_producer() {
        for (caller, bad) in [
            (Some(Uuid::new_v4()), "t-9"),
            (Some(Uuid::new_v4()), "currently"),
            (Some(Uuid::new_v4()), ""),
            (None, "the one we discussed"),
        ] {
            let mut tap = thread_tap(bad);
            let err = resolve_thread_tap_id(&mut tap, caller)
                .expect_err("a non-uuid must be refused, not stored");
            assert!(
                err.contains("is not a uuid"),
                "{bad} must say why, got: {err}"
            );
        }
    }

    #[test]
    fn only_a_thread_bound_caller_is_offered_the_alias() {
        let with_caller =
            resolve_thread_tap_id(&mut thread_tap("nope"), Some(Uuid::new_v4())).unwrap_err();
        assert!(with_caller.contains("'current'"), "got: {with_caller}");
        let without = resolve_thread_tap_id(&mut thread_tap("nope"), None).unwrap_err();
        assert!(!without.contains("'current'"), "got: {without}");
    }

    #[test]
    fn a_real_uuid_survives_untouched() {
        let id = Uuid::new_v4().to_string();
        let mut tap = thread_tap(&id);
        resolve_thread_tap_id(&mut tap, Some(Uuid::new_v4())).unwrap();
        assert_eq!(tap_id(&tap), Some(id.as_str()));
    }

    #[test]
    fn every_other_target_is_left_alone() {
        let mut modal = Tap::Modal;
        resolve_thread_tap_id(&mut modal, None).unwrap();
        assert_eq!(modal, Tap::Modal);

        let mut app = Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::App,
                app_id: Some("habit-tracker".into()),
                id: Some("not-a-uuid".into()),
                ..Default::default()
            }),
        };
        resolve_thread_tap_id(&mut app, None).unwrap();
        assert_eq!(tap_id(&app), Some("not-a-uuid"));
    }

    #[test]
    fn a_thread_tap_with_no_id_is_refused_too() {
        let mut idless = Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::Thread,
                ..Default::default()
            }),
        };
        let err = resolve_thread_tap_id(&mut idless, Some(Uuid::new_v4())).expect_err("refused");
        assert!(err.contains("has none"), "got: {err}");
    }

    #[test]
    fn only_the_engine_writes_a_restore_snapshot_tap() {
        let restore: Tap = serde_json::from_value(serde_json::json!({
            "kind": "restore-snapshot", "workspace_id": "example",
            "handle": "snap_00000000000000000000000000",
        }))
        .unwrap();
        let err = refuse_engine_only_tap(&restore).expect_err("refused");
        assert!(err.contains("restore-snapshot"), "got: {err}");
        refuse_engine_only_tap(&Tap::Modal).unwrap();
        refuse_engine_only_tap(&default_tap(Some(Uuid::new_v4()), None)).unwrap();
    }

    #[test]
    fn only_the_engine_writes_a_judge_gate_tap() {
        let tap: Tap = serde_json::from_value(serde_json::json!({ "kind": "judge-gate" })).unwrap();
        assert_eq!(tap, Tap::JudgeGate);
        assert_eq!(
            serde_json::to_value(&tap).unwrap(),
            serde_json::json!({ "kind": "judge-gate" })
        );
        let err = refuse_engine_only_tap(&tap).expect_err("refused");
        assert!(err.contains("judge-gate"), "got: {err}");
    }

    fn sam(device_id: &str) -> Reader {
        Reader::User {
            device_id: device_id.into(),
            devices: vec!["sam-phone".into(), "sam-laptop".into()],
        }
    }

    fn kim() -> Reader {
        Reader::User {
            device_id: "kim-phone".into(),
            devices: vec!["kim-phone".into()],
        }
    }

    async fn insert_for(pool: &PgPool, audience: Option<&[&str]>) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO notifications (id, title, message, read, created_at, tap, audience) \
             VALUES ($1, 't', 'm', false, NOW(), '{\"kind\":\"modal\"}', $2)",
        )
        .bind(id)
        .bind(audience.map(|a| a.iter().map(|d| d.to_string()).collect::<Vec<_>>()))
        .execute(pool)
        .await
        .unwrap();
        id
    }

    #[tokio::test]
    async fn a_read_by_one_person_leaves_the_others_unread() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let id = insert_for(&pool, None).await;

        assert!(
            NotificationStore::mark_read(&pool, &bus, &sam("sam-phone"), id, None)
                .await
                .unwrap()
        );
        assert!(
            !NotificationStore::mark_read(&pool, &bus, &sam("sam-laptop"), id, None)
                .await
                .unwrap(),
            "Sam already read it"
        );
        assert_eq!(
            NotificationStore::count_unread(&pool, &sam("sam-laptop"))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            NotificationStore::count_unread(&pool, &kim())
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            NotificationStore::count_unread(&pool, &Reader::Team)
                .await
                .unwrap(),
            1
        );
        let for_kim = NotificationStore::get_by_id(&pool, &kim(), id)
            .await
            .unwrap()
            .unwrap();
        assert!(!for_kim.read);

        assert_eq!(
            NotificationStore::mark_all_read(&pool, &bus, &kim(), None)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            NotificationStore::count_unread(&pool, &kim())
                .await
                .unwrap(),
            0
        );

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn every_engine_written_tap_is_stored() {
        use crate::engine::event_bus::{BusEvent, SystemEvent};
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let taps = [
            Tap::JudgeGate,
            Tap::UndoConfigChange {
                event_id: Uuid::new_v4(),
            },
        ];
        for tap in taps {
            let id = Uuid::new_v4();
            bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
                id: id.to_string(),
                title: "Engine notice".into(),
                message: "Tap it.".into(),
                task_id: None,
                app_id: None,
                thread_id: None,
                event_id: None,
                tap: tap.clone(),
                actor: None,
                audience: None,
                push_group: None,
            }))
            .await
            .unwrap_or_else(|e| panic!("{tap:?} is refused: {e}"));
            let stored: serde_json::Value =
                sqlx::query_scalar("SELECT tap FROM notifications WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(stored, serde_json::to_value(&tap).unwrap());
        }
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_notification_keeps_its_push_group() {
        use crate::engine::event_bus::{BusEvent, SystemEvent};
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let group = PushGroup::UserOnlyMessages {
            thread_id: Uuid::new_v4(),
            to_driver: false,
        };
        let grouped = Uuid::new_v4();
        bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
            id: grouped.to_string(),
            title: "Sam".into(),
            message: "Kim, can you look?".into(),
            task_id: None,
            app_id: None,
            thread_id: None,
            event_id: None,
            tap: Tap::Modal,
            actor: None,
            audience: Some(vec!["kim-phone".into()]),
            push_group: Some(group.clone()),
        }))
        .await
        .unwrap();
        let ordinary = insert_for(&pool, None).await;

        assert_eq!(
            NotificationStore::push_group(&pool, grouped).await.unwrap(),
            Some(group)
        );
        assert_eq!(
            NotificationStore::push_group(&pool, ordinary)
                .await
                .unwrap(),
            None
        );

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_notification_outside_the_audience_reads_as_read() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let for_kim = insert_for(&pool, Some(&["kim-phone"])).await;
        let old = insert_for(&pool, None).await;
        NotificationStore::mark_read(&pool, &bus, &Reader::Team, old, None)
            .await
            .unwrap();

        assert_eq!(
            NotificationStore::count_unread(&pool, &sam("sam-phone"))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            NotificationStore::count_unread(&pool, &kim())
                .await
                .unwrap(),
            1
        );
        let unread = NotificationStore::get_filtered(&pool, &kim(), "unread", 10, None)
            .await
            .unwrap();
        assert_eq!(
            unread.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![for_kim]
        );

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[test]
    fn every_settings_page_is_a_renderable_view() {
        for page in SettingsPage::ALL {
            assert!(
                lucidos_events::llm::NAVIGABLE_SETTINGS_VIEWS.contains(&page.view),
                "{page:?}"
            );
        }
    }

    #[test]
    fn a_settings_page_link_and_tap_name_the_same_view() {
        let page = SettingsPage::BACKUP;
        assert_eq!(page.link(), "[Settings → System → Backup](settings:backup)");
        let Tap::Navigate { to } = page.tap() else {
            panic!("a settings tap navigates");
        };
        assert_eq!(to.target, NavigateTarget::Settings);
        assert_eq!(to.settings_view.as_deref(), Some("backup"));
    }

    async fn seed_event(pool: &PgPool, event_type: &str, thread_id: Option<Uuid>) -> Uuid {
        let id = Uuid::new_v4();
        let aggregate = if thread_id.is_some() {
            "thread"
        } else {
            "domain"
        };
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
             VALUES ($1, $2, '{}'::jsonb, $3, $4, $5)",
        )
        .bind(id)
        .bind(event_type)
        .bind(thread_id)
        .bind(aggregate)
        .bind(thread_id.map(|t| t.to_string()))
        .execute(pool)
        .await
        .expect("seed event");
        id
    }

    fn anchored_tap(thread: Uuid, event: Option<Uuid>) -> Tap {
        Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::Thread,
                id: Some(thread.to_string()),
                event_id: event.map(|e| e.to_string()),
                ..Default::default()
            }),
        }
    }

    #[tokio::test]
    async fn a_domain_event_anchor_is_refused_and_named() {
        let (pool, db) = setup_test_db().await;
        let thread = Uuid::new_v4();
        let domain = seed_event(&pool, "E2ETestsPassed", None).await;

        let err = verify_event_anchors(
            &pool,
            Some(thread),
            Some(domain),
            &default_tap(Some(thread), Some(domain)),
        )
        .await
        .expect("the check ran")
        .expect_err("refused");
        assert!(err.contains("E2ETestsPassed"), "names the event: {err}");
        assert!(err.contains("no thread"), "says why: {err}");

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_anchor_in_another_thread_is_refused_and_names_that_thread() {
        let (pool, db) = setup_test_db().await;
        let linked = Uuid::new_v4();
        let elsewhere = Uuid::new_v4();
        let question = seed_event(&pool, "UserQuestionAsked", Some(elsewhere)).await;

        let err = verify_event_anchors(
            &pool,
            Some(linked),
            Some(question),
            &default_tap(Some(linked), Some(question)),
        )
        .await
        .expect("the check ran")
        .expect_err("refused");
        assert!(err.contains(&elsewhere.to_string()), "names it: {err}");

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_anchor_naming_no_event_is_refused() {
        let (pool, db) = setup_test_db().await;
        let thread = Uuid::new_v4();
        let ghost = Uuid::new_v4();

        let err = verify_event_anchors(&pool, Some(thread), Some(ghost), &Tap::Modal)
            .await
            .expect("the check ran")
            .expect_err("refused");
        assert!(err.contains("names no event"), "got: {err}");

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_anchor_in_its_own_thread_passes() {
        let (pool, db) = setup_test_db().await;
        let thread = Uuid::new_v4();
        let question = seed_event(&pool, "UserQuestionAsked", Some(thread)).await;

        verify_event_anchors(
            &pool,
            Some(thread),
            Some(question),
            &default_tap(Some(thread), Some(question)),
        )
        .await
        .expect("the check ran")
        .expect("an event in its own thread is a valid anchor");

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn an_explicit_tap_is_checked_against_its_own_thread() {
        let (pool, db) = setup_test_db().await;
        let provenance = Uuid::new_v4();
        let target = Uuid::new_v4();
        let question = seed_event(&pool, "UserQuestionAsked", Some(target)).await;

        verify_event_anchors(
            &pool,
            Some(provenance),
            None,
            &anchored_tap(target, Some(question)),
        )
        .await
        .expect("the check ran")
        .expect("the tap's event is in the tap's thread");

        let err = verify_event_anchors(
            &pool,
            Some(provenance),
            None,
            &anchored_tap(provenance, Some(question)),
        )
        .await
        .expect("the check ran")
        .expect_err("the tap's event is in another thread");
        assert!(err.contains(&target.to_string()), "got: {err}");

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_tap_event_id_that_is_not_a_uuid_is_refused() {
        let (pool, db) = setup_test_db().await;
        let thread = Uuid::new_v4();
        let mut tap = anchored_tap(thread, None);
        if let Tap::Navigate { to } = &mut tap {
            to.event_id = Some("evt-latest".into());
        }

        let err = verify_event_anchors(&pool, Some(thread), None, &tap)
            .await
            .expect("the check ran")
            .expect_err("refused");
        assert!(err.contains("evt-latest"), "got: {err}");

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_notification_with_no_anchor_passes() {
        let (pool, db) = setup_test_db().await;
        let thread = Uuid::new_v4();

        verify_event_anchors(&pool, Some(thread), None, &default_tap(Some(thread), None))
            .await
            .expect("the check ran")
            .expect("nothing to check");
        verify_event_anchors(&pool, None, Some(Uuid::new_v4()), &Tap::Modal)
            .await
            .expect("the check ran")
            .expect("no linked thread, so no anchor");

        pool.close().await;
        teardown_test_db(&db).await;
    }

    const REPAIR_ALIAS_TAPS: &str = include_str!(
        "../../../../lucidos-store/migrations/20260918051213_repair_alias_notification_tap_thread_ids.sql"
    );

    async fn seed_notification(
        pool: &PgPool,
        thread_id: Option<Uuid>,
        tap: serde_json::Value,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO notifications (id, thread_id, title, message, read, created_at, tap) \
             VALUES ($1, $2, 'seeded', 'seeded', false, NOW(), $3)",
        )
        .bind(id)
        .bind(thread_id)
        .bind(sqlx::types::Json(tap))
        .execute(pool)
        .await
        .expect("seed notification");
        id
    }

    async fn tap_of(pool: &PgPool, id: Uuid) -> serde_json::Value {
        sqlx::query_scalar::<_, sqlx::types::Json<serde_json::Value>>(
            "SELECT tap FROM notifications WHERE id = $1",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
        .0
    }

    #[tokio::test]
    async fn the_migration_repairs_the_alias_and_destroys_nothing_else() {
        let (pool, db) = setup_test_db().await;

        let owner = Uuid::new_v4();
        let aliased = seed_notification(
            &pool,
            Some(owner),
            serde_json::json!({"kind": "navigate", "to": {"target": "thread", "id": "current"}}),
        )
        .await;
        let shouty = seed_notification(
            &pool,
            Some(owner),
            serde_json::json!({"kind": "navigate", "to": {"target": "thread", "id": " THIS "}}),
        )
        .await;
        let orphan = seed_notification(
            &pool,
            None,
            serde_json::json!({"kind": "navigate", "to": {"target": "thread", "id": "current"}}),
        )
        .await;
        let healthy_id = Uuid::new_v4();
        let healthy = seed_notification(
            &pool,
            Some(owner),
            serde_json::json!({
                "kind": "navigate",
                "to": {"target": "thread", "id": healthy_id.to_string(), "event_id": "keep-me"}
            }),
        )
        .await;
        let app = seed_notification(
            &pool,
            None,
            serde_json::json!({
                "kind": "navigate",
                "to": {"target": "app", "app_id": "habit-tracker", "id": "not-a-uuid"}
            }),
        )
        .await;
        let simple_id = Uuid::new_v4();
        let unhyphenated = seed_notification(
            &pool,
            Some(owner),
            serde_json::json!({
                "kind": "navigate",
                "to": {"target": "thread", "id": simple_id.simple().to_string()}
            }),
        )
        .await;
        let padded_id = Uuid::new_v4();
        let padded = seed_notification(
            &pool,
            Some(owner),
            serde_json::json!({
                "kind": "navigate",
                "to": {"target": "thread", "id": format!(" {padded_id} ")}
            }),
        )
        .await;

        sqlx::raw_sql(REPAIR_ALIAS_TAPS)
            .execute(&pool)
            .await
            .unwrap();

        for (id, what) in [(aliased, "current"), (shouty, " THIS ")] {
            assert_eq!(
                tap_of(&pool, id).await["to"]["id"],
                serde_json::json!(owner.to_string()),
                "{what} must take the row's own thread"
            );
        }
        assert_eq!(
            tap_of(&pool, orphan).await,
            serde_json::json!({"kind": "modal"}),
            "with no thread to fall back on, the card is the honest landing"
        );
        let kept = tap_of(&pool, healthy).await;
        assert_eq!(kept["to"]["id"], serde_json::json!(healthy_id.to_string()));
        assert_eq!(
            kept["to"]["event_id"],
            serde_json::json!("keep-me"),
            "a healthy tap keeps every sibling field"
        );
        assert_eq!(
            tap_of(&pool, app).await["to"]["id"],
            serde_json::json!("not-a-uuid"),
            "only a thread target names a thread"
        );
        assert_eq!(
            tap_of(&pool, unhyphenated).await["to"]["id"],
            serde_json::json!(simple_id.simple().to_string()),
            "a uuid the parser accepts is not ours to rewrite"
        );
        assert_eq!(
            tap_of(&pool, padded).await["to"]["id"],
            serde_json::json!(format!(" {padded_id} ")),
            "neither is a padded one"
        );

        let repaired: Tap = serde_json::from_value(tap_of(&pool, aliased).await).expect("decodes");
        let mut settled = repaired.clone();
        resolve_thread_tap_id(&mut settled, None).expect("a repaired tap needs no caller");
        assert_eq!(settled, repaired);

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn mark_read_for_event_marks_matching_notifications_and_emits_notification_read() {
        let (pool, db) = setup_test_db().await;
        let (bus, _cb) = EventBus::new(pool.clone());
        let mut rx = bus.subscribe();
        let thread_id = Uuid::new_v4();
        let card_event_id = Uuid::new_v4();
        let other_event_id = Uuid::new_v4();

        // Notification matched via both event_id column and tap.
        let by_col = Uuid::new_v4();
        bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
            id: by_col.to_string(),
            title: "Card waiting".into(),
            message: "Needs answer".into(),
            task_id: None,
            app_id: None,
            thread_id: Some(thread_id.to_string()),
            event_id: Some(card_event_id.to_string()),
            tap: default_tap(Some(thread_id), Some(card_event_id)),
            actor: None,
            audience: None,
            push_group: None,
        }))
        .await
        .unwrap();

        // Notification matched via tap.to.event_id alone (event_id column NULL).
        let by_tap = Uuid::new_v4();
        bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
            id: by_tap.to_string(),
            title: "Tap-only card waiting".into(),
            message: "Needs answer".into(),
            task_id: None,
            app_id: None,
            thread_id: Some(thread_id.to_string()),
            event_id: None,
            tap: default_tap(Some(thread_id), Some(card_event_id)),
            actor: None,
            audience: None,
            push_group: None,
        }))
        .await
        .unwrap();

        // Unrelated notification on the same thread with a different event_id.
        let other_event = Uuid::new_v4();
        bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
            id: other_event.to_string(),
            title: "Other event".into(),
            message: "Unrelated".into(),
            task_id: None,
            app_id: None,
            thread_id: Some(thread_id.to_string()),
            event_id: Some(other_event_id.to_string()),
            tap: default_tap(Some(thread_id), Some(other_event_id)),
            actor: None,
            audience: None,
            push_group: None,
        }))
        .await
        .unwrap();

        // Unrelated modal notification on the same thread with no event_id.
        let modal = Uuid::new_v4();
        bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
            id: modal.to_string(),
            title: "Summary".into(),
            message: "Done".into(),
            task_id: None,
            app_id: None,
            thread_id: Some(thread_id.to_string()),
            event_id: None,
            tap: Tap::Modal,
            actor: None,
            audience: None,
            push_group: None,
        }))
        .await
        .unwrap();

        // Drain the NotificationCreated frames so we only observe NotificationRead below.
        while rx.try_recv().is_ok() {}

        let actor = Some(MessageOrigin::Device {
            device_id: "owner-phone".into(),
        });
        let marked = NotificationStore::mark_read_for_event(
            &pool,
            &bus,
            &Reader::Team,
            card_event_id,
            actor.clone(),
        )
        .await
        .unwrap();
        assert_eq!(marked, 2);

        assert!(NotificationStore::is_read(&pool, by_col, &Reader::Team)
            .await
            .unwrap());
        assert!(NotificationStore::is_read(&pool, by_tap, &Reader::Team)
            .await
            .unwrap());
        assert!(
            NotificationStore::is_read(&pool, by_col, &kim())
                .await
                .unwrap(),
            "team-wide read clears the notification for every user"
        );
        assert!(
            !NotificationStore::is_read(&pool, other_event, &Reader::Team)
                .await
                .unwrap(),
            "unrelated event notification must stay unread"
        );
        assert!(
            !NotificationStore::is_read(&pool, modal, &Reader::Team)
                .await
                .unwrap(),
            "unrelated modal notification on the same thread must stay unread"
        );

        let mut announced = std::collections::BTreeSet::new();
        let mut dismissed = std::collections::BTreeSet::new();
        while let Ok(ev) = rx.try_recv() {
            match ev.typed {
                BusEvent::System(SystemEvent::NotificationRead { id, .. }) => {
                    announced.insert(id);
                }
                BusEvent::System(SystemEvent::NativePushDismissRequested {
                    notification_id: Some(id),
                    ..
                }) => {
                    dismissed.insert(id.to_string());
                }
                _ => {}
            }
        }
        let expected = std::collections::BTreeSet::from([by_col.to_string(), by_tap.to_string()]);
        assert_eq!(announced, expected);
        assert_eq!(dismissed, expected);

        // Idempotent on second call.
        assert_eq!(
            NotificationStore::mark_read_for_event(
                &pool,
                &bus,
                &Reader::Team,
                card_event_id,
                actor,
            )
            .await
            .unwrap(),
            0
        );
        assert!(rx.try_recv().is_err());

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn mark_read_for_answered_card_clears_queued_and_asked_anchors() {
        let (pool, db) = setup_test_db().await;
        let (bus, _cb) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        let queued_id = Uuid::new_v4();
        let asked_id = Uuid::new_v4();
        let tool_use_id = "tu-queued-and-asked";

        sqlx::query(
            "INSERT INTO events (id, aggregate_id, aggregate, event_type, thread_id, payload) \
             VALUES ($1, $2, 'thread', 'UserQuestionQueued', $2, $3), \
                    ($4, $2, 'thread', 'UserQuestionAsked', $2, $3)",
        )
        .bind(queued_id)
        .bind(thread_id)
        .bind(serde_json::json!({ "tool_use_id": tool_use_id }))
        .bind(asked_id)
        .execute(&pool)
        .await
        .unwrap();

        let queued_notice = Uuid::new_v4();
        let asked_notice = Uuid::new_v4();
        for (notice_id, anchor_id) in [(queued_notice, queued_id), (asked_notice, asked_id)] {
            bus.emit(BusEvent::System(SystemEvent::NotificationCreated {
                id: notice_id.to_string(),
                title: "Question waiting".into(),
                message: "Needs answer".into(),
                task_id: None,
                app_id: None,
                thread_id: Some(thread_id.to_string()),
                event_id: Some(anchor_id.to_string()),
                tap: default_tap(Some(thread_id), Some(anchor_id)),
                actor: None,
                audience: None,
                push_group: None,
            }))
            .await
            .unwrap();
        }

        NotificationStore::mark_read_for_answered_card(
            &pool,
            &bus,
            thread_id,
            &["UserQuestionAsked", "UserQuestionQueued"],
            "tool_use_id",
            tool_use_id,
            None,
        )
        .await;

        assert!(
            NotificationStore::is_read(&pool, queued_notice, &Reader::Team)
                .await
                .unwrap(),
            "notification anchored to UserQuestionQueued should be marked read"
        );
        assert!(
            NotificationStore::is_read(&pool, asked_notice, &Reader::Team)
                .await
                .unwrap(),
            "notification anchored to UserQuestionAsked should be marked read"
        );

        pool.close().await;
        teardown_test_db(&db).await;
    }
}
