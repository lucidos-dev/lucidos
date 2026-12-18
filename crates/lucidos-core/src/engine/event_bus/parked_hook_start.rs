use serde_json::Value;
use uuid::Uuid;

use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, ThreadEvent};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn occupied() -> BoxError {
    Box::new(super::HookRefusal {
        slug: None,
        cause: crate::core::event_hooks::RefusalCause::MissingInput,
        reason: "This thread is waiting for an earlier event hook answer.".into(),
        input: None,
        reenter_prompt: None,
        action: None,
    })
}

pub(super) async fn check_starter(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread_id: Uuid,
    event_id: Uuid,
) -> Result<(), BoxError> {
    let conflicting: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM parked_hook_starts WHERE thread_id=$1 AND starter_id<>$2)",
    )
    .bind(thread_id)
    .bind(event_id)
    .fetch_one(&mut **tx)
    .await?;
    if conflicting {
        return Err(occupied());
    }
    Ok(())
}

pub struct ParkHookStart {
    pub card_id: Uuid,
    pub starter_id: Uuid,
    pub previous_card: Option<Uuid>,
    pub starter: ThreadEvent,
    pub meta: EventMeta,
    pub state: Value,
    pub title: Option<String>,
}

impl ParkHookStart {
    pub(super) async fn save(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread_id: Uuid,
    ) -> Result<bool, BoxError> {
        if let Some(previous) = self.previous_card {
            let result = sqlx::query(
                "UPDATE parked_hook_starts SET card_id=$2, start=$3
                 WHERE thread_id=$1 AND card_id=$4",
            )
            .bind(thread_id)
            .bind(self.card_id)
            .bind(&self.state)
            .bind(previous)
            .execute(&mut **tx)
            .await?;
            return Ok(result.rows_affected() == 1);
        }
        if crate::engine::consumption_claim::was_removed(&mut **tx, thread_id, self.starter_id)
            .await?
        {
            return Ok(false);
        }
        let result = sqlx::query(
            "INSERT INTO parked_hook_starts (thread_id, card_id, starter_id, start)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(thread_id)
        .bind(self.card_id)
        .bind(self.starter_id)
        .bind(&self.state)
        .execute(&mut **tx)
        .await?;
        if result.rows_affected() == 0 {
            check_starter(tx, thread_id, self.starter_id).await?;
            return Ok(false);
        }
        let source = self.meta.channel.unwrap_or(EventChannel::Chat);
        let (
            text,
            parent,
            spawning,
            wake,
            trigger_id,
            trigger_name,
            continue_key,
            go_to_review,
            human,
        ) = match &self.starter {
            ThreadEvent::MessageReceived {
                text,
                parent_thread_id,
                spawning_event_id,
                wake_mode,
                mode,
                ..
            } => (
                Some(text.as_str()),
                *parent_thread_id,
                *spawning_event_id,
                wake_mode.map(|mode| mode.as_str()),
                None,
                None,
                None,
                false,
                *mode == ActorMode::Human,
            ),
            ThreadEvent::TriggerStarted {
                prompt,
                trigger_id,
                trigger_name,
                continue_key,
                go_to_review,
                ..
            } => (
                prompt.as_deref(),
                None,
                None,
                None,
                Some(trigger_id.as_str()),
                trigger_name.as_deref(),
                continue_key.as_deref(),
                *go_to_review,
                false,
            ),
            _ => return Err("Event cannot park a start".into()),
        };
        let backend = self.meta.initial_coding_agent.map(|agent| agent.as_str());
        let projected = sqlx::query(
            "INSERT INTO thread_summaries (
                 thread_id, first_message, title, source, initiator, message_count, state, status,
                 parent_thread_id, spawning_event_id, depth, parent_callback_pending, wake_mode,
                 trigger_id, trigger_name, continue_key, coding_agent, is_coding_agent, trigger_go_to_review
             ) VALUES ($1, $2, $3, $4,
                 CASE WHEN $13 AND NOT EXISTS (SELECT 1 FROM thread_summaries
                       WHERE thread_id = $5 AND initiator = 'system') THEN 'user' ELSE 'system' END,
                 0, 'active', 'idle', $5, $6,
                 CASE WHEN $5 IS NULL THEN 0 ELSE COALESCE(
                    (SELECT depth FROM thread_summaries WHERE thread_id=$5), 0) + 1 END,
                 $5 IS NOT NULL, $7, $8, $9, $10, $11, $12, $14)
             ON CONFLICT (thread_id) DO UPDATE
                 SET first_message=COALESCE(thread_summaries.first_message, EXCLUDED.first_message),
                     title=COALESCE(thread_summaries.title, EXCLUDED.title),
                     source=EXCLUDED.source, initiator=EXCLUDED.initiator, state='active',
                     parent_thread_id=EXCLUDED.parent_thread_id, spawning_event_id=EXCLUDED.spawning_event_id,
                     depth=EXCLUDED.depth, parent_callback_pending=EXCLUDED.parent_callback_pending,
                     wake_mode=EXCLUDED.wake_mode, coding_agent=EXCLUDED.coding_agent,
                     is_coding_agent=EXCLUDED.is_coding_agent
                 WHERE thread_summaries.state='composing'",
        )
        .bind(thread_id)
        .bind(text)
        .bind(&self.title)
        .bind(source.thread_source())
        .bind(parent)
        .bind(spawning)
        .bind(wake)
        .bind(trigger_id)
        .bind(trigger_name)
        .bind(continue_key)
        .bind(backend)
        .bind(source == EventChannel::CODING_AGENT)
        .bind(human)
        .bind(go_to_review)
        .execute(&mut **tx)
        .await?;
        if let Some(parent) = parent.filter(|_| projected.rows_affected() != 0) {
            super::projection::propagation::hold_parent_recount_lock(tx, thread_id).await?;
            sqlx::query(
                "UPDATE thread_summaries SET active_children_count = active_children_count + 1,
                         total_children_count = total_children_count + 1 WHERE thread_id = $1",
            )
            .bind(parent)
            .execute(&mut **tx)
            .await?;
        }
        Ok(true)
    }
}

pub(super) enum ParkedHookDisposition {
    RecordStarter(Uuid),
    Fail(Uuid),
}

impl ParkedHookDisposition {
    pub(super) async fn commit(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread_id: Uuid,
    ) -> Result<bool, sqlx::Error> {
        let (sql, card_id) = match self {
            Self::RecordStarter(card) => (
                "UPDATE parked_hook_starts SET starter_recorded = TRUE
                 WHERE thread_id = $1 AND card_id = $2 AND NOT starter_recorded",
                card,
            ),
            Self::Fail(card) => (
                "WITH removed AS (
                    DELETE FROM parked_hook_starts
                    WHERE thread_id = $1 AND card_id = $2 AND NOT starter_recorded
                    RETURNING thread_id
                 )
                 UPDATE thread_summaries SET continue_key = CASE WHEN message_count=0
                     THEN NULL ELSE continue_key END
                 WHERE thread_id IN (SELECT thread_id FROM removed)",
                card,
            ),
        };
        Ok(sqlx::query(sql)
            .bind(thread_id)
            .bind(card_id)
            .execute(&mut **tx)
            .await?
            .rows_affected()
            == 1)
    }
}
