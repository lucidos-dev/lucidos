use serde_json::Value;
use uuid::Uuid;

use super::{PermissionRequest, RequestCard};
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::question_parsing::synth_question_id;
use crate::engine::thread_events::permission::request::CARD_ID_PREFIX;
use crate::engine::thread_events::{AnswerKind, EventMeta, ThreadEvent};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const ENGINE_CARD_REFUSAL: &str =
    "Lucidos already raised that card for the owner. End your turn and let the owner answer it.";

pub async fn prepare_request(
    bus: &EventBus,
    thread_id: Uuid,
    card: RequestCard,
) -> Result<String, BoxError> {
    let request_id = format!("{CARD_ID_PREFIX}{}", Uuid::new_v4());
    let (words, mut request) = card.into_parts();
    request.prepared = Some(request_id.clone());
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::PermissionRequestPrepared {
            request_id: request_id.clone(),
            request,
            card: words,
        },
        meta: EventMeta::NONE,
    })
    .await?;
    Ok(request_id)
}

const QUESTION_CARD_PREFIX: &str = "qcard-";

pub const QUESTION_REPLAY_MISMATCH: &str =
    "This question tool call already names a different card. Run the question tool with a new call.";

pub const QUIET_ANSWER_NOTE: &str = "The user picked a quiet option: \
    end this turn now. Do not call tools or write a reply. Lucidos will show the option’s fixed reply.";

pub async fn prepare_question_card(
    bus: &EventBus,
    thread_id: Uuid,
    questions: Value,
) -> Result<String, BoxError> {
    let card_id = format!("{QUESTION_CARD_PREFIX}{}", Uuid::new_v4());
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::QuestionCardPrepared {
            card_id: card_id.clone(),
            questions,
        },
        meta: EventMeta::NONE,
    })
    .await?;
    Ok(card_id)
}

#[derive(Debug)]
pub struct PreparedQuestion {
    pub card_id: String,
    pub replay: Option<AnswerKind>,
}

#[derive(Debug)]
pub enum PreparedAsk {
    Ordinary,
    Request {
        request: Box<PermissionRequest>,
        questions: Value,
    },
    Question {
        binding: PreparedQuestion,
        questions: Value,
    },
}

#[derive(Clone, Copy, Debug, Default)]
pub enum QuestionCardKind<'a> {
    #[default]
    Ordinary,
    PermissionRequest,
    Prepared(&'a str),
}

#[derive(Clone, Copy)]
pub struct ResolvedCard<'a> {
    pub questions: &'a Value,
    pub kind: QuestionCardKind<'a>,
}

impl PreparedAsk {
    pub fn resolved<'a>(&'a self, original: &'a Value) -> ResolvedCard<'a> {
        ResolvedCard {
            questions: self.questions(original),
            kind: self.kind(),
        }
    }

    pub fn questions<'a>(&'a self, original: &'a Value) -> &'a Value {
        match self {
            Self::Ordinary => original,
            Self::Request { questions, .. } | Self::Question { questions, .. } => questions,
        }
    }

    pub fn kind(&self) -> QuestionCardKind<'_> {
        match self {
            Self::Ordinary => QuestionCardKind::Ordinary,
            Self::Request { .. } => QuestionCardKind::PermissionRequest,
            Self::Question { binding, .. } => QuestionCardKind::Prepared(&binding.card_id),
        }
    }

    pub fn into_binding(self) -> (Option<PermissionRequest>, Option<PreparedQuestion>) {
        match self {
            Self::Ordinary => (None, None),
            Self::Request { request, .. } => (Some(*request), None),
            Self::Question { binding, .. } => (None, Some(binding)),
        }
    }
}

/// INVARIANT: A prepared id resolves on its own thread, after the last restore.
pub async fn prepared_ask(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    tool_use_id: &str,
    questions: &serde_json::Value,
) -> Result<PreparedAsk, String> {
    let Some(entries) = questions.as_array() else {
        return Ok(PreparedAsk::Ordinary);
    };
    let Some(request_id) = entries
        .iter()
        .filter_map(crate::engine::question_parsing::question_text)
        .find(|t| t.starts_with(CARD_ID_PREFIX) || t.starts_with(QUESTION_CARD_PREFIX))
    else {
        return Ok(PreparedAsk::Ordinary);
    };
    let is_question_card = request_id.starts_with(QUESTION_CARD_PREFIX);
    if entries.len() != 1 {
        let kind = if is_question_card {
            "prepared question card"
        } else {
            "permission request"
        };
        return Err(format!(
            "Ask a {kind} on its own: one question, whose text is the id and nothing else."
        ));
    }
    if entries[0]
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|option| option.get("emits").is_some_and(|value| !value.is_null()))
    {
        return Err(if is_question_card {
            "Bind option events when you run `lucidos prepare-question`, not on the native question call."
        } else {
            "Option events require an ordinary question card."
        }.into());
    }
    if is_question_card {
        return resolve_question_card(pool, thread_id, tool_use_id, request_id).await;
    }
    resolve_permission_request(pool, thread_id, &request_id).await
}

