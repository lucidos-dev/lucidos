use crate::support::{
    base_url, db_url, poll_thread_summary_by_marker, poll_threads_until_archive, unique_marker,
    user_client, with_pool_room,
};

#[tokio::test]
async fn threads_list_returns_expected_shape() {
    let client = user_client().await;
    let url = format!("{}/api/v1/threads", base_url());

    let resp = client
        .get(&url)
        .send()
        .await
        .expect("Threads request failed");
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.expect("Invalid JSON");

    assert!(body["saved"].is_array(), "saved should be array");
    assert!(body["archive"].is_array(), "archive should be array");
    assert!(body["active"].is_array(), "active should be array");
    assert!(
        body["active_threads"].is_array(),
        "active_threads should be array"
    );
    assert!(
        body["archive_count"].is_u64(),
        "archive_count should be a non-negative integer"
    );
}

#[tokio::test]
async fn thread_appears_after_sending_message() {
    let client = user_client().await;
    let marker = unique_marker("api-threads-list");

    let chat_url = format!("{}/api/v1/chat/stream", base_url());
    let chat_body = serde_json::json!({
        "message": format!("Say exactly: \"listed {marker}\""),
        "mode": "human",
    });
    client
        .post(&chat_url)
        .json(&chat_body)
        .send()
        .await
        .expect("Chat request failed");

    let body = poll_threads_until_archive(&client, 30).await;
    let archive = body["archive"].as_array().unwrap();

    let thread = &archive[0];
    assert!(
        thread["thread_id"].is_string(),
        "thread_id should be string"
    );
    assert!(thread["title"].is_string(), "title should be string");
    assert!(
        thread["last_activity"].is_string(),
        "last_activity should be string"
    );
}

