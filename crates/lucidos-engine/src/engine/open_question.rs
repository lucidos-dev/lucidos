use uuid::Uuid;

use super::permission::PermissionRequest;
use super::question_park_sql::{open_cards, OpenCard, OpenCardKind};
use super::thread_events::QuestionOption;

#[derive(Debug, Clone, PartialEq)]
pub struct OpenQuestion {
    pub sequence: i64,
    pub tool_use_id: String,
    pub question: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
    pub permission_request: Option<OpenRequest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenRequest {
    pub awaited: bool,
    pub words_answer: bool,
    /// The card lists several acts, so its text can be very long.
    pub batch: bool,
}

impl OpenRequest {
    pub fn of(payload: &serde_json::Value) -> Option<Self> {
        let request = payload.get("permission_request").filter(|r| !r.is_null())?;
        let has = |key: &str| request.get(key).is_some_and(|v| !v.is_null());
        Some(Self {
            awaited: has("prepared"),
            batch: has("batch"),
            words_answer: !has("prepared")
                && !has("unattested_act")
                && request["action"] != "use-raw-credential"
                && request["action"] != "continue-on-metered-billing"
                && request["choices"]
                    .as_object()
                    .is_some_and(|choices| !choices.is_empty()),
        })
    }
}

impl From<&PermissionRequest> for OpenRequest {
    fn from(request: &PermissionRequest) -> Self {
        Self {
            awaited: request.prepared.is_some(),
            batch: request.batch.is_some(),
            words_answer: request.words_answer(),
        }
    }
}

pub async fn open_question(pool: &sqlx::PgPool, thread_id: Uuid) -> Option<OpenQuestion> {
    try_open_question(pool, thread_id)
        .await
        .unwrap_or_else(|e| {
            log_legacy!("[Recovery] Could not read {thread_id}'s open question: {e}");
            None
        })
}

pub async fn try_open_question(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Option<OpenQuestion>, sqlx::Error> {
    let cards = open_cards(pool, thread_id).await?;
    Ok(question_from_open_cards(&cards))
}

pub fn question_from_open_cards(cards: &[OpenCard]) -> Option<OpenQuestion> {
    let card = cards
        .iter()
        .find(|card| !matches!(card.kind, OpenCardKind::PermissionPrompt { .. }))?;
    parse_question(card.sequence, &card.payload)
}

fn parse_question(sequence: i64, payload: &serde_json::Value) -> Option<OpenQuestion> {
    let text = |key: &str| Some(payload.get(key)?.as_str()?.trim()).filter(|s| !s.is_empty());
    let question = text("question")?;
    let tool_use_id = text("tool_use_id")?;
    let options = payload
        .get("options")
        .cloned()
        .and_then(|v| serde_json::from_value::<Vec<QuestionOption>>(v).ok())
        .unwrap_or_default();
    Some(OpenQuestion {
        sequence,
        tool_use_id: tool_use_id.to_string(),
        question: question.to_string(),
        options,
        multi_select: payload
            .get("multi_select")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        permission_request: OpenRequest::of(payload),
    })
}
