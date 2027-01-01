use crate::core::EventStore;
use crate::engine::event_bus::EventBus;
use crate::engine::thread_events::{ActorMode, ThreadEvent, TURN_FINISHED_EVENT};
use crate::llm::tool_names::{LOAD_KNOWHOW, UNLOAD_KNOWHOW};
use crate::test_support::{seed_thread_event, setup_test_db, teardown_test_db};
use lucidos_llm::engine::loaded_knowhow::{kept_result, loaded_knowhow, IDLE_TURNS_BEFORE_UNLOAD};
use serde_json::json;
use uuid::Uuid;

fn message() -> ThreadEvent {
    ThreadEvent::MessageReceived {
        provider: None,
        reaction_event_id: None,
        voice_session_id: None,
        wake_mode: None,
        text: "hi".to_string(),
        user_image_hashes: vec![],
        device_id: None,
        image_description: None,
        mode: ActorMode::Human,
        model: None,
        reasoning_effort: None,
        parent_thread_id: None,
        spawning_event_id: None,
        origin: None,
    }
}

fn finished() -> ThreadEvent {
    ThreadEvent::ResponseGenerated {
        text: "done".to_string(),
        images: vec![],
        model: None,
        reasoning_effort: None,
    }
}

async fn tool(bus: &EventBus, thread: Uuid, name: &str, id: &str, result: String) {
    let call = seed_thread_event(
        bus,
        thread,
        ThreadEvent::ToolCalled {
            name: name.to_string(),
            args: json!({"id": id}),
            description: String::new(),
        },
    )
    .await;
    seed_thread_event(
        bus,
        thread,
        ThreadEvent::ToolResult {
            outcome: None,
            failure_kind: None,
            summary: None,
            name: name.to_string(),
            result,
            images: vec![],
            success: true,
            tool_called_event_id: Some(call),
            retry_of_tool_called_event_id: None,
        },
    )
    .await;
}

async fn turn(bus: &EventBus, thread: Uuid, tools: &[(&str, &str, String)]) {
    seed_thread_event(bus, thread, message()).await;
    for (name, id, result) in tools {
        tool(bus, thread, name, id, result.clone()).await;
    }
    seed_thread_event(bus, thread, finished()).await;
}

#[tokio::test]
async fn eviction_and_unload_survive_a_restart() {
    let (pool, db) = setup_test_db().await;
    let thread = Uuid::new_v4();
    {
        let (bus, _rx) = EventBus::new(pool.clone());
        let body = |id: &str| format!("[KNOW-HOW: {id}]\nbody\n[END KNOW-HOW]");
        turn(
            &bus,
            thread,
            &[
                (LOAD_KNOWHOW, "stale", body("stale")),
                (LOAD_KNOWHOW, "dropped", body("dropped")),
                (LOAD_KNOWHOW, "kept", body("kept")),
            ],
        )
        .await;
        turn(
            &bus,
            thread,
            &[(UNLOAD_KNOWHOW, "dropped", "Unloaded.".into())],
        )
        .await;
        for _ in 1..IDLE_TURNS_BEFORE_UNLOAD {
            turn(&bus, thread, &[(LOAD_KNOWHOW, "kept", kept_result("kept"))]).await;
        }
        turn(&bus, thread, &[]).await;
    }
    pool.close().await;

    let restarted = sqlx::PgPool::connect(&crate::test_support::test_db_url(&db))
        .await
        .expect("reconnect");
    let store = EventStore::new(restarted.clone());
    let narrow = loaded_knowhow(&store.get_thread_knowhow_events(thread).await.unwrap());
    let ids: Vec<&str> = narrow.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, vec!["kept"], "stale was evicted, dropped unloaded");
    assert_eq!(narrow[0].idle_turns, 2);

    let full = loaded_knowhow(&store.get_thread_events(&thread.to_string()).await.unwrap());
    assert_eq!(narrow, full, "the narrow query folds to the same set");

    restarted.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_narrow_query_reads_only_this_thread() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
    turn(&bus, mine, &[(LOAD_KNOWHOW, "alpha", "ALPHA".into())]).await;
    turn(&bus, other, &[(LOAD_KNOWHOW, "beta", "BETA".into())]).await;
    turn(&bus, other, &[]).await;

    let store = EventStore::new(pool.clone());
    let events = store.get_thread_knowhow_events(mine).await.unwrap();
    let docs = loaded_knowhow(&events);
    assert_eq!(docs.len(), 1);
    assert_eq!((docs[0].id.as_str(), docs[0].idle_turns), ("alpha", 1));
    assert!(events
        .iter()
        .all(|e| e.event_type == TURN_FINISHED_EVENT || e.event_type.starts_with("Tool")));

    pool.close().await;
    teardown_test_db(&db).await;
}
