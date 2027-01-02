use crate::support::{base_url, db_url, user_client};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use uuid::Uuid;

static REACTIONS_PREF_LOCK: Mutex<()> = Mutex::const_new(());

async fn set_reactions_enabled(client: &reqwest::Client, on: Option<bool>) {
    let url = format!("{}/api/v1/preferences?key=reactions_enabled", base_url());
    match on {
        Some(flag) => {
            client
                .put(&url)
                .json(&json!({ "value": if flag { "true" } else { "false" } }))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        None => {
            let _ = client.delete(&url).send().await;
        }
    }
}

#[tokio::test]
async fn reaction_endpoints_refuse_when_toggle_is_off() {
    let _guard = REACTIONS_PREF_LOCK.lock().await;
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let client = user_client().await;
    set_reactions_enabled(&client, Some(false)).await;
    let thread = super::read_request_test::finished_chat_thread(&pool, "api-reaction-off").await;
    let turn: Uuid = sqlx::query_scalar("SELECT id FROM events WHERE thread_id=$1 AND event_type='MessageReceived' ORDER BY sequence LIMIT 1").bind(thread).fetch_one(&pool).await.unwrap();
    let url = format!("{}/api/v1/threads/{thread}/reactions", base_url());
    assert_eq!(client.get(&url).send().await.unwrap().status(), 403);
    assert_eq!(
        client
            .post(&url)
            .json(&json!({"target":{"side":"message","turn_event_id":turn},"emoji":"👍","request_id":Uuid::new_v4()}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    set_reactions_enabled(&client, None).await;
}

#[tokio::test]
async fn reaction_chat_tool_completes_without_text_or_a_read_request() {
    let _guard = REACTIONS_PREF_LOCK.lock().await;
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let client = user_client().await;
    set_reactions_enabled(&client, Some(true)).await;
    let marker = crate::support::unique_marker("api-react");
    let message = format!("{marker}\nMOCK_TOOL_CALL: react {{\"emoji\":\"👍\"}}");
    let (sender, summaries) = (client.clone(), pool.clone());
    let thread = crate::support::with_pool_room(&client, async move {
        sender
            .post(format!("{}/api/v1/chat/stream", base_url()))
            .json(&json!({"message": message, "mode": "human"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        crate::support::poll_thread_summary_by_marker(&summaries, &marker, 20)
            .await
            .thread_id
    })
    .await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let rows: Vec<(String, Value)> = sqlx::query_as("SELECT event_type,payload FROM events WHERE thread_id=$1 AND event_type IN ('ReactionAdded','ThreadReadRequested','ThreadReadNotRequested','ResponseGenerated','ResponseFailed') ORDER BY sequence")
            .bind(thread).fetch_all(&pool).await.unwrap();
        if rows.iter().any(|(name, _)| name.starts_with("Response")) {
            set_reactions_enabled(&client, None).await;
            assert_eq!(
                rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                [
                    "ReactionAdded",
                    "ThreadReadNotRequested",
                    "ResponseGenerated"
                ],
                "{rows:?}"
            );
            assert_eq!(rows[0].1["emoji"], "👍");
            assert!(rows[2].1.get("text").is_none(), "{rows:?}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{rows:?}");
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
}

#[tokio::test]
async fn reaction_http_projection_retry_and_removal() {
    let _guard = REACTIONS_PREF_LOCK.lock().await;
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let client = user_client().await;
    set_reactions_enabled(&client, Some(true)).await;
    let thread = super::read_request_test::finished_chat_thread(&pool, "api-reaction").await;
    let turn: Uuid = sqlx::query_scalar("SELECT id FROM events WHERE thread_id=$1 AND event_type='MessageReceived' ORDER BY sequence LIMIT 1").bind(thread).fetch_one(&pool).await.unwrap();
    let root = format!("{}/api/v1/threads/{thread}", base_url());
    let url = format!("{root}/reactions");
    let mut body = json!({"target":{"side":"message","turn_event_id":turn},"emoji":"👍🏽","request_id":Uuid::new_v4()});
    let add = |body: &Value| client.post(&url).json(body).send();
    let response: Value = add(&body)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = &response["reaction_event_id"];
    assert!(id.is_string());
    let projection: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    let group = &projection["reactions"][0];
    assert_eq!(group["mine"], true);
    assert_eq!(group["reaction_event_ids"], json!([id]));
    client
        .post(format!("{url}/remove"))
        .json(&json!({"reaction_event_ids":[id]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    add(&body).await.unwrap().error_for_status().unwrap();
    body["emoji"] = json!("❤️");
    assert_eq!(add(&body).await.unwrap().status(), 409);
    body["request_id"] = json!(Uuid::new_v4());
    body["target"]["turn_event_id"] = json!(Uuid::new_v4());
    assert_eq!(add(&body).await.unwrap().status(), 404);
    body["emoji"] = json!("ok");
    assert_eq!(add(&body).await.unwrap().status(), 400);
    let snapshot: Value = client
        .get(format!("{root}/events"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let events = snapshot["events"].as_array().unwrap();
    for kind in ["ReactionAdded", "ReactionRemoved", "MessageReceived"] {
        assert_eq!(
            events.iter().filter(|e| e["event_type"] == kind).count(),
            1,
            "{kind}"
        );
    }
    set_reactions_enabled(&client, None).await;
}

#[tokio::test]
async fn reaction_http_accepts_a_later_panel_and_refuses_an_unknown_named_reply() {
    let _guard = REACTIONS_PREF_LOCK.lock().await;
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let client = user_client().await;
    set_reactions_enabled(&client, Some(true)).await;
    let thread = super::read_request_test::finished_chat_thread(&pool, "api-reaction-split").await;
    let id = |kind: &'static str| {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM events WHERE thread_id=$1 AND event_type=$2 ORDER BY sequence LIMIT 1",
        )
        .bind(thread)
        .bind(kind)
        .fetch_one(&pool)
    };
    let opener = id("ChatTurnSettingsResolved").await.unwrap();
    let reply = id("TextStreamed").await.unwrap();
    let url = format!("{}/api/v1/threads/{thread}/reactions", base_url());
    let mut statuses = vec![];
    for named in [None, Some(reply), Some(Uuid::new_v4())] {
        let body = json!({
            "target": {"side": "reply", "turn_event_id": opener},
            "emoji": "👍",
            "request_id": Uuid::new_v4(),
            "reply_event_id": named,
        });
        let response = client.post(&url).json(&body).send().await.unwrap();
        statuses.push(response.status().as_u16());
    }
    let projection: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    set_reactions_enabled(&client, None).await;
    assert_eq!(statuses, [200, 200, 404]);
    let groups = projection["reactions"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{projection}");
    assert!(groups[0].get("reply_event_id").is_none(), "{projection}");
    assert_eq!(groups[1]["reply_event_id"], json!(reply));
    assert_eq!(groups[0]["reactor"], groups[1]["reactor"]);
}

#[tokio::test]
async fn reaction_http_keeps_two_messages_of_one_turn_apart() {
    let _guard = REACTIONS_PREF_LOCK.lock().await;
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let client = user_client().await;
    set_reactions_enabled(&client, Some(true)).await;
    let thread = super::read_request_test::finished_chat_thread(&pool, "api-reaction-two").await;
    let turn: Uuid = sqlx::query_scalar("SELECT id FROM events WHERE thread_id=$1 AND event_type='ChatTurnSettingsResolved' ORDER BY sequence LIMIT 1").bind(thread).fetch_one(&pool).await.unwrap();
    let texts: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM events WHERE thread_id=$1 AND event_type IN ('TextStreamed','ResponseGenerated') AND payload->>'text' ~ '[^[:space:]]' ORDER BY sequence LIMIT 2").bind(thread).fetch_all(&pool).await.unwrap();
    assert_eq!(
        texts.len(),
        2,
        "the streamed text and the completion both name a reply"
    );
    let url = format!("{}/api/v1/threads/{thread}/reactions", base_url());
    let mut ids = vec![];
    for text in &texts {
        let response: Value = client
            .post(&url)
            .json(&json!({
                "target": {"side": "reply", "turn_event_id": turn},
                "emoji": "👍",
                "request_id": Uuid::new_v4(),
                "reply_event_id": text,
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        ids.push(response["reaction_event_id"].clone());
    }
    assert_ne!(ids[0], ids[1]);
    client
        .post(format!("{url}/remove"))
        .json(&json!({"reaction_event_ids": [ids[0]]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let projection: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    set_reactions_enabled(&client, None).await;
    let groups = projection["reactions"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{projection}");
    assert_eq!(groups[0]["reply_event_id"], json!(texts[1]));
    assert_eq!(groups[0]["reaction_event_ids"], json!([ids[1]]));
}
