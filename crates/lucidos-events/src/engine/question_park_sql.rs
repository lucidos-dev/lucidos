use serde::Deserialize;
use sqlx::types::Json;
use uuid::Uuid;

use crate::engine::thread_events::permission::legacy::LegacyLane;

pub const TRIGGER_START_SETTLED_EVENT_TYPES: &[&str] = &[
    "SessionStarted",
    "ResponseGenerated",
    "ResponseFailed",
    "ResponseCanceled",
    "ResponseAborted",
];

fn trigger_start_settled_event_types_sql() -> &'static str {
    static SQL: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| quoted_list(TRIGGER_START_SETTLED_EVENT_TYPES.iter().copied()));
    &SQL
}

pub fn coding_trigger_start_card_sql(alias: &str) -> String {
    use crate::engine::thread_events::{
        permission::{action_wire, Action},
        EventChannel,
    };

    static ACTIONS: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let trigger = action_wire(Action::StartTriggerCodingAgent)
            .expect("permission actions serialize as strings");
        let billing = action_wire(Action::ContinueOnMeteredBilling)
            .expect("permission actions serialize as strings");
        format!("'{trigger}', '{billing}'")
    });
    format!(
        "(COALESCE({alias}.payload->'permission_request'->>'action', '') IN ({}) \
          AND COALESCE({alias}.payload->>'channel', '') = '{}')",
        *ACTIONS,
        EventChannel::CODING_AGENT.as_str()
    )
}

pub fn overtaken_trigger_start_sql(alias: &str) -> String {
    format!(
        "({card} AND EXISTS (SELECT 1 FROM events later
            WHERE later.aggregate_id = {alias}.aggregate_id
              AND later.sequence > COALESCE((
                  SELECT min(queued.sequence) FROM events queued
                   WHERE queued.aggregate_id = {alias}.aggregate_id
                     AND queued.event_type = 'UserQuestionQueued'
                     AND queued.payload->>'tool_use_id' = {alias}.payload->>'tool_use_id'
              ), {alias}.sequence)
              AND later.event_type IN ({settled})))",
        card = coding_trigger_start_card_sql(alias),
        settled = trigger_start_settled_event_types_sql(),
    )
}

pub async fn trigger_start_overtaken(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
    tool_use_id: &str,
) -> Result<bool, sqlx::Error> {
    static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "SELECT EXISTS (SELECT 1 FROM events q
              WHERE q.aggregate_id = $1 AND q.event_type IN ({CARD_EVENT_TYPES_SQL})
                AND q.payload->>'tool_use_id' = $2 AND {overtaken})",
            overtaken = overtaken_trigger_start_sql("q")
        )
    });
    sqlx::query_scalar(&SQL)
        .bind(thread_id.to_string())
        .bind(tool_use_id)
        .fetch_one(conn)
        .await
}

pub fn unanswered_question_exists_sql(id_expr: &str) -> String {
    format!(
        "EXISTS ( SELECT 1 FROM events uqa WHERE {} )",
        unanswered_question_predicate_sql(id_expr),
    )
}

pub const PERMISSION_PROMPT_EVENT_TYPES: [(&str, &str); 3] = [
    LegacyLane::CodingAgent.event_types(),
    LegacyLane::Command.event_types(),
    LegacyLane::Mcp.event_types(),
];

pub fn unresolved_permission_prompt_exists_sql(id_expr: &str) -> String {
    format!(
        "EXISTS ( SELECT 1 FROM events p WHERE p.aggregate_id = {id_expr} AND {} )",
        unresolved_permission_prompt_sql("p")
    )
}

pub fn unresolved_permission_prompt_sql(alias: &str) -> String {
    let arms = PERMISSION_PROMPT_EVENT_TYPES
        .map(|(request, resolved)| {
            format!(
                "({alias}.event_type = '{request}' AND NOT EXISTS ( \
                   SELECT 1 FROM events r WHERE r.event_type = '{resolved}' \
                   AND r.payload->>'request_id' = {alias}.payload->>'request_id'))"
            )
        })
        .join(" OR ");
    format!("({arms})")
}

pub fn engine_raised_card_sql(alias: &str) -> String {
    format!(
        "({alias}.payload ? 'hook_input' OR ({alias}.payload ? 'permission_request' \
          AND NOT {alias}.payload->'permission_request' ? 'prepared'))"
    )
}

pub fn card_waits_for_turn_end_sql(alias: &str) -> String {
    format!(
        "({engine_raised} AND NOT {alias}.payload ? 'hook_input' AND COALESCE(({alias}.payload->'permission_request'->>'holds_a_turn')::boolean, \
          false) = false)",
        engine_raised = engine_raised_card_sql(alias),
    )
}

