#![cfg(any(test, feature = "test-support"))]

use sqlx::PgPool;
use uuid::Uuid;

use crate::engine::context_ceiling::{CeilingSource, ContextCeiling};
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{EventMeta, ThreadEvent};
use crate::test_support::seed_coding_thread;

pub async fn set(bus: &EventBus, thread_id: Uuid, ceiling: ContextCeiling) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ContextCeilingSet {
            ceiling,
            source: CeilingSource::Thread,
        },
        meta: EventMeta::NONE,
    })
    .await
    .expect("emit");
}

pub async fn insert(pool: &PgPool, thread_id: Uuid, event_type: &str, payload: serde_json::Value) {
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES (gen_random_uuid(), $1, $2, $3, 'thread', $3::text)",
    )
    .bind(event_type)
    .bind(payload)
    .bind(thread_id)
    .execute(pool)
    .await
    .expect("insert");
}

pub async fn turn_at(pool: &PgPool, thread_id: Uuid, tokens: u64, idle_reason: Option<&str>) {
    insert(
        pool,
        thread_id,
        "ContextCaptured",
        serde_json::json!({
            "usage": {"input_tokens": tokens},
            "context_window": 1_000_000,
        }),
    )
    .await;
    let idle = match idle_reason {
        Some(reason) => serde_json::json!({ "reason": reason }),
        None => serde_json::json!({}),
    };
    insert(pool, thread_id, "CodingAgentIdled", idle).await;
}

pub async fn past_the_ceiling(pool: &PgPool, bus: &EventBus) -> Uuid {
    let thread = seed_coding_thread(bus, None).await;
    turn_at(pool, thread, 400_000, None).await;
    turn_at(pool, thread, 400_000, None).await;
    insert(
        pool,
        thread,
        "ContextCeilingReached",
        serde_json::json!({
            "context_tokens": 400_000, "ceiling": 300_000, "window": 1_000_000,
        }),
    )
    .await;
    thread
}
