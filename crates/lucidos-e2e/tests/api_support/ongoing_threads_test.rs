use crate::support::{base_url, db_url, user_client};
use serde_json::{json, Value};
use uuid::Uuid;

#[tokio::test]
async fn ongoing_threads_send_ancestors_and_facts_but_never_message_text() {
    let client = user_client().await;
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let root = Uuid::new_v4();
    let middle = Uuid::new_v4();
    let leaf = Uuid::new_v4();
    let quiet = Uuid::new_v4();
    for (id, parent, status, titled) in [
        (root, None, "idle", true),
        (middle, Some(root), "idle", false),
        (leaf, Some(middle), "running", true),
        (quiet, None, "idle", true),
    ] {
        sqlx::query("INSERT INTO thread_summaries (thread_id, parent_thread_id, title, first_message, status, state, archive_state) VALUES ($1, $2, $3, 'hidden first message', $4, 'active', 'inbox')")
            .bind(id).bind(parent).bind(titled.then_some("Row title")).bind(status).execute(&pool).await.unwrap();
    }
    sqlx::query("UPDATE thread_summaries SET compose_text = 'hidden compose text', read_requested = TRUE WHERE thread_id = $1")
        .bind(leaf).execute(&pool).await.unwrap();
    let response = client
        .get(format!("{}/api/v1/threads/ongoing", base_url()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        response.headers()[reqwest::header::CACHE_CONTROL],
        "private, no-store"
    );
    let response: Value = response.json().await.unwrap();
    for content in [
        "hidden first message",
        "hidden compose text",
        "compose_text",
        "first_message",
        "compose_images",
    ] {
        assert!(!response.to_string().contains(content), "{content}");
    }
    assert!(response.as_object().unwrap().contains_key("device_id"));
    let find = |id: Uuid| {
        response["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["thread_id"] == id.to_string())
    };
    assert!(find(quiet).is_none());
    assert_eq!(find(root).unwrap()["context"], true);
    assert_eq!(find(middle).unwrap()["context"], true);
    let leaf = find(leaf).unwrap();
    assert_eq!(leaf["context"], false);
    assert_eq!(leaf["title"], "Row title");
    assert_eq!(leaf["has_draft"], true);
    assert_eq!(leaf["unread_reply"], true);
    assert!(leaf["lane_place"].is_null());
}

#[tokio::test]
async fn guarded_discard_returns_conflict_for_stale_draft_and_accepts_the_current_copy() {
    let client = user_client().await;
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let id = Uuid::new_v4();
    let root = format!("{}/api/v1/threads", base_url());
    client
        .post(&root)
        .json(&json!({"id": id, "mode": "lucidos"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let put = |text| {
        client
            .put(format!("{root}/{id}/compose"))
            .json(&json!({"text": text}))
            .send()
    };
    let read = || async {
        let draft: Value = client
            .get(format!("{root}/drafts?thread_id={id}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        json!({"expected_revision": draft["snapshot"]["draft_revision"], "expected_epoch": draft["snapshot"]["compose_epoch"]})
    };
    let discard = |body: Value| {
        client
            .post(format!("{root}/{id}/discard-draft"))
            .json(&body)
            .send()
    };
    put("copied draft")
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let before_edit = read().await;
    put("a later edit")
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(discard(before_edit).await.unwrap().status(), 409);
    let response: Value = discard(read().await)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(response["summary_version"].is_i64());
    let (state, text): (String, String) =
        sqlx::query_as("SELECT state, compose_text FROM thread_summaries WHERE thread_id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((state.as_str(), text.as_str()), ("discarded", ""));
}