pub fn open_posted_card_sql(alias: &str, id_expr: &str) -> String {
    open_posted_card_before_sql(alias, id_expr, "")
}

pub fn open_posted_card_before_sql(alias: &str, id_expr: &str, before_expr: &str) -> String {
    let (posted, fence) = if before_expr.is_empty() {
        (String::new(), String::new())
    } else {
        (
            format!("AND {alias}.sequence < {before_expr}"),
            format!("AND later.sequence < {before_expr}"),
        )
    };
    let later = format!(
        "SELECT 1 FROM events later WHERE later.thread_id = {alias}.thread_id \
         AND later.sequence > {alias}.sequence {fence}"
    );
    format!(
        "({alias}.thread_id = ({id_expr})::uuid AND {alias}.event_type = 'UserQuestionAsked' {posted} \
          AND CASE WHEN {engine_raised} THEN NOT EXISTS ({later} \
            AND later.event_type = 'UserQuestionAnswered' \
            AND later.payload->>'tool_use_id' = {alias}.payload->>'tool_use_id') \
          ELSE NOT EXISTS ({later} AND {closes}) END)",
        engine_raised = engine_raised_card_sql(alias),
        closes = closes_question_sql(alias, "later"),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpenCardKind {
    AgentQuestion,
    HookInput,
    PreparedRequest,
    EngineRequest,
    PermissionPrompt {
        #[serde(rename = "prompt_type", deserialize_with = "deserialize_prompt_lane")]
        lane: LegacyLane,
    },
}

fn deserialize_prompt_lane<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<LegacyLane, D::Error> {
    let event_type = String::deserialize(de)?;
    LegacyLane::ALL
        .into_iter()
        .find(|lane| lane.requested_event() == event_type)
        .ok_or_else(|| serde::de::Error::custom("unknown permission prompt type"))
}

impl OpenCardKind {
    pub fn holds_typed_messages(self) -> bool {
        !matches!(self, Self::AgentQuestion | Self::HookInput)
    }

    pub fn asked_by_the_agent(self) -> bool {
        matches!(self, Self::AgentQuestion | Self::PreparedRequest)
    }
}

pub const OPEN_QUESTION_TOOL_REFUSAL: &str = "Your question is still open, so this call did \
     not run. The answer comes back as the result of your question tool. Make this call again \
     after that.";

pub async fn agent_question_open(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    Ok(open_cards(pool, thread_id)
        .await?
        .iter()
        .any(|card| card.kind.asked_by_the_agent()))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OpenCard {
    pub id: String,
    pub sequence: i64,
    #[serde(flatten)]
    pub kind: OpenCardKind,
    pub payload: serde_json::Value,
}

pub const OPEN_CARDS_SQL: &str = "SELECT open_cards FROM thread_summaries WHERE thread_id = $1";

/// Read the current cards in posting order from one summary row.
pub async fn open_cards<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    thread_id: Uuid,
) -> Result<Vec<OpenCard>, sqlx::Error> {
    Ok(sqlx::query_scalar::<_, Json<Vec<OpenCard>>>(OPEN_CARDS_SQL)
        .bind(thread_id)
        .fetch_optional(executor)
        .await?
        .map_or_else(Vec::new, |Json(cards)| cards))
}

/// An open card that shows a judge-failure notice, for the judge-failing notification's tap.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, sqlx::FromRow)]
pub struct WaitingJudgeGate {
    pub thread_id: Uuid,
    pub event_id: Uuid,
}

/// INVARIANT: The oldest card still waiting with a judge-failure notice. It is read at
/// tap time from the open-cards projection, so a tap never lands on a resolved card.
pub async fn oldest_waiting_judge_gate(
    pool: &sqlx::PgPool,
) -> Result<Option<WaitingJudgeGate>, sqlx::Error> {
    sqlx::query_as(
        "SELECT ts.thread_id, e.id AS event_id \
         FROM thread_summaries ts \
         CROSS JOIN LATERAL jsonb_array_elements(ts.open_cards) card \
         JOIN events e ON e.sequence = (card->>'sequence')::bigint \
              AND e.aggregate_id = ts.thread_id::text \
         WHERE ts.open_cards <> '[]'::jsonb \
           AND (jsonb_typeof(e.payload->'judge_failure') = 'object' \
                OR jsonb_typeof(e.payload->'permission_request'->'judge_failure') = 'object') \
         ORDER BY e.sequence ASC \
         LIMIT 1",
    )
    .fetch_optional(pool)
    .await
}

pub async fn open_card(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
) -> Result<Option<OpenCard>, sqlx::Error> {
    Ok(open_cards(conn, thread_id).await?.into_iter().next())
}

pub async fn open_permission_card_exists(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    open_permission_card_before(conn, thread_id, None).await
}

/// Whether a permission card is open now and was posted before the fence.
pub async fn open_permission_card_before(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
    before: Option<i64>,
) -> Result<bool, sqlx::Error> {
    Ok(open_cards(conn, thread_id).await?.into_iter().any(|card| {
        card.kind.holds_typed_messages() && before.is_none_or(|fence| card.sequence < fence)
    }))
}

pub fn open_card_exists_sql(id_expr: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM thread_summaries cards WHERE cards.thread_id = ({id_expr})::uuid \
         AND cards.open_cards <> '[]'::jsonb)"
    )
}

