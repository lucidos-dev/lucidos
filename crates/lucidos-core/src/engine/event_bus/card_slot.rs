//! INVARIANT: The *card slot*: one open card per thread. The Validate phase consults it
//! under the per-thread append lock, so "is a card open?" cannot race.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::engine::question_park_sql::open_card_exists;
use crate::engine::thread_events::ThreadEvent;

#[derive(Debug)]
pub struct CardSlotTaken;

impl std::fmt::Display for CardSlotTaken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("card_slot_taken")
    }
}

impl std::error::Error for CardSlotTaken {}

pub(super) fn prompt_request_id(event: &ThreadEvent) -> Option<&str> {
    match event {
        ThreadEvent::CodingAgentPermissionRequest { request_id, .. }
        | ThreadEvent::CommandPermissionRequested { request_id, .. }
        | ThreadEvent::McpPermissionRequested { request_id, .. } => Some(request_id),
        _ => None,
    }
}

pub(super) fn can_open_card(event: &ThreadEvent) -> bool {
    matches!(event, ThreadEvent::UserQuestionAsked { .. }) || prompt_request_id(event).is_some()
}

pub fn prompt_resolution_id(event: &ThreadEvent) -> Option<&str> {
    match event {
        ThreadEvent::CodingAgentPermissionResolved { request_id, .. }
        | ThreadEvent::CommandPermissionResolved { request_id, .. }
        | ThreadEvent::McpPermissionResolved { request_id, .. } => Some(request_id),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CardAdmission {
    Post,
    Queue(QueueReason),
    Drop,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum QueueReason {
    CardOpen,
    TurnRunning,
}

pub(super) async fn admit_question(
    tx: &mut PgConnection,
    thread_id: Uuid,
    tool_use_id: &str,
    waits_for_turn_end: bool,
    emits: bool,
    prepared_card: Option<&str>,
) -> Result<CardAdmission, Box<dyn std::error::Error + Send + Sync>> {
    check_prepared_claim(tx, thread_id, tool_use_id, prepared_card).await?;
    if card_event_exists(tx, thread_id, "UserQuestionQueued", tool_use_id).await? {
        let settled = card_event_exists(tx, thread_id, "UserQuestionAsked", tool_use_id).await?
            || card_event_exists(tx, thread_id, "UserQuestionAnswered", tool_use_id).await?;
        if settled
            || open_card_exists(tx, thread_id).await?
            || (waits_for_turn_end && turn_runs(tx, thread_id).await?)
        {
            return Ok(CardAdmission::Drop);
        }
        return Ok(CardAdmission::Post);
    }
    if card_event_exists(tx, thread_id, "UserQuestionAsked", tool_use_id).await? {
        // A stale device pick carries only the option id. Never let that id acquire
        // different event metadata after the question was shown.
        let previously_emitted_options: bool = sqlx::query_scalar(
            r#"SELECT EXISTS(SELECT 1 FROM events WHERE thread_id = $1
             AND event_type = 'UserQuestionAsked' AND payload->>'tool_use_id' = $2
             AND payload->'options' @> '[{"emits":{}}]')"#,
        )
        .bind(thread_id)
        .bind(tool_use_id)
        .fetch_one(&mut *tx)
        .await?;
        return Ok(
            if prepared_card.is_some() || emits || previously_emitted_options {
                CardAdmission::Drop
            } else {
                CardAdmission::Post
            },
        );
    }
    if open_card_exists(tx, thread_id).await? {
        return Ok(CardAdmission::Queue(QueueReason::CardOpen));
    }
    if waits_for_turn_end && turn_runs(tx, thread_id).await? {
        return Ok(CardAdmission::Queue(QueueReason::TurnRunning));
    }
    Ok(CardAdmission::Post)
}

async fn check_prepared_claim(
    tx: &mut PgConnection,
    thread_id: Uuid,
    tool_use_id: &str,
    prepared_card: Option<&str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (mismatch, used): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM events WHERE thread_id = $1
             AND event_type IN ('UserQuestionAsked', 'UserQuestionQueued')
             AND payload->>'tool_use_id' = $2
             AND payload->>'prepared_card' IS DISTINCT FROM $3),
           EXISTS(SELECT 1 FROM events WHERE thread_id = $1
             AND event_type IN ('UserQuestionAsked', 'UserQuestionQueued')
             AND payload->>'prepared_card' = $3 AND payload->>'tool_use_id' <> $2)",
    )
    .bind(thread_id)
    .bind(tool_use_id)
    .bind(prepared_card)
    .fetch_one(&mut *tx)
    .await?;
    if mismatch {
        return Err(super::super::permission::prepare::QUESTION_REPLAY_MISMATCH.into());
    }
    if used {
        return Err("Another call already claimed this prepared card. Call the question tool again with the same id.".into());
    }
    Ok(())
}

