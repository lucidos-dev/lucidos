use super::*;
use crate::llm::model_registry::ProviderKind;
use crate::test_support::{setup_test_db, teardown_test_db, MockEventEmitter};

const OLD_RETIRE_MODEL: &str = include_str!(
    "../../../../lucidos-store/migrations/20261020101217_retire_model_moves_trigger_model.sql"
);
const RETIRE_DEPRECATED_GEMINI: &str = include_str!(
    "../../../../lucidos-store/migrations/20261217084010_retire_deprecated_gemini_and_strip_copilot_routes.sql"
);
const RECORD_JUDGE_RETIREMENTS: &str = include_str!(
    "../../../../lucidos-store/migrations/20261218144023_record_command_judge_retirements.sql"
);

const RETIRED_TO_HYDROGEN: &str = "UPDATE models SET successor = NULL WHERE id IN \
    ('gemini-3.5-flash', 'gemini-3-flash-preview', 'gemini-3.1-flash-lite', 'gemini-3.8-flash')";

async fn set_judge(pool: &PgPool, model: &str) {
    crate::core::PreferenceStore::set_row_for_test(
        pool,
        crate::core::prefs::MODEL_COMMAND_JUDGE.key(),
        model,
    )
    .await
    .expect("set the judge");
}

async fn judge(pool: &PgPool) -> String {
    sqlx::query_scalar("SELECT value FROM preferences WHERE key = 'model_command_judge'")
        .fetch_one(pool)
        .await
        .expect("the judge")
}

async fn retirements(pool: &PgPool) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT payload->'data' FROM events WHERE event_type = 'CommandJudgeRetired' ORDER BY sequence",
    )
    .fetch_all(pool)
    .await
    .expect("retirements")
}

async fn notices(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT payload->'data'->>'title', payload->'data'->>'message' FROM events \
         WHERE event_type = 'NotificationCreated' ORDER BY sequence",
    )
    .fetch_all(pool)
    .await
    .expect("notifications")
}

async fn notify(pool: &PgPool) {
    let bus = MockEventEmitter::with_pool(pool.clone());
    notify_judge_retirements(
        pool,
        &crate::llm::model_registry::empty(),
        &Reach::configured(&[ProviderKind::Vertex]),
        &bus,
    )
    .await
    .expect("notify");
}

#[tokio::test]
async fn an_upgrade_through_the_old_function_records_one_successor_only_move() {
    let (pool, db_name) = setup_test_db().await;
    sqlx::raw_sql(OLD_RETIRE_MODEL)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(RETIRED_TO_HYDROGEN)
        .execute(&pool)
        .await
        .unwrap();
    set_judge(&pool, "gemini-3.8-flash").await;
    sqlx::raw_sql(RETIRE_DEPRECATED_GEMINI)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(judge(&pool).await, "gemini-4-hydrogen");

    sqlx::raw_sql(RECORD_JUDGE_RETIREMENTS)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(RECORD_JUDGE_RETIREMENTS)
        .execute(&pool)
        .await
        .unwrap();
    let recorded = retirements(&pool).await;
    assert_eq!(
        recorded,
        [serde_json::json!({"successor": "gemini-4-hydrogen"})]
    );

    notify(&pool).await;
    notify(&pool).await;
    let told = notices(&pool).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(
        told[0].0,
        "Command judge moved to gemini-4-hydrogen (Vertex)"
    );
    assert!(
        told[0].1.starts_with("Its previous model was retired"),
        "{}",
        told[0].1
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_new_function_names_the_retired_model() {
    let (pool, db_name) = setup_test_db().await;
    sqlx::raw_sql(RETIRED_TO_HYDROGEN)
        .execute(&pool)
        .await
        .unwrap();
    set_judge(&pool, "gemini-3.8-flash").await;
    sqlx::raw_sql(RETIRE_DEPRECATED_GEMINI)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(judge(&pool).await, "gemini-4-hydrogen");
    assert_eq!(
        retirements(&pool).await,
        [serde_json::json!({"retired": "gemini-3.8-flash", "successor": "gemini-4-hydrogen"})]
    );

    notify(&pool).await;
    let told = notices(&pool).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].1.starts_with("gemini-3.8-flash was retired"),
        "{}",
        told[0].1
    );
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_owner_pick_of_the_successor_records_no_move() {
    let (pool, db_name) = setup_test_db().await;
    sqlx::raw_sql(RETIRED_TO_HYDROGEN)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(RETIRE_DEPRECATED_GEMINI)
        .execute(&pool)
        .await
        .unwrap();
    set_judge(&pool, "gemini-4-hydrogen").await;
    sqlx::raw_sql(RECORD_JUDGE_RETIREMENTS)
        .execute(&pool)
        .await
        .unwrap();
    assert!(retirements(&pool).await.is_empty());
    notify(&pool).await;
    assert!(notices(&pool).await.is_empty());
    pool.close().await;
    teardown_test_db(&db_name).await;
}
