use std::sync::Arc;

use lucidos_api as api_crate;
use lucidos_api::test_support::HEADER_GATEWAY_STAMP;
use lucidos_engine::api_shared::gateway_stamp::test_support::{stamp_for, stamped_device_headers};
use serde_json::{json, Value};
use uuid::Uuid;

pub async fn verify_recovered_compose(
    engine: Arc<lucidos_engine::engine::LucidosEngine>,
    generation: Uuid,
) {
    let pool = engine.pool().clone();
    let device = "recovery-test-device";
    let mut headers = stamped_device_headers(device);
    assert!(lucidos_engine::api_shared::actor::require_owner_device(
        &headers,
        &pool,
        &engine.event_bus,
        None,
        "manage workspace settings",
    )
    .await
    .is_ok());
    headers.insert(
        "x-lucidos-device-id",
        "revoked-snapshot-device".parse().unwrap(),
    );
    assert!(lucidos_engine::api_shared::actor::require_owner_device(
        &headers,
        &pool,
        &engine.event_bus,
        None,
        "manage workspace settings",
    )
    .await
    .is_err());
    let scheduler =
        lucidos_engine::scheduler::TestSchedulerHandle::new(engine.trigger_configs.clone());
    let app = api_crate::api::create_router(
        engine.clone(),
        pool.clone(),
        engine.event_store().clone(),
        lucidos_engine::memory::EmbedderSlot::empty(),
        None,
        engine.workspace_path().to_path_buf(),
        scheduler,
        chrono::Utc::now(),
        api_crate::test_support::no_event_hooks(),
    );
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let url = format!("http://{}/api/v1/threads", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = reqwest::Client::new();
    let database_url = lucidos_engine::core::database_url();
    let capture = lucidos_engine::core::snapshot::service::Session::open_for_database(
        &database_url,
        Some("constructor-workspace"),
        &engine.archive_job_slot,
        lucidos_engine::core::snapshot::ArchiveJobKind::SnapshotCapture,
    )
    .unwrap();
    let base = url.trim_end_matches("/threads");
    for (path, body) in [
        ("/snapshots", json!({})),
        ("/backup", json!({"provider":"local"})),
    ] {
        let response = client
            .post(format!("{base}{path}"))
            .header("x-lucidos-device-id", device)
            .header(HEADER_GATEWAY_STAMP, stamp_for(device))
            .header("x-lucidos-restore-generation", generation.to_string())
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 409, "{path}");
    }
    api_crate::test_support::assert_restore_slot_busy(&database_url, &engine.archive_job_slot);
    drop(capture);
    let refused = client
        .post(&url)
        .header("x-lucidos-device-id", "revoked-snapshot-device")
        .header("x-lucidos-restore-generation", generation.to_string())
        .json(&json!({"id":Uuid::new_v4(),"mode":"lucidos"}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 401);
    let id = Uuid::new_v4();
    let selection = json!({"model": "example-model", "reasoningEffort": "high"});
    let body = json!({"id": id, "mode": "lucidos", "recovered_compose": {
        "generation": generation, "text": "Recovered text with its model picks",
        "image_hashes": [], "selection": selection,
    }});
    let post = || {
        client
            .post(&url)
            .header("x-lucidos-device-id", device)
            .header(HEADER_GATEWAY_STAMP, stamp_for(device))
            .header("x-lucidos-restore-generation", generation.to_string())
            .json(&body)
    };
    let (first, concurrent) = tokio::join!(post().send(), post().send());
    let first = first.unwrap();
    let concurrent = concurrent.unwrap();
    let mut statuses = [first.status().as_u16(), concurrent.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 201]);
    let status = first.status();
    let first: Value = first.json().await.unwrap();
    assert!(status.is_success(), "{first}");
    assert_eq!(concurrent.json::<Value>().await.unwrap(), first);
    assert_eq!(first["text"], body["recovered_compose"]["text"]);
    assert_eq!(first["selection"], selection);
    let row: (String, Value) = sqlx::query_as(
        "SELECT compose_text, compose_selection FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        ("Recovered text with its model picks".into(), selection)
    );
    let repeat = post().send().await.unwrap();
    assert_eq!(repeat.status(), 200);
    assert_eq!(repeat.json::<Value>().await.unwrap(), first);
    let edited_selection = json!({"model": "another-model"});
    let edit = client
        .put(format!("{url}/{id}/compose"))
        .header("x-lucidos-device-id", device)
        .header(HEADER_GATEWAY_STAMP, stamp_for(device))
        .header("x-lucidos-restore-generation", generation.to_string())
        .json(
            &json!({"text": "Edited after recovery", "selection": edited_selection,
            "compose_epoch": first["compose_epoch"]}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(edit.status(), 200);
    let edit: Value = edit.json().await.unwrap();
    let repeat = post().send().await.unwrap();
    assert_eq!(repeat.status(), 200);
    assert_eq!(repeat.json::<Value>().await.unwrap(), edit);
    let row: (String, Value) = sqlx::query_as(
        "SELECT compose_text, compose_selection FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row, ("Edited after recovery".into(), edited_selection));
    let starts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE aggregate_id = $1 AND event_type = 'ThreadStarted'",
    )
    .bind(id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(starts, 1, "recovery retries must not duplicate creation");
    let sends: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE aggregate_id = $1 AND event_type = 'MessageReceived'",
    )
    .bind(id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(sends, 0, "recovery must never send the retained text");
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}