async fn turn_runs(tx: &mut PgConnection, thread_id: Uuid) -> Result<bool, sqlx::Error> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(tx)
            .await?;
    Ok(status.as_deref() == Some(crate::engine::thread_lifecycle::ThreadStatus::Running.as_str()))
}

/// INVARIANT: Whether the card `tool_use_id` names is queued and never posted. The owner
/// has not seen such a card, so no answer of theirs may land on it.
pub(crate) async fn is_queued_unposted(
    tx: &mut PgConnection,
    thread_id: Uuid,
    tool_use_id: &str,
) -> Result<bool, sqlx::Error> {
    Ok(
        card_event_exists(tx, thread_id, "UserQuestionQueued", tool_use_id).await?
            && !card_event_exists(tx, thread_id, "UserQuestionAsked", tool_use_id).await?,
    )
}

pub(super) async fn is_open_question(
    tx: &mut PgConnection,
    thread_id: Uuid,
    tool_use_id: &str,
) -> Result<bool, sqlx::Error> {
    use crate::engine::question_park_sql::open_posted_card_sql;

    sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM events q WHERE q.payload->>'tool_use_id' = $2 AND {})",
        open_posted_card_sql("q", "$1"),
    ))
    .bind(thread_id.to_string())
    .bind(tool_use_id)
    .fetch_one(tx)
    .await
}

async fn card_event_exists(
    conn: &mut PgConnection,
    thread_id: Uuid,
    event_type: &str,
    tool_use_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM events WHERE aggregate_id = $1 \
         AND event_type = $2 AND payload->>'tool_use_id' = $3)",
    )
    .bind(thread_id.to_string())
    .bind(event_type)
    .bind(tool_use_id)
    .fetch_one(conn)
    .await
}

/// First persisted post for this logical card. The caller holds the source
/// thread append lock. A retry can retain its existing source-event behavior
/// while the opening keeps the first post's identity.
pub(super) async fn first_opening(
    tx: &mut PgConnection,
    thread_id: Uuid,
    event_id: Uuid,
    event: &ThreadEvent,
    resolved_in_batch: &[String],
) -> Result<Option<super::SubThreadCardKind>, sqlx::Error> {
    use super::SubThreadCardKind::{PermissionRequest, Question};

    let (key, id, kind) = match event {
        ThreadEvent::UserQuestionAsked {
            tool_use_id,
            permission_request,
            ..
        } => (
            "tool_use_id",
            tool_use_id.as_str(),
            if permission_request.is_some() {
                PermissionRequest
            } else {
                Question
            },
        ),
        _ => {
            let Some(id) =
                prompt_request_id(event).filter(|id| !resolved_in_batch.iter().any(|r| r == id))
            else {
                return Ok(None);
            };
            ("request_id", id, PermissionRequest)
        }
    };
    let first: Uuid = sqlx::query_scalar(
        "SELECT id FROM events WHERE aggregate = 'thread' AND aggregate_id = $1
         AND event_type = $2 AND payload->>$3 = $4 ORDER BY sequence LIMIT 1",
    )
    .bind(thread_id.to_string())
    .bind(event.event_type())
    .bind(key)
    .bind(id)
    .fetch_one(tx)
    .await?;
    Ok((first == event_id).then_some(kind))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        seed_coding_thread, seed_open_card, setup_test_db, teardown_test_db,
    };

    #[tokio::test]
    async fn losing_the_claim_race_directs_the_caller_to_the_same_id() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = super::super::EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let card = "qcard-example";
        seed_open_card(
            &pool,
            thread,
            "UserQuestionAsked",
            serde_json::json!({
                "tool_use_id":"first#q0", "prepared_card":card
            }),
        )
        .await;
        let mut tx = pool.begin().await.unwrap();
        let error = check_prepared_claim(&mut tx, thread, "second#q0", Some(card))
            .await
            .unwrap_err();
        tx.rollback().await.unwrap();
        assert!(error.to_string().contains("with the same id"), "{error}");
        teardown_test_db(&db).await;
    }
}
