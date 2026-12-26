use super::*;
use crate::engine::aux_purpose::seed_not_served;
use crate::llm::model_registry::ProviderKind;
use crate::llm::not_served::NotServedLedger;
use crate::test_support::{setup_test_db, teardown_test_db, MockEventEmitter};

const HAIKU: &str = "claude-haiku-4-5";

fn recorder(pool: &PgPool, source: ModelSource) -> NotServedRecorder {
    recorder_for(pool, source, ContextPurpose::Title)
}

fn recorder_for(pool: &PgPool, source: ModelSource, purpose: ContextPurpose) -> NotServedRecorder {
    let bus = MockEventEmitter::with_pool(pool.clone());
    NotServedRecorder {
        bus: Arc::new(bus),
        pool: pool.clone(),
        registry: crate::llm::model_registry::empty(),
        reach: Reach::configured(&[ProviderKind::Vertex]),
        purpose,
        source,
    }
}

async fn count(pool: &PgPool, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = $1")
        .bind(event_type)
        .fetch_one(pool)
        .await
        .expect("count events")
}

fn refusal() -> ModelNotServed {
    ModelNotServed::new("Vertex has no `claude-haiku-4-5` in region `eu`")
}

#[tokio::test]
async fn a_failed_stored_pick_is_announced_and_notified_once() {
    let (pool, db_name) = setup_test_db().await;
    let report = recorder(&pool, ModelSource::Preference);
    report.not_served(HAIKU, &refusal(), None).await;
    report.not_served(HAIKU, &refusal(), None).await;
    assert_eq!(count(&pool, NOT_SERVED_EVENT).await, 1);
    assert_eq!(count(&pool, "NotificationCreated").await, 1);
    let payload: serde_json::Value =
        sqlx::query_scalar("SELECT payload->'data' FROM events WHERE event_type = $1")
            .bind(NOT_SERVED_EVENT)
            .fetch_one(&pool)
            .await
            .expect("the event");
    assert_eq!(payload["provider"], "vertex");
    assert_eq!(payload["model"], HAIKU);
    assert_eq!(payload["purpose"], "title");
    assert!(payload.get("moved_to").is_none());
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_default_that_moved_on_is_recorded_without_a_notification() {
    let (pool, db_name) = setup_test_db().await;
    let report = recorder(&pool, ModelSource::Default);
    report
        .not_served(HAIKU, &refusal(), Some("gemini-3-flash-preview"))
        .await;
    assert_eq!(count(&pool, NOT_SERVED_EVENT).await, 1);
    assert_eq!(count(&pool, "NotificationCreated").await, 0);
    let ledger = NotServedLedger::default();
    seed_not_served(&pool, &ledger).await;
    assert_eq!(
        ledger.snapshot(),
        vec![(ProviderKind::Vertex, HAIKU.to_string())]
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_redirected_refusal_names_the_model_the_router_sent() {
    let (pool, db_name) = setup_test_db().await;
    let sent = "claude-haiku-5-5";
    let stamped = ModelNotServed::new("Vertex has no `claude-haiku-5-5`")
        .refused_by(ProviderKind::Anthropic, sent);
    recorder(&pool, ModelSource::Preference)
        .not_served(HAIKU, &stamped, None)
        .await;
    let payload: serde_json::Value =
        sqlx::query_scalar("SELECT payload->'data' FROM events WHERE event_type = $1")
            .bind(NOT_SERVED_EVENT)
            .fetch_one(&pool)
            .await
            .expect("the event");
    assert_eq!(payload["model"], sent);
    assert_eq!(payload["provider"], "anthropic");
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_failed_pick_notifies_after_a_default_moved_past_the_same_model() {
    let (pool, db_name) = setup_test_db().await;
    recorder(&pool, ModelSource::Default)
        .not_served(HAIKU, &refusal(), Some("gemini-3-flash-preview"))
        .await;
    recorder(&pool, ModelSource::Preference)
        .not_served(HAIKU, &refusal(), None)
        .await;
    assert_eq!(count(&pool, NOT_SERVED_EVENT).await, 2);
    assert_eq!(count(&pool, "NotificationCreated").await, 1);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_refused_judge_pick_is_recorded_but_left_to_the_judge_notice() {
    let (pool, db_name) = setup_test_db().await;
    recorder_for(&pool, ModelSource::Preference, ContextPurpose::CommandJudge)
        .not_served(HAIKU, &refusal(), None)
        .await;
    assert_eq!(count(&pool, NOT_SERVED_EVENT).await, 1);
    assert_eq!(count(&pool, "NotificationCreated").await, 0);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn concurrent_failures_record_once() {
    let (pool, db_name) = setup_test_db().await;
    let (a, b) = (
        recorder(&pool, ModelSource::Preference),
        recorder(&pool, ModelSource::Preference),
    );
    let refusal = refusal();
    tokio::join!(
        a.not_served(HAIKU, &refusal, None),
        b.not_served(HAIKU, &refusal, None)
    );
    assert_eq!(count(&pool, NOT_SERVED_EVENT).await, 1);
    assert_eq!(count(&pool, "NotificationCreated").await, 1);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn the_query_reads_the_variant_it_emits() {
    let event = SystemEvent::ModelNotServedObserved {
        model: HAIKU.to_string(),
        provider: ProviderKind::Vertex,
        purpose: ContextPurpose::CommandJudge,
        message: String::new(),
        moved_to: None,
    };
    assert_eq!(event.event_type(), NOT_SERVED_EVENT);
    assert!(event.is_persisted());
    let payload = event.to_payload();
    assert_eq!(payload["data"]["provider"], ProviderKind::Vertex.as_str());
    assert!(matches!(
        SystemEvent::from_stored(payload),
        Ok(SystemEvent::ModelNotServedObserved {
            provider: ProviderKind::Vertex,
            ..
        })
    ));
}

#[test]
fn a_task_reads_as_prose() {
    assert_eq!(task_name(ContextPurpose::CommandJudge), "command judge");
    assert_eq!(task_name(ContextPurpose::Title), "title");
}