/// INVARIANT: Whether `thread_id` has an *open card*, read on `conn`. Pass the append
/// transaction from the EventBus, so a batch sees its own earlier cards.
pub async fn open_card_exists(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(&format!("SELECT {}", open_card_exists_sql("$1")))
        .bind(thread_id)
        .fetch_one(conn)
        .await
}

pub async fn card_waits_behind_older(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
    tool_use_id: &str,
) -> Result<bool, sqlx::Error> {
    let cards = open_cards(conn, thread_id).await?;
    Ok(cards.iter().skip(1).any(|card| card.id == tool_use_id))
}

fn unanswered_question_predicate_sql(id_expr: &str) -> String {
    format!(
        "uqa.aggregate_id = {id} AND uqa.event_type = 'UserQuestionAsked' \
           AND NOT EXISTS ( \
               SELECT 1 FROM events later \
               WHERE later.aggregate_id = {id} AND later.sequence > uqa.sequence \
                 AND {closes} \
           )",
        id = id_expr,
        closes = closes_question_sql("uqa", "later"),
    )
}

pub fn closes_question_sql(question: &str, later: &str) -> String {
    format!(
        "({later}.event_type IN ({moved_on}) OR {own_result} \
          OR ({later}.event_type = 'UserQuestionAnswered' \
              AND {later}.payload->>'tool_use_id' = {question}.payload->>'tool_use_id'))",
        moved_on = turn_moved_on_event_types_sql(),
        own_result =
            crate::engine::thread_events::ThreadEvent::question_own_result_sql(question, later),
    )
}

const TURN_ENDED_EVENT_TYPES: &[&str] = &["ResponseGenerated", "SessionEnded"];

fn turn_moved_on_event_types() -> impl Iterator<Item = &'static str> {
    crate::engine::thread_events::ThreadEvent::QUESTION_OVERTAKEN_EVENT_TYPES
        .iter()
        .chain(TURN_ENDED_EVENT_TYPES.iter())
        .copied()
}

fn park_ending_event_types() -> impl Iterator<Item = &'static str> {
    turn_moved_on_event_types().chain(std::iter::once("UserQuestionAnswered"))
}

pub fn turn_moved_on_event_types_sql() -> &'static str {
    static SQL: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| quoted_list(turn_moved_on_event_types()));
    &SQL
}

fn quoted_list(types: impl Iterator<Item = &'static str>) -> String {
    types
        .map(|t| format!("'{t}'"))
        .collect::<Vec<_>>()
        .join(",")
}

pub const CARD_EVENT_TYPES_SQL: &str = "'UserQuestionAsked','UserQuestionQueued'";

pub fn waiting_queued_card_sql(alias: &str) -> String {
    format!(
        "({alias}.event_type = 'UserQuestionQueued' \
          AND NOT EXISTS (SELECT 1 FROM events settled \
            WHERE settled.aggregate_id = {alias}.aggregate_id \
              AND settled.event_type IN ('UserQuestionAsked', 'UserQuestionAnswered') \
              AND settled.payload->>'tool_use_id' = {alias}.payload->>'tool_use_id'))"
    )
}

/// INVARIANT: When the card was first asked. A queued card is stored again, with a
/// later time, once it is posted.
pub fn card_first_asked_sql(alias: &str) -> String {
    format!(
        "(SELECT min(first.created) FROM events first \
          WHERE first.aggregate_id = {alias}.aggregate_id \
            AND first.event_type IN ({CARD_EVENT_TYPES_SQL}) \
            AND first.payload->>'tool_use_id' = {alias}.payload->>'tool_use_id')"
    )
}