#[tokio::test]
async fn thread_messages_endpoint_returns_events() {
    let client = user_client().await;
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");
    let marker = unique_marker("api-thread-msgs");

    let chat_url = format!("{}/api/v1/chat/stream", base_url());
    let chat_body = serde_json::json!({
        "message": format!("Say exactly: \"messages {marker}\""),
        "mode": "human",
    });
    client
        .post(&chat_url)
        .json(&chat_body)
        .send()
        .await
        .expect("Chat request failed");

    let thread_id = poll_thread_summary_by_marker(&pool, &marker, 30)
        .await
        .thread_id
        .to_string();

    let messages_url = format!("{}/api/v1/threads/{}/messages", base_url(), thread_id);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let resp = client
            .get(&messages_url)
            .send()
            .await
            .expect("Messages request failed");
        assert_eq!(resp.status(), 200);

        let body: serde_json::Value = resp.json().await.expect("Invalid JSON");
        assert!(body["messages"].is_array(), "messages should be an array");
        let msgs = body["messages"].as_array().unwrap();
        if !msgs.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Thread should have at least one message within 10s"
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

#[tokio::test]
async fn disk_usage_worktrees_returns_inventory_shape() {
    let client = user_client().await;
    let url = format!("{}/api/v1/disk-usage/worktrees", base_url());

    let resp = client
        .get(&url)
        .send()
        .await
        .expect("Disk usage request failed");
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.expect("Invalid JSON");
    let arr = body["worktrees"]
        .as_array()
        .expect("worktrees should be an array");
    for row in arr {
        assert!(row["thread_id"].is_string(), "thread_id is string");
        assert!(row["worktree_path"].is_string(), "worktree_path is string");
        assert!(row["size_bytes"].is_u64(), "size_bytes is integer");
        assert!(row["is_dirty"].is_boolean(), "is_dirty is boolean");
        assert!(row["is_saved"].is_boolean(), "is_saved is boolean");
        assert!(row["artifact_bytes"].is_u64(), "artifact_bytes is integer");
        assert!(row["is_active"].is_boolean(), "is_active is boolean");
        assert!(row["is_finished"].is_boolean(), "is_finished is boolean");
    }
}

#[tokio::test]
async fn disk_usage_summary_says_whether_a_cleanup_is_running() {
    let client = user_client().await;
    let url = format!("{}/api/v1/disk-usage/summary", base_url());
    let resp = client
        .get(&url)
        .send()
        .await
        .expect("Disk usage summary request failed");
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.expect("Invalid JSON");
    assert!(
        body["recommended_cleanup_running"].is_boolean(),
        "recommended_cleanup_running is boolean: {body}"
    );
    assert!(
        body["workspace_data_bytes"].is_u64(),
        "workspace_data_bytes is integer"
    );
}

#[tokio::test]
async fn disk_usage_cleanup_refuses_an_unknown_action() {
    let client = user_client().await;
    let url = format!("{}/api/v1/disk-usage/cleanup", base_url());
    let resp = client
        .post(&url)
        .json(&serde_json::json!({ "action": "everything" }))
        .send()
        .await
        .expect("Disk usage cleanup request failed");
    assert_eq!(resp.status(), 422);
}

#[tokio::test]
async fn thread_save_and_unsave() {
    let client = user_client().await;
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");
    let marker = unique_marker("api-save");

    let chat_url = format!("{}/api/v1/chat/stream", base_url());
    let chat_body = serde_json::json!({
        "message": format!("Say exactly: \"save-api {marker}\""),
        "mode": "human",
    });
    client
        .post(&chat_url)
        .json(&chat_body)
        .send()
        .await
        .expect("Chat request failed");

    let thread_id = poll_thread_summary_by_marker(&pool, &marker, 30)
        .await
        .thread_id
        .to_string();

    let save_url = format!("{}/api/v1/threads/save", base_url());
    let save_body = serde_json::json!({ "thread_id": thread_id });
    let save_resp = client
        .post(&save_url)
        .json(&save_body)
        .send()
        .await
        .expect("Save request failed");
    assert_eq!(save_resp.status(), 200);

    let save_again = client
        .post(&save_url)
        .json(&save_body)
        .send()
        .await
        .expect("Duplicate save request failed");
    assert_eq!(
        save_again.status(),
        200,
        "Saving an already-saved thread must be an idempotent 200, not 409"
    );

    let threads_url = format!("{}/api/v1/threads", base_url());
    let threads2: serde_json::Value = client
        .get(&threads_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let saved = threads2["saved"].as_array().unwrap();
    assert!(
        saved
            .iter()
            .any(|t| t["thread_id"].as_str() == Some(thread_id.as_str())),
        "Thread should appear in saved list"
    );

    let unsave_url = format!("{}/api/v1/threads/unsave", base_url());
    let unsave_body = serde_json::json!({ "thread_id": thread_id });
    let unsave_resp = client
        .post(&unsave_url)
        .json(&unsave_body)
        .send()
        .await
        .expect("Unsave request failed");
    assert_eq!(unsave_resp.status(), 200);

    let unsave_again = client
        .post(&unsave_url)
        .json(&unsave_body)
        .send()
        .await
        .expect("Duplicate unsave request failed");
    assert_eq!(
        unsave_again.status(),
        200,
        "Unsaving an already-unsaved thread must be an idempotent 200, not 409"
    );
}

#[tokio::test]
async fn test_pin_into_a_custom_folder() {
    let client = user_client().await;
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");
    let marker = unique_marker("api-folder");
    let chat = client.clone();
    let thread_id = with_pool_room(&client, async move {
        let resp = chat
            .post(format!("{}/api/v1/chat/stream", base_url()))
            .json(&serde_json::json!({
                "message": format!("Say exactly: \"folder-api {marker}\""),
                "mode": "human",
            }))
            .send()
            .await
            .expect("Chat request failed");
        assert_eq!(resp.status(), 200);
        poll_thread_summary_by_marker(&pool, &marker, 30)
            .await
            .thread_id
            .to_string()
    })
    .await;

    let prefs_url = format!("{}/api/v1/preferences?key=thread_folders", base_url());
    let put = client
        .put(&prefs_url)
        .json(&serde_json::json!({ "value": r#"[{"id":"w48","name":"W48"}]"# }))
        .send()
        .await
        .expect("preference write failed");
    assert_eq!(put.status(), 200);

    let post = |path: &'static str, body: serde_json::Value| {
        let client = client.clone();
        async move {
            client
                .post(format!("{}/api/v1/threads/{path}", base_url()))
                .json(&body)
                .send()
                .await
                .expect("request failed")
                .status()
        }
    };
    let folder_of = || {
        let client = client.clone();
        let thread_id = thread_id.clone();
        async move {
            let threads: serde_json::Value = client
                .get(format!("{}/api/v1/threads", base_url()))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            threads["saved"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["thread_id"].as_str() == Some(&thread_id))
                .map(|t| t["pin_folder"].clone())
        }
    };

    assert_eq!(
        post(
            "move-to-folder",
            serde_json::json!({ "thread_id": thread_id, "folder": "w48" })
        )
        .await,
        409,
        "an unpinned thread cannot sit in a folder"
    );
    assert_eq!(
        post(
            "save",
            serde_json::json!({ "thread_id": thread_id, "folder": "nope" })
        )
        .await,
        400,
        "an unknown folder is refused"
    );
    assert_eq!(
        post(
            "save",
            serde_json::json!({ "thread_id": thread_id, "folder": "w48" })
        )
        .await,
        200
    );
    assert_eq!(folder_of().await, Some(serde_json::json!("w48")));

    assert_eq!(
        post(
            "move-to-folder",
            serde_json::json!({ "thread_id": thread_id, "folder": null })
        )
        .await,
        200
    );
    assert_eq!(folder_of().await, Some(serde_json::Value::Null));

    post(
        "move-to-folder",
        serde_json::json!({ "thread_id": thread_id, "folder": "w48" }),
    )
    .await;
    assert_eq!(
        post("unsave", serde_json::json!({ "thread_id": thread_id })).await,
        200
    );
    assert_eq!(folder_of().await, None, "an unpinned thread leaves Pinned");
    assert_eq!(
        post("save", serde_json::json!({ "thread_id": thread_id })).await,
        200
    );
    assert_eq!(
        folder_of().await,
        Some(serde_json::Value::Null),
        "a pin after an unpin starts in plain Pinned"
    );

    client.delete(&prefs_url).send().await.ok();
}

#[tokio::test]
async fn a_device_cannot_take_or_ack_a_threads_child_reports() {
    let client = user_client().await;
    let thread_id = uuid::Uuid::new_v4();
    for action in ["take", "ack"] {
        let url = format!(
            "{}/api/v1/threads/{thread_id}/child-reports/{action}",
            base_url()
        );
        let resp = client
            .post(&url)
            .json(&serde_json::json!({"card_ids": [uuid::Uuid::new_v4().to_string()]}))
            .send()
            .await
            .expect("child report request failed");
        assert_eq!(resp.status(), 403, "{action}");
        let body = resp.text().await.unwrap_or_default();
        assert!(
            body.contains("lucidos"),
            "the refusal says what to use: {body}"
        );
    }
}
