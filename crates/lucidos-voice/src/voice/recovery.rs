use sqlx::PgPool;
use uuid::Uuid;

use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent, VoiceSessionEndReason};

pub async fn settle_orphan_voice_sessions(pool: &PgPool, event_bus: &EventBus) {
    let rows: Vec<(Uuid, Uuid)> = match sqlx::query_as(
        "SELECT e.thread_id, (e.payload->>'session_id')::uuid \
         FROM events e \
         WHERE e.event_type = 'VoiceSessionStarted' \
           AND e.thread_id IS NOT NULL \
           AND NOT EXISTS ( \
             SELECT 1 FROM events x \
             WHERE x.event_type = 'VoiceSessionEnded' \
               AND x.payload->>'session_id' = e.payload->>'session_id' \
           )",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            log_legacy!("[Recovery] The orphan voice-session query failed: {}", e);
            return;
        }
    };

    if rows.is_empty() {
        return;
    }
    log_legacy!(
        "[Recovery] Settling {} voice session(s) the last engine died holding",
        rows.len()
    );

    for (thread_id, session_id) in rows {
        event_bus
            .emit_or_log(
                BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::VoiceSessionEnded {
                        session_id,
                        reason: VoiceSessionEndReason::EngineShutdown,
                        duration_secs: 0,
                        spoken_result_ids: None,
                    },
                    meta: EventMeta::with_actor(Some(MessageOrigin::system())),
                },
                "[Recovery] VoiceSessionEnded (orphan)",
            )
            .await;
    }
}

use crate::engine::event_bus::SystemEvent;
use crate::engine::types::SharedEngine;
use crate::scheduler::notifications::{NavigateTarget, NavigateUi, Tap};

const TITLE: &str = "Voice call";
const MESSAGE: &str = "Your reply is ready in Home.";

pub fn watch_late_results(engine: &SharedEngine) {
    use tokio::sync::broadcast::error::RecvError;
    let mut events = engine.event_bus.subscribe();
    let weak = std::sync::Arc::downgrade(engine);
    tokio::spawn(async move {
        let mut result = None;
        loop {
            let Some(engine) = weak.upgrade() else { return };
            let delivered =
                notify_late_results(&engine.event_bus, result, |id, thread, event, tap| {
                    crate::scheduler::push::send_push_to_all_with_app(
                        &engine,
                        TITLE,
                        MESSAGE,
                        Some(id),
                        None,
                        Some(thread),
                        Some(event),
                        tap,
                    );
                })
                .await;
            drop(engine);
            if let Err(error) = delivered {
                log_legacy!("[Voice] Late reply notification failed: {}", error);
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                result = None;
                continue;
            }
            result = loop {
                match events.recv().await {
                    Ok(e)
                        if matches!(
                            e.typed,
                            BusEvent::Thread {
                                event: ThreadEvent::ResponseGenerated { .. }
                                    | ThreadEvent::VoiceSessionEnded { .. },
                                ..
                            }
                        ) =>
                    {
                        break Some(e.event_id)
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => break None,
                    Err(RecvError::Closed) => return,
                }
            };
        }
    });
}

// One serial consumer subscribes before catch-up. Replay checks the immutable
// event even if the user has since cleared the notification.
pub(crate) async fn notify_late_results(
    bus: &EventBus,
    result: Option<Uuid>,
    push: impl Fn(Uuid, Uuid, Uuid, Tap),
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "WITH requests AS (
           SELECT thread_id, id::text AS request, id::text AS delegation, sequence
             FROM events WHERE event_type='WorkDelegated'
           UNION ALL
           SELECT thread_id, payload->>'request_event_id', payload->>'injected_message_id', sequence
             FROM events WHERE event_type='PromptInjected' AND payload ? 'injected_message_id'
         )
         SELECT DISTINCT r.thread_id, r.id FROM events r
         JOIN requests q ON q.thread_id=r.thread_id AND q.request=r.payload->>'request_event_id'
           AND q.sequence<r.sequence
         JOIN events d ON d.thread_id=q.thread_id AND d.event_type='WorkDelegated'
           AND d.id::text=q.delegation AND d.sequence<=q.sequence
         JOIN events s ON s.thread_id=d.thread_id AND s.event_type='VoiceSessionStarted'
           AND s.payload->>'session_id'=d.payload->>'session_id' AND s.sequence<d.sequence
           AND s.payload->>'transport' IS NOT NULL
         JOIN events x ON x.thread_id=d.thread_id AND x.event_type='VoiceSessionEnded'
           AND x.payload->>'session_id'=d.payload->>'session_id'
           AND x.sequence >= d.sequence
         WHERE r.event_type='ResponseGenerated'
           AND NULLIF(btrim(r.payload->>'text'), '') IS NOT NULL
           AND ($1::uuid IS NULL OR r.id=$1 OR x.id=$1)
           AND CASE WHEN x.payload ? 'spoken_result_ids'
               THEN NOT (x.payload->'spoken_result_ids' ? r.id::text)
               ELSE x.sequence <= r.sequence END",
    )
    .bind(result)
    .fetch_all(bus.pool())
    .await?;
    for (thread, event) in rows {
        let id = Uuid::new_v5(&event, b"voice-late-result");
        if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM events WHERE id=$1)")
            .bind(id)
            .fetch_one(bus.pool())
            .await?
        {
            continue;
        }
        let tap = Tap::Navigate {
            to: Box::new(NavigateUi {
                target: NavigateTarget::Thread,
                id: Some(thread.to_string()),
                event_id: Some(event.to_string()),
                ..Default::default()
            }),
        };
        let audience = crate::core::store::thread_audience::audience_of_notification(
            bus.pool(),
            &tap,
            Some(event),
            &crate::gateway_users::current(),
        )
        .await?
        .device_ids();
        bus.emit_system_once(
            id,
            SystemEvent::NotificationCreated {
                id: id.to_string(),
                title: TITLE.into(),
                message: MESSAGE.into(),
                task_id: None,
                app_id: None,
                thread_id: Some(thread.to_string()),
                event_id: Some(event.to_string()),
                tap: tap.clone(),
                actor: None,
                audience,
                push_group: None,
            },
        )
        .await?;
        push(id, thread, event, tap);
    }
    Ok(())
}