/// Include overtaken cards: their tool callers can still be waiting for an answer.
/// Retire queued cards first so closing a posted card cannot release them.
pub async fn retirable_agent_cards(
    conn: &mut sqlx::PgConnection,
    thread_id: Uuid,
) -> Result<Vec<(String, Option<String>)>, sqlx::Error> {
    static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "SELECT tool_use_id, channel FROM ( \
               SELECT DISTINCT ON (q.payload->>'tool_use_id') \
                 q.payload->>'tool_use_id' AS tool_use_id, q.payload->>'channel' AS channel, \
                 q.event_type = 'UserQuestionAsked' AS posted, q.sequence \
               FROM events q WHERE q.aggregate_id = $1 AND q.event_type IN ({CARD_EVENT_TYPES_SQL}) \
                 AND NOT {engine_raised} AND NULLIF(q.payload->>'tool_use_id', '') IS NOT NULL \
                 AND ({queued} OR (q.event_type = 'UserQuestionAsked' AND NOT EXISTS ( \
                   SELECT 1 FROM events a WHERE a.aggregate_id = q.aggregate_id \
                     AND a.event_type = 'UserQuestionAnswered' \
                     AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id'))) \
               ORDER BY q.payload->>'tool_use_id', q.sequence DESC \
             ) pending ORDER BY posted, sequence",
            engine_raised = engine_raised_card_sql("q"),
            queued = waiting_queued_card_sql("q"),
        )
    });
    sqlx::query_as(&SQL)
        .bind(thread_id.to_string())
        .fetch_all(conn)
        .await
}

/// INVARIANT: Whether an event of this type ends the thread's question park whatever
/// question is open. A `CodingAgentToolResult` is absent: it ends the park only
/// when it pairs with the question's own `tool_use_id`. For a consumer that
/// follows events one by one.
pub fn ends_question_park(event_type: &str) -> bool {
    park_ending_event_types().any(|t| t == event_type)
}

/// INVARIANT: True when the thread's most recent `UserQuestionAsked` has no later answer,
/// terminal, or agent progression: it is parked waiting for the user, and the
/// card on screen is still live. Such a thread is a stable, resumable
/// checkpoint, so recovery must preserve it across a restart with no abort and
/// no idle. Answering resumes it through the no-live-subprocess
/// `ContinuationRequested` path. A pending question survives a user switch and a
/// crash alike.
///
/// Shared predicate for BOTH sides of that invariant. The teardown emit consults
/// it to skip the boundary `ResponseAborted`, because a question-parked session
/// is still MID-TURN and the `is_in_flight()` filter cannot exclude it. This
/// recovery pass consults it to skip the abort and idle pair. One definition
/// keeps "no boundary lands at teardown" and "recovery preserves" from drifting
/// apart: a `ResponseAborted` is park-ending, so a teardown that emitted one
/// would defeat the guard on the very next boot.
pub async fn thread_has_unanswered_question(pool: &sqlx::PgPool, thread_id: Uuid) -> bool {
    thread_parked_on_question(pool, thread_id)
        .await
        .unwrap_or_else(|e| {
            crate::warn_legacy!(
                "[Recovery] Could not read whether thread {} is parked on a question: {}",
                thread_id,
                e
            );
            false
        })
}

/// INVARIANT: [`thread_has_unanswered_question`] for a caller that must not read a failed
/// lookup as "not parked". Apply Now refuses on an `Err`, because applying over
/// a live question card is the direction that loses the user's answer.
pub async fn thread_parked_on_question(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let sql = format!("SELECT {}", unanswered_question_exists_sql("$1"));
    sqlx::query_scalar::<_, bool>(&sql)
        .bind(thread_id.to_string())
        .fetch_one(pool)
        .await
}

/// INVARIANT: True when an engine teardown must leave this thread exactly as it is because
/// its session is parked on an unanswered `AskUserQuestion`. Thin wrapper over
/// [`thread_has_unanswered_question`], so the two teardown sites cannot diverge
/// and the skip is always logged. Callers still cancel the agent runtime, so no
/// subprocess outlives the engine.
///
/// The card must stay answerable across the restart, which needs the
/// `UserQuestionAsked` to still be the thread's newest event at the next boot.
/// Two teardown sites would break that, and both consult this:
///
/// * `shutdown_agent_sessions` sends the graceful interrupt, which cancels the
///   question and records a rejection the user never made.
/// * the stop and chat-cancel arms of `run_session` emit a terminal and flush
///   buffered agent text.
///
/// Gated on `is_shutdown`, so a user Stop, Apply, Discard or Archive outside a
/// teardown is untouched: each deliberately ends the turn and cancel-stamps the
/// card itself. The gate is a *window*, not an actor test, so a raw Stop inside
/// the teardown window is swallowed too.
pub async fn preserve_question_park_at_shutdown(
    pool: &sqlx::PgPool,
    site: &'static str,
    thread_id: Uuid,
    is_shutdown: bool,
) -> bool {
    if !is_shutdown || !thread_has_unanswered_question(pool, thread_id).await {
        return false;
    }
    crate::warn_legacy!(
        "[Shutdown] {}: preserving session {}, parked on an unanswered question \
         (no interrupt, no terminal, no text flush)",
        site,
        thread_id
    );
    true
}
