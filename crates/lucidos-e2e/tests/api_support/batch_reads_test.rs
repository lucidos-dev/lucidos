use crate::support::{base_url, db_url, http_client, seed_chat_thread_summary, user_client};
use reqwest::{Response, StatusCode};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

async fn get(path: &str, params: &[(&str, &str)]) -> Response {
    http_client()
        .get(format!("{}/api/v1/{path}", base_url()))
        .query(params)
        .send()
        .await
        .expect("batch read request")
}

async fn body(path: &str, params: &[(&str, &str)]) -> Value {
    get(path, params)
        .await
        .error_for_status()
        .unwrap_or_else(|err| panic!("{path}: {err}"))
        .json()
        .await
        .expect("batch read JSON")
}

async fn seed_event(pool: &PgPool, thread: Uuid, kind: &str, payload: Value) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO events (id, event_type, payload, created, aggregate_id, aggregate, thread_id) \
         VALUES ($1, $2, $3, NOW(), $4::uuid::text, 'thread', $4) RETURNING id",
    )
    .bind(Uuid::new_v4())
    .bind(kind)
    .bind(payload)
    .bind(thread)
    .fetch_one(pool)
    .await
    .expect("seed event")
}

#[tokio::test]
async fn events_select_both_batches_and_keep_visibility_rules() {
    let pool = PgPool::connect(&db_url()).await.unwrap();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let other = Uuid::new_v4();
    let secret = format!("example-secret-{}", Uuid::new_v4());
    user_client()
        .await
        .post(format!("{}/api/v1/credentials", base_url()))
        .json(&json!({
            "service_name": format!("example-batch-{first}"),
            "base_url": "https://example.com",
            "auth_type": "api_key",
            "auth_value": secret,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .expect("create fixture credential");

    let first_event = seed_event(&pool, first, "BatchReadFirst", json!({"value": secret})).await;
    let second_event = seed_event(&pool, second, "BatchReadSecond", json!({})).await;
    seed_event(&pool, other, "BatchReadFirst", json!({})).await;
    seed_event(&pool, first, "BatchReadExcluded", json!({})).await;
    seed_event(&pool, first, "SideQuestionAsked", json!({})).await;

    let ids = format!("{first},{second}");
    let params = [
        ("thread_ids", ids.as_str()),
        (
            "event_types",
            "BatchReadFirst,BatchReadSecond,SideQuestionAsked",
        ),
    ];
    let rows = body("events/query", &params).await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row["id"] == json!(second_event)));
    let masked = rows
        .iter()
        .find(|row| row["id"] == json!(first_event))
        .unwrap();
    assert_eq!(masked["payload"]["value"], "[REDACTED]");
    assert_eq!(
        body(
            "events/query",
            &[
                ("thread_id", &first.to_string()),
                ("type", "BatchReadFirst")
            ]
        )
        .await,
        json!([masked]),
    );
}

#[tokio::test]
async fn liveness_map_matches_single_reads_and_omits_unknown_threads() {
    let pool = PgPool::connect(&db_url()).await.unwrap();
    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    for id in ids {
        seed_chat_thread_summary(&pool, id, "idle").await;
    }

    let csv = format!("{},{},{}", ids[0], ids[1], Uuid::new_v4());
    let batch = body("threads/liveness", &[("ids", &csv)]).await;
    let batch = batch.as_object().unwrap();
    assert_eq!(batch.len(), 2);
    for id in ids {
        let single = body(&format!("threads/{id}/liveness"), &[]).await;
        let mut single = single.as_object().unwrap().clone();
        let mut batched = batch[&id.to_string()].as_object().unwrap().clone();
        // Each read stamps its own clock. The fixtures have no clock-relative facts.
        assert!(single.remove("as_of").unwrap().is_string());
        assert!(batched.remove("as_of").unwrap().is_string());
        assert_eq!(batched, single);
    }
}

#[tokio::test]
async fn list_and_count_share_the_parent_batch_filter() {
    let pool = PgPool::connect(&db_url()).await.unwrap();
    let parents = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let children = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    for (parent, child) in parents.into_iter().zip(children) {
        seed_chat_thread_summary(&pool, parent, "idle").await;
        seed_chat_thread_summary(&pool, child, "idle").await;
        sqlx::query("UPDATE thread_summaries SET parent_thread_id = $1 WHERE thread_id = $2")
            .bind(parent)
            .bind(child)
            .execute(&pool)
            .await
            .expect("link child");
    }

    let parents_csv = format!("{},{}", parents[0], parents[1]);
    let params = [("parents", parents_csv.as_str())];
    let rows = body("threads/list", &params).await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (parent, child) in parents.into_iter().zip(children).take(2) {
        assert!(rows.iter().any(|row| {
            row["thread_id"] == json!(child) && row["parent_thread_id"] == json!(parent)
        }));
    }
    assert_eq!(body("threads/count", &params).await, json!({"count": 2}));
    assert_eq!(
        body("threads/count", &[("parent", &parents[0].to_string())]).await,
        json!({"count": 1})
    );
}

#[tokio::test]
async fn batches_enforce_limits_and_reject_conflicting_filters() {
    let id = Uuid::new_v4().to_string();
    for (path, key, item, malformed) in [
        (
            "events/query",
            "event_types",
            "BatchReadFirst",
            "BatchReadFirst,,BatchReadSecond",
        ),
        ("events/query", "thread_ids", id.as_str(), "bogus"),
        ("threads/liveness", "ids", id.as_str(), "bogus"),
        ("threads/list", "parents", id.as_str(), "bogus"),
        ("threads/count", "parents", id.as_str(), "bogus"),
    ] {
        let max = [item; 100].join(",");
        assert_eq!(
            get(path, &[(key, &max)]).await.status(),
            StatusCode::OK,
            "{path} {key}"
        );
        let too_many = [item; 101].join(",");
        for value in ["", malformed, too_many.as_str()] {
            assert_eq!(
                get(path, &[(key, value)]).await.status(),
                StatusCode::BAD_REQUEST,
                "{path} {key}={value}"
            );
        }
    }

    for (path, single, batch, value) in [
        ("events/query", "type", "event_types", "BatchReadFirst"),
        (
            "events/query",
            "event_type",
            "event_types",
            "BatchReadFirst",
        ),
        ("events/query", "thread_id", "thread_ids", id.as_str()),
        ("threads/list", "parent", "parents", id.as_str()),
        ("threads/count", "parent", "parents", id.as_str()),
    ] {
        assert_eq!(
            get(path, &[(single, value), (batch, value)]).await.status(),
            StatusCode::BAD_REQUEST,
            "{path} {single}+{batch}"
        );
    }
    assert_eq!(
        get("threads/liveness", &[]).await.status(),
        StatusCode::BAD_REQUEST
    );
}