async fn resolve_question_card(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    tool_use_id: &str,
    card_id: String,
) -> Result<PreparedAsk, String> {
    // Only a different call needs card replay. The walker replays the original
    // call by tool id, including its cancellation or an outstanding wait.
    type Row = (Value, Option<String>, Option<sqlx::types::Json<AnswerKind>>);
    let (questions, claim, answer): Row = sqlx::query_as(concat!(
        "SELECT p.payload->'questions', c.payload->>'tool_use_id', a.payload->'answer'
         FROM events p
         LEFT JOIN events c ON c.thread_id = p.thread_id AND c.sequence > p.sequence
           AND c.event_type IN ('UserQuestionAsked', 'UserQuestionQueued')
           AND c.payload->>'prepared_card' = $2 AND c.payload->>'tool_use_id' <> $3
         LEFT JOIN events a ON a.thread_id = c.thread_id AND a.sequence > c.sequence
           AND a.event_type = 'UserQuestionAnswered'
           AND a.payload->>'tool_use_id' = c.payload->>'tool_use_id'
         WHERE p.thread_id = $1 AND p.event_type = 'QuestionCardPrepared'
           AND p.payload->>'card_id' = $2 AND p.sequence > ",
        crate::restore_floor_sql!(),
        " ORDER BY p.sequence DESC, c.sequence, a.sequence LIMIT 1"
    ))
    .bind(thread_id)
    .bind(&card_id)
    .bind(synth_question_id(tool_use_id, 0))
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("Could not read the prepared question card: {e}"))?
    .ok_or_else(|| {
        format!(
        "No prepared question card {card_id} exists on this thread. Run `lucidos prepare-question` \
         on this thread, then ask with the id it prints."
    )
    })?;
    let replay = match (claim, answer) {
        (None, _) => None,
        (Some(_), None) => return Err(ENGINE_CARD_REFUSAL.into()),
        (Some(_), Some(sqlx::types::Json(answer))) if answer.is_question_answer() => Some(answer),
        _ => return Err("That prepared question card was already asked. Run `lucidos prepare-question` for a new card.".into()),
    };
    Ok(PreparedAsk::Question {
        binding: PreparedQuestion { card_id, replay },
        questions,
    })
}

async fn resolve_permission_request(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    request_id: &str,
) -> Result<PreparedAsk, String> {
    let row: Option<(Value, Value)> = sqlx::query_as(concat!(
        "SELECT payload->'request', payload->'card' FROM events \
         WHERE aggregate_id = $1 AND event_type = 'PermissionRequestPrepared' \
           AND payload->>'request_id' = $2 \
           AND sequence > ",
        crate::restore_floor_sql!(),
        " ORDER BY sequence DESC LIMIT 1"
    ))
    .bind(thread_id.to_string())
    .bind(request_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("Could not read the permission request: {e}"))?;
    let Some((request, card)) = row else {
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM events uqa WHERE ({open} OR (uqa.aggregate_id = $1 \
               AND {queued})) \
             AND uqa.payload->>'tool_use_id' = $2 \
             AND uqa.payload->'permission_request' IS NOT NULL)",
            open = crate::engine::question_park_sql::open_posted_card_sql("uqa", "$1"),
            queued = crate::engine::question_park_sql::waiting_queued_card_sql("uqa"),
        );
        let raised: bool = sqlx::query_scalar(&sql)
            .bind(thread_id.to_string())
            .bind(request_id)
            .fetch_one(pool)
            .await
            .map_err(|e| format!("Could not read the permission card: {e}"))?;
        if raised {
            return Err(ENGINE_CARD_REFUSAL.into());
        }
        return Err(format!(
            "No permission request {request_id} exists on this thread. Run \
             `lucidos ask-permission` or `lucidos permissions batch` from this thread first, \
             then ask with the id it prints."
        ));
    };
    let unreadable = |e: serde_json::Error| format!("The permission request is unreadable: {e}");
    let request: PermissionRequest = serde_json::from_value(request).map_err(unreadable)?;
    let card: super::PreparedCard = serde_json::from_value(card).map_err(unreadable)?;
    let ids: std::collections::BTreeSet<String> = super::parsed_options(&card)
        .into_iter()
        .map(|o| o.id)
        .collect();
    if !ids.iter().eq(request.choices.keys()) {
        return Err("The permission request's options no longer match its card.".to_string());
    }
    Ok(PreparedAsk::Request {
        questions: card.questions(),
        request: Box::new(request),
    })
}
