use sqlx::PgPool;
use uuid::Uuid;

use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::agent_thread_actor;
use crate::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent};
use crate::gateway_users::Reader;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub use crate::llm::tools::READ_ARG;

pub fn coding_agent_turn_openers() -> Vec<&'static str> {
    crate::engine::thread_events::CC_ORIGINATING_EVENT_TYPES
        .iter()
        .copied()
        .chain(["PromptInjected", "CodingAgentPromptSent"])
        .collect()
}

// INVARIANT: The prior turn can request a read after idle during worktree cleanup.
pub const CODING_AGENT_READ_DECIDED_SQL: &str = "EXISTS (SELECT 1 FROM events decision \
    WHERE decision.thread_id = $1::uuid \
      AND decision.event_type IN ('ThreadReadRequested', 'ThreadReadNotRequested') \
      AND decision.sequence > COALESCE(opener.sequence, turn_start.seq))";

pub async fn coding_agent_read_decided(
    pool: &PgPool,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "WITH turn_start AS ( \
           SELECT COALESCE(MAX(sequence), -1) AS seq FROM events \
            WHERE thread_id = $1 AND event_type = 'CodingAgentIdled'), \
         opener AS ( \
           SELECT MIN(sequence) AS sequence FROM events, turn_start \
            WHERE thread_id = $1 AND event_type = ANY($2) AND sequence > turn_start.seq) \
         SELECT {CODING_AGENT_READ_DECIDED_SQL} FROM turn_start, opener"
    ))
    .bind(thread_id)
    .bind(coding_agent_turn_openers())
    .fetch_one(pool)
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadDecision {
    Requested,
    NotRequested,
}

impl ReadDecision {
    pub fn from_read(read: bool) -> Self {
        if read {
            Self::Requested
        } else {
            Self::NotRequested
        }
    }

    pub fn from_tool_args(args: &serde_json::Value) -> Result<Self, String> {
        args[READ_ARG]
            .as_bool()
            .map(Self::from_read)
            .ok_or_else(|| {
                format!(
                    "Error: request_read needs `{READ_ARG}`: true when your reply is worth \
                 reading, false when it is not."
                )
            })
    }

    fn event(self, parent_carries: bool) -> ThreadEvent {
        match self {
            Self::Requested => ThreadEvent::ThreadReadRequested {
                parent_report: parent_carries,
            },
            Self::NotRequested => ThreadEvent::ThreadReadNotRequested {
                supersedes_request: parent_carries,
            },
        }
    }

    pub fn ack(self, integrated_parent_carries: bool) -> &'static str {
        match self {
            Self::Requested if integrated_parent_carries => {
                "Recorded. Your parent thread carries the read for this reply."
            }
            Self::Requested => {
                "Recorded. Once this turn ends, the thread is listed under \
                Review until the user has read your reply. A ready change or a \
                harden hold that lists it already takes its place."
            }
            Self::NotRequested => {
                "Recorded. The thread does not wait for the user to read \
                this reply."
            }
        }
    }
}

pub async fn record_agent_read_decision(
    bus: &EventBus,
    thread_id: Uuid,
    decision: ReadDecision,
    parent_carries: bool,
) -> Result<(), BoxError> {
    record_read_decision(
        bus,
        thread_id,
        decision,
        Some(agent_thread_actor(thread_id)),
        parent_carries,
    )
    .await
}

pub async fn record_read_decision(
    bus: &EventBus,
    thread_id: Uuid,
    decision: ReadDecision,
    actor: Option<MessageOrigin>,
    parent_carries: bool,
) -> Result<(), BoxError> {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: decision.event(parent_carries),
        meta: EventMeta::with_actor(actor),
    })
    .await?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReplySeen {
    Cleared,
    NothingPending,
    Stale,
    UnknownThread,
}

/// The request a client saw. A client too old to know the generation names it
/// by the summary version alone.
#[derive(Debug, Clone, Copy)]
pub struct ReplySighting {
    pub seen_version: i64,
    pub read_request_generation: Option<i64>,
}

pub async fn record_reply_seen(
    pool: &PgPool,
    bus: &EventBus,
    thread_id: Uuid,
    sighting: ReplySighting,
    actor: MessageOrigin,
    reader: &Reader,
) -> Result<ReplySeen, BoxError> {
    let pending: Option<bool> = sqlx::query_scalar(
        "SELECT read_requested AND NOT (reply_seen_devices && COALESCE($2::text[], '{}')) \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .bind(reader.devices())
    .fetch_optional(pool)
    .await?;
    match pending {
        None => Ok(ReplySeen::UnknownThread),
        Some(false) => Ok(ReplySeen::NothingPending),
        Some(true) => {
            let emitted = bus
                .emit(BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::ThreadReplySeen {
                        seen_version: sighting.seen_version,
                        read_request_generation: sighting.read_request_generation,
                        personal: matches!(reader, Reader::User { .. }),
                        reader_devices: reader
                            .devices()
                            .map(<[String]>::to_vec)
                            .unwrap_or_default(),
                    },
                    meta: EventMeta::with_actor(Some(actor)),
                })
                .await?;
            Ok(if emitted.is_some() {
                ReplySeen::Cleared
            } else {
                ReplySeen::Stale
            })
        }
    }
}
