use std::collections::HashMap;

use axum::http::{HeaderMap, StatusCode};
use lucidos_api::api::permission_test_fixtures::agent_headers;
use lucidos_engine::core::{AuthType, CredentialStore, McpServerStore};
use lucidos_engine::engine::thread_events::MessageOrigin;
use lucidos_engine::engine::trigger_writes::TriggerWrite;
use serde_json::Value;

use super::*;

struct Bench {
    engine: Arc<LucidosEngine>,
    pool: sqlx::PgPool,
    app: axum::Router,
    db: String,
    _workspace: tempfile::TempDir,
}

fn owner() -> Option<MessageOrigin> {
    Some(MessageOrigin::Device {
        device_id: "device-abc".into(),
    })
}

fn owner_headers() -> HeaderMap {
    let mut headers = stamped_device_headers("device-abc");
    headers.insert("host", "localhost".parse().unwrap());
    headers.insert("referer", "http://localhost/".parse().unwrap());
    headers
}

impl Bench {
    async fn new() -> Self {
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_threads_engine(&db).await;
        let app = router_for(&engine, &pool).await;
        Self {
            engine,
            pool,
            app,
            db,
            _workspace,
        }
    }

    async fn undo(&self, event_id: Uuid, headers: HeaderMap) -> (StatusCode, Value) {
        let mut request = Request::post(format!("/api/v1/config-changes/{event_id}/undo"))
            .body(Body::empty())
            .unwrap();
        request.headers_mut().extend(headers);
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn last(&self, event_type: &str) -> Uuid {
        sqlx::query_scalar(
            "SELECT id FROM events WHERE event_type = $1 ORDER BY sequence DESC LIMIT 1",
        )
        .bind(event_type)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn only_the_owner_undoes(&self, event_type: &str, case: &str) {
        let id = self.last(event_type).await;
        let count = "SELECT count(*) FROM events WHERE event_type = ANY($1)";
        let family = [
            "TriggerCreated",
            "TriggerUpdated",
            "McpServerUpdated",
            "CredentialCreated",
            "CredentialDeleted",
        ];
        let writes = || {
            sqlx::query_scalar::<_, i64>(count)
                .bind(&family[..])
                .fetch_one(&self.pool)
        };
        let before = writes().await.unwrap();
        let thread = seed_coding_thread(&self.engine.event_bus, None).await;
        let (status, body) = self.undo(id, agent_headers(Some(thread))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {body}");
        assert_eq!(
            writes().await.unwrap(),
            before,
            "{case}: nothing was written"
        );
        let (status, body) = self.undo(id, owner_headers()).await;
        assert_eq!(status, StatusCode::OK, "{case}: {body}");
        assert_eq!(writes().await.unwrap(), before + 1, "{case}");
    }

    async fn write(&self, write: TriggerWrite, payload: Value) {
        let id = payload["trigger_id"].as_str().unwrap().to_owned();
        self.engine
            .emit_trigger_write(write, &id, payload, owner())
            .await
            .unwrap();
    }

    async fn create_trigger(&self, id: &str, extra: Value) {
        let mut payload = json!({
            "trigger_id": id, "name": id, "schedule": ["0 0 8 * * *"], "timezone": "UTC",
            "run": { "type": "intent", "intent": "triage" },
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.write(TriggerWrite::Created, payload).await;
    }

    async fn done(self) {
        self.pool.close().await;
        teardown_test_db(&self.db).await;
    }
}

#[tokio::test]
async fn an_agent_cannot_undo_an_auto_approve_change_either_way() {
    if !in_engine_child("config_undo_cases::an_agent_cannot_undo_an_auto_approve_change_either_way")
        .await
    {
        return;
    }
    let bench = Bench::new().await;
    McpServerStore::register(
        &bench.pool,
        &bench.engine.event_bus,
        "srv",
        "Srv",
        "cmd",
        &[],
        &HashMap::new(),
        owner(),
    )
    .await
    .unwrap();
    let stored = || async {
        McpServerStore::get(&bench.pool, "srv")
            .await
            .unwrap()
            .unwrap()
            .auto_approve
    };
    for switched_to in [true, false] {
        if stored().await == switched_to {
            bench
                .engine
                .mcp_manager()
                .set_auto_approve("srv", !switched_to, owner())
                .await
                .unwrap();
        }
        bench
            .engine
            .mcp_manager()
            .set_auto_approve("srv", switched_to, owner())
            .await
            .unwrap();
        bench
            .only_the_owner_undoes("McpServerUpdated", &format!("auto-approve {switched_to}"))
            .await;
        assert_eq!(stored().await, !switched_to);
    }
    bench.done().await;
}

#[tokio::test]
async fn an_agent_cannot_undo_its_way_past_a_trigger_limit() {
    if !in_engine_child("config_undo_cases::an_agent_cannot_undo_its_way_past_a_trigger_limit")
        .await
    {
        return;
    }
    let bench = Bench::new().await;
    let limits = [
        (
            "ceiling",
            json!({ "context_ceiling": "off" }),
            "context_ceiling",
        ),
        ("model", json!({ "model": "off-ladder-model" }), "model"),
    ];
    for (id, over, field) in limits {
        bench.create_trigger(id, over.clone()).await;
        bench
            .write(
                TriggerWrite::Updated,
                json!({ "trigger_id": id, field: null }),
            )
            .await;
        bench.only_the_owner_undoes("TriggerUpdated", id).await;

        bench
            .write(TriggerWrite::Deleted, json!({ "trigger_id": id }))
            .await;
        bench
            .only_the_owner_undoes("TriggerDeleted", &format!("{id} created again"))
            .await;
        let config = bench.engine.trigger_configs.read().unwrap()[id].to_created_payload();
        assert_eq!(config[field], over[field], "the owner's undo restored it");
    }
    bench.done().await;
}

#[tokio::test]
async fn an_agent_still_undoes_what_it_could_change_itself() {
    if !in_engine_child("config_undo_cases::an_agent_still_undoes_what_it_could_change_itself")
        .await
    {
        return;
    }
    let bench = Bench::new().await;
    bench
        .create_trigger(
            "named",
            json!({ "model": "off-ladder-model", "context_ceiling": "off" }),
        )
        .await;
    bench
        .write(
            TriggerWrite::Updated,
            json!({ "trigger_id": "named", "name": "Renamed" }),
        )
        .await;
    let id = bench.last("TriggerUpdated").await;
    let thread = seed_coding_thread(&bench.engine.event_bus, None).await;
    let (status, body) = bench.undo(id, agent_headers(Some(thread))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        bench.engine.trigger_configs.read().unwrap()["named"].name,
        "named"
    );
    bench.done().await;
}

#[tokio::test]
async fn an_agent_cannot_undo_a_credential_change_only_the_owner_makes() {
    if !in_engine_child(
        "config_undo_cases::an_agent_cannot_undo_a_credential_change_only_the_owner_makes",
    )
    .await
    {
        return;
    }
    let bench = Bench::new().await;
    let save = |name: &'static str, auth_type, env| {
        CredentialStore::upsert(
            &bench.pool,
            &bench.engine.event_bus,
            name,
            &[],
            auth_type,
            "value",
            None,
            env,
            owner(),
        )
    };
    let account = AuthType::OnepasswordServiceAccount;
    save("1password-service-account", account, None)
        .await
        .unwrap();
    bench
        .only_the_owner_undoes("CredentialCreated", "service account saved")
        .await;
    bench
        .only_the_owner_undoes("CredentialDeleted", "service account deleted")
        .await;

    let id = save("example", AuthType::Bearer, Some("GIT_ASKPASS"))
        .await
        .unwrap();
    CredentialStore::delete(&bench.pool, &bench.engine.event_bus, id, owner())
        .await
        .unwrap();
    bench
        .only_the_owner_undoes("CredentialDeleted", "owner-only environment name")
        .await;
    bench.done().await;
}
