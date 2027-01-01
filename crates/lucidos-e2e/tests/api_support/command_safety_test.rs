use crate::support::{base_url, local_process_client, unique_marker, user_client};
use lucidos_engine::core::prefs;
use serde_json::json;

#[tokio::test]
async fn standing_deny_settings_control_the_live_hook_check() {
    let owner = user_client().await;
    let settings = format!("{}/api/v1/agent-denied-commands", base_url());
    let check = format!("{}/api/v1/internal/command-deny-check", base_url());
    let program = unique_marker("e2e-denied");
    let rule = format!("Bash({program}:*)");
    let original: serde_json::Value = owner
        .get(&settings)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let original = original["contents"].as_str().unwrap();
    let command = json!({"command": format!("'{program}' --help")});
    let set = owner
        .put(&settings)
        .json(&json!({"contents": format!("{original}\n{rule}")}))
        .send()
        .await
        .unwrap();
    let refused = local_process_client()
        .put(&settings)
        .json(&json!({"contents": original}))
        .send()
        .await
        .unwrap();
    let blocked = owner.post(&check).json(&command).send().await.unwrap();
    let restore = owner
        .put(&settings)
        .json(&json!({"contents": original}))
        .send()
        .await
        .unwrap();
    let cleared = owner.post(&check).json(&command).send().await.unwrap();

    assert_eq!(set.status().as_u16(), 204);
    assert_eq!(refused.status().as_u16(), 403);
    assert_eq!(restore.status().as_u16(), 204);
    let refusal: String = blocked.error_for_status().unwrap().json().await.unwrap();
    assert!(refusal.contains(&rule), "{refusal}");
    let refusal: Option<String> = cleared.error_for_status().unwrap().json().await.unwrap();
    assert_eq!(refusal, None);
}

async fn set_timezone_utc(client: &reqwest::Client) {
    let _ = client
        .put(format!(
            "{}/api/v1/preferences?key={}",
            base_url(),
            prefs::TIMEZONE.key()
        ))
        .json(&json!({ "value": "UTC" }))
        .send()
        .await;
}

async fn create_trigger_with_grant(client: &reqwest::Client, name: &str, grant: &[&str]) {
    let body = json!({
        "name": name,
        "run": { "type": "intent", "intent": "noop" },
        "cron_expressions": ["0 0 8 * * *"],
        "side_effect_grant": grant,
    });
    let resp = client
        .post(format!("{}/api/v1/triggers", base_url()))
        .json(&body)
        .send()
        .await
        .expect("POST /triggers failed");
    let res: serde_json::Value = resp.json().await.expect("Invalid JSON");
    assert_eq!(
        res["success"], true,
        "Trigger create must succeed: {:?}",
        res
    );
}

async fn delete_trigger(client: &reqwest::Client, trigger_id: &str) {
    let _ = client
        .delete(format!("{}/api/v1/triggers?id={}", base_url(), trigger_id))
        .send()
        .await;
}

fn grant_of(trigger: &serde_json::Value) -> Vec<String> {
    let mut v: Vec<String> = trigger["side_effect_grant"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

async fn poll_trigger_grant(
    client: &reqwest::Client,
    name: &str,
    expected_sorted: &[&str],
) -> String {
    let mut want: Vec<String> = expected_sorted.iter().map(|s| s.to_string()).collect();
    want.sort();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let listed: serde_json::Value = client
            .get(format!("{}/api/v1/triggers", base_url()))
            .send()
            .await
            .expect("GET /triggers failed")
            .json()
            .await
            .expect("Invalid JSON");
        let found = listed["triggers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"].as_str() == Some(name))
            .cloned();
        if let Some(ref t) = found {
            if grant_of(t) == want {
                return t["id"].as_str().unwrap().to_string();
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Trigger '{}' grant did not become {:?} within 5s (last saw {:?})",
            name,
            want,
            found.as_ref().map(grant_of),
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn trigger_create_and_update_refuse_new_category_grants() {
    let client = user_client().await;
    set_timezone_utc(&client).await;
    let name = unique_marker("e2e-grant");
    let response: serde_json::Value = client
        .post(format!("{}/api/v1/triggers", base_url()))
        .json(&json!({
            "name": name,
            "run": { "type": "intent", "intent": "noop" },
            "cron_expressions": ["0 0 8 * * *"],
            "side_effect_grant": ["email"],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["success"], false, "{response}");
    assert!(response["error"]
        .as_str()
        .unwrap()
        .contains("Category grants are retired"));

    create_trigger_with_grant(&client, &name, &[]).await;
    let trigger_id = poll_trigger_grant(&client, &name, &[]).await;
    let response: serde_json::Value = client
        .put(format!("{}/api/v1/triggers?id={trigger_id}", base_url()))
        .json(&json!({ "side_effect_grant": ["email"] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["success"], false, "{response}");
    poll_trigger_grant(&client, &name, &[]).await;
    delete_trigger(&client, &trigger_id).await;
}

async fn app_frame_trigger_write(
    client: &reqwest::Client,
    method: reqwest::Method,
    query: &str,
    body: serde_json::Value,
) -> serde_json::Value {
    client
        .request(method, format!("{}/api/v1/triggers{query}", base_url()))
        .header("x-lucidos-app-id", "habit-tracker")
        .json(&body)
        .send()
        .await
        .expect("trigger write failed")
        .json()
        .await
        .expect("Invalid JSON")
}

#[tokio::test]
async fn an_app_frame_cannot_widen_a_side_effect_grant() {
    let client = user_client().await;
    set_timezone_utc(&client).await;
    let name = unique_marker("e2e-app-grant");

    let refused = app_frame_trigger_write(
        &client,
        reqwest::Method::POST,
        "",
        json!({
            "name": name,
            "run": { "type": "intent", "intent": "noop" },
            "cron_expressions": ["0 0 8 * * *"],
            "side_effect_grant": ["email"],
        }),
    )
    .await;
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|e| e.contains("Only the owner")),
        "{refused:?}"
    );

    create_trigger_with_grant(&client, &name, &[]).await;
    let trigger_id = poll_trigger_grant(&client, &name, &[]).await;
    let query = format!("?id={trigger_id}");

    let widened = app_frame_trigger_write(
        &client,
        reqwest::Method::PUT,
        &query,
        json!({ "side_effect_grant": ["email", "external_api"] }),
    )
    .await;
    assert_eq!(widened["success"], false, "{widened:?}");

    let narrowed = app_frame_trigger_write(
        &client,
        reqwest::Method::PUT,
        &query,
        json!({ "side_effect_grant": [] }),
    )
    .await;
    assert_eq!(narrowed["success"], true, "{narrowed:?}");
    poll_trigger_grant(&client, &name, &[]).await;

    delete_trigger(&client, &trigger_id).await;
}

async fn poll_trigger_field(
    client: &reqwest::Client,
    name: &str,
    field: &str,
    expected: &serde_json::Value,
) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let listed: serde_json::Value = client
            .get(format!("{}/api/v1/triggers", base_url()))
            .send()
            .await
            .expect("GET /triggers failed")
            .json()
            .await
            .expect("Invalid JSON");
        let found = listed["triggers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"].as_str() == Some(name))
            .cloned();
        if let Some(ref t) = found {
            if &t[field] == expected {
                return t["id"].as_str().unwrap().to_string();
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Trigger '{name}' {field} did not become {expected} within 5s \
             (last saw {found:?})",
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn trigger_coding_agent_grant_round_trips() {
    let client = user_client().await;
    set_timezone_utc(&client).await;
    let name = unique_marker("e2e-coding-agent-grant");

    let created: serde_json::Value = client
        .post(format!("{}/api/v1/triggers", base_url()))
        .json(&json!({
            "name": name,
            "run": { "type": "intent", "intent": "noop" },
            "cron_expressions": ["0 0 8 * * *"],
        }))
        .send()
        .await
        .expect("POST /triggers failed")
        .json()
        .await
        .expect("Invalid JSON");
    assert_eq!(created["success"], true, "{created:?}");
    let field = "coding_agent_grant";
    let trigger_id = poll_trigger_field(&client, &name, field, &json!(false)).await;

    for grant in [true, false] {
        let res: serde_json::Value = client
            .put(format!("{}/api/v1/triggers?id={}", base_url(), trigger_id))
            .json(&json!({ field: grant }))
            .send()
            .await
            .expect("PUT /triggers failed")
            .json()
            .await
            .expect("Invalid JSON");
        assert_eq!(res["success"], true, "{res:?}");
        poll_trigger_field(&client, &name, field, &json!(grant)).await;
    }

    delete_trigger(&client, &trigger_id).await;
}

#[tokio::test]
async fn trigger_create_rejects_unknown_side_effect_category() {
    let client = user_client().await;
    set_timezone_utc(&client).await;

    let body = json!({
        "name": unique_marker("e2e-bad-grant"),
        "run": { "type": "intent", "intent": "noop" },
        "cron_expressions": ["0 0 8 * * *"],
        "side_effect_grant": ["yolo"],
    });
    let resp = client
        .post(format!("{}/api/v1/triggers", base_url()))
        .json(&body)
        .send()
        .await
        .expect("POST /triggers failed");
    assert_eq!(
        resp.status().as_u16(),
        422,
        "Unknown side-effect category must be rejected at the serde boundary (422)"
    );
}

#[tokio::test]
async fn trigger_update_rejects_unknown_side_effect_category() {
    let client = user_client().await;
    set_timezone_utc(&client).await;
    let name = unique_marker("e2e-bad-update");

    create_trigger_with_grant(&client, &name, &[]).await;
    let trigger_id = poll_trigger_grant(&client, &name, &[]).await;

    let resp = client
        .put(format!("{}/api/v1/triggers?id={}", base_url(), trigger_id))
        .json(&json!({ "side_effect_grant": ["not_a_category"] }))
        .send()
        .await
        .expect("PUT /triggers failed");
    assert_eq!(
        resp.status().as_u16(),
        422,
        "Unknown side-effect category on update must be rejected (422)"
    );

    poll_trigger_grant(&client, &name, &[]).await;
    delete_trigger(&client, &trigger_id).await;
}

async fn get_preference(client: &reqwest::Client, key: &str) -> Option<String> {
    let resp = client
        .get(format!("{}/api/v1/preferences?key={key}", base_url()))
        .send()
        .await
        .ok()?;
    let body: serde_json::Value = resp.json().await.ok()?;
    body.get("value")?.as_str().map(str::to_string)
}

async fn set_preference(client: &reqwest::Client, key: &str, value: Option<&str>) {
    let body = match value {
        Some(v) => json!({ "value": v }),
        None => json!({ "value": "" }),
    };
    let resp = client
        .put(format!("{}/api/v1/preferences?key={key}", base_url()))
        .json(&body)
        .send()
        .await
        .expect("preference write failed");
    assert!(
        resp.status().is_success(),
        "setting {key} should succeed, got {}",
        resp.status()
    );
}

const TURN_END_EVENTS: &[&str] = &[
    "ResponseGenerated",
    "ResponseFailed",
    "ResponseAborted",
    "ResponseCanceled",
];

struct GuardedTurn {
    result: String,
    asked: bool,
}

/// Run one scripted tool call as a chat turn. `call` is a mock provider line.
async fn guarded_turn(pool: &sqlx::PgPool, client: &reqwest::Client, call: &str) -> GuardedTurn {
    let marker = unique_marker("api-command-guard");
    let resp = client
        .post(format!("{}/api/v1/chat/stream", base_url()))
        .json(&json!({ "message": format!("{marker} {call}"), "mode": "human" }))
        .send()
        .await
        .expect("chat request failed");
    assert_eq!(resp.status(), 200, "chat/stream should accept the message");
    let thread_id = crate::support::poll_thread_summary_by_marker(pool, &marker, 25)
        .await
        .thread_id
        .to_string();
    poll_thread_event(pool, &thread_id, TURN_END_EVENTS, 30)
        .await
        .expect("the guarded turn never ended");
    let asked = poll_thread_event(pool, &thread_id, &["CommandPermissionRequested"], 0).await;
    let result = poll_thread_event(pool, &thread_id, &["ToolResult"], 0)
        .await
        .expect("the scripted call should have produced a ToolResult");
    GuardedTurn {
        result: result["result"].as_str().unwrap_or_default().to_string(),
        asked: asked.is_some(),
    }
}

async fn wait_until_gone(path: &std::path::Path) -> bool {
    for _ in 0..120 {
        if !path.exists() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    false
}

/// A background tool returns when its command starts, so this delete runs well
/// after the turn ended.
#[tokio::test]
async fn a_file_deleted_late_in_the_background_comes_back_from_the_safety_copy() {
    let pool = sqlx::PgPool::connect(&crate::support::db_url())
        .await
        .expect("connect to the e2e workspace database");

    let dir = format!(
        "artifacts/e2e-safety-copy-{}",
        uuid::Uuid::new_v4().simple()
    );
    let fixture = format!("{dir}/notes.md");
    let deleted_rel = format!("data/{fixture}");
    let deleted = crate::support::workspace_path().join(&deleted_rel);
    let scratch_rel = format!(".lucidos/tmp/e2e-ckpt-{}", uuid::Uuid::new_v4().simple());
    let scratch = crate::support::workspace_path().join(&scratch_rel);

    let tree_quiet = crate::support::workspace_tree_lock().write().await;
    // INVARIANT: The client's stamp lasts 60 seconds, so no wait for the lock may use it up.
    let client = crate::support::user_client().await;
    crate::support::write_data_fixture(&client, &fixture, "keep me")
        .await
        .expect("write the file to delete");
    std::fs::create_dir_all(&scratch).expect("create scratch dir");
    std::fs::write(scratch.join("f.txt"), "scratch").expect("write scratch file");

    let guard = prefs::COMMAND_GUARD.key();
    let judge = prefs::COMMAND_GUARD_JUDGE.key();
    let prior_guard = get_preference(&client, guard).await;
    let prior_judge = get_preference(&client, judge).await;
    set_preference(&client, guard, Some("true")).await;
    set_preference(&client, judge, Some("false")).await;

    let turns = async {
        let ignored = guarded_turn(
            &pool,
            &client,
            &format!("MOCK_RUN_PYTHON:import shutil; shutil.rmtree('{scratch_rel}')"),
        )
        .await;
        let args = json!({ "command": format!("sleep 5; rm {deleted_rel}") });
        let delete = guarded_turn(
            &pool,
            &client,
            &format!("MOCK_TOOL_CALL: run_bash_background {args}"),
        )
        .await;
        let outlived_its_turn = deleted.exists();
        let gone = wait_until_gone(&deleted).await;
        let command = delete
            .result
            .split('`')
            .find(|code| code.starts_with("git --literal-pathspecs restore"))
            .unwrap_or_default()
            .replace("<path>", &deleted_rel);
        let args = json!({ "command": command });
        let restore =
            guarded_turn(&pool, &client, &format!("MOCK_TOOL_CALL: run_bash {args}")).await;
        (ignored, delete, outlived_its_turn, gone, restore)
    };
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(turns)).await;

    let restored = std::fs::read_to_string(&deleted).ok();
    set_preference(&client, guard, prior_guard.as_deref()).await;
    set_preference(&client, judge, prior_judge.as_deref()).await;
    drop(tree_quiet);
    crate::support::remove_data_fixtures(&client, &dir, &[fixture]).await;

    let (ignored, delete, outlived_its_turn, gone, restore) =
        outcome.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    assert!(!scratch.exists(), "the command deletes its scratch dir");
    assert!(
        ignored
            .result
            .contains("Git-ignored files are not in the copy"),
        "the note never promises an ignored file: {}",
        ignored.result
    );
    assert!(outlived_its_turn, "the delete ran before the turn ended");
    assert!(gone, "the background delete never ran");
    assert_eq!(restored.as_deref(), Some("keep me"), "{}", restore.result);
    assert!(
        !(ignored.asked || delete.asked || restore.asked),
        "neither the deletes nor the restore ask"
    );
}

async fn poll_thread_event(
    pool: &sqlx::PgPool,
    thread_id: &str,
    event_types: &[&str],
    secs: u64,
) -> Option<serde_json::Value> {
    let types: Vec<String> = event_types.iter().map(|t| t.to_string()).collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        let payload: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM events WHERE aggregate = 'thread' AND aggregate_id = $1 \
               AND event_type = ANY($2) ORDER BY sequence LIMIT 1",
        )
        .bind(thread_id)
        .bind(&types)
        .fetch_optional(pool)
        .await
        .expect("DB query failed");
        if payload.is_some() || std::time::Instant::now() >= deadline {
            return payload;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

async fn mcp_server_rows(pool: &sqlx::PgPool, id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM mcp_servers WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("DB query failed")
}

#[tokio::test]
async fn an_mcp_server_setup_asks_before_it_spawns_anything() {
    let pool = sqlx::PgPool::connect(&crate::support::db_url())
        .await
        .expect("connect to the e2e workspace database");
    let client = crate::support::user_client().await;

    let server_id = format!("e2e-guard-{}", uuid::Uuid::new_v4().simple());
    let secret_file = format!("{server_id}-missing");
    let secret = lucidos_engine::core::secret_store::key_store::default_key_dir()
        .expect("the e2e host has a HOME")
        .join(&secret_file);
    let args = json!({
        "action": "setup",
        "id": server_id,
        "name": "E2E guard",
        "command": "cat",
        "args": [secret],
    });
    let marker = unique_marker("api-mcp-setup-guard");
    let resp = client
        .post(format!("{}/api/v1/chat/stream", base_url()))
        .json(&json!({
            "message": format!("{marker} MOCK_TOOL_CALL: mcp {args}"),
            "mode": "human",
        }))
        .send()
        .await
        .expect("chat request failed");
    assert_eq!(resp.status(), 200, "chat/stream should accept the message");
    let thread_id = crate::support::poll_thread_summary_by_marker(&pool, &marker, 25)
        .await
        .thread_id
        .to_string();

    let card = poll_thread_event(&pool, &thread_id, &["CommandPermissionRequested"], 30)
        .await
        .expect("the MCP server setup should have raised a permission card");
    assert_eq!(
        mcp_server_rows(&pool, &server_id).await,
        0,
        "nothing may register before an answer"
    );
    let trace = card["decision_trace"]
        .as_str()
        .expect("the card carries its guard trace");
    assert!(trace.contains("layer=static-secret-path"), "{trace}");
    assert!(trace.contains("lane=IrreversibleDanger"), "{trace}");
    assert!(
        !trace.contains(&secret_file),
        "the trace carries no command text"
    );
    let command = card["command"].as_str().unwrap_or_default();
    assert!(
        command.contains("cat ") && command.contains(&secret_file),
        "the card should show the command line the server would run: {command}"
    );
    let summary = card["summary"].as_str().unwrap_or_default();
    assert!(
        summary.starts_with(lucidos_engine::engine::command_permission::MCP_SETUP_SUMMARY),
        "the card should say an allowed server keeps running this: {summary}"
    );

    let cancel = client
        .post(format!(
            "{}/api/v1/chat/cancel?thread_id={thread_id}",
            base_url()
        ))
        .send()
        .await
        .expect("cancel request failed");
    assert!(cancel.status().is_success(), "cancel should succeed");
    let ended = poll_thread_event(
        &pool,
        &thread_id,
        &[
            "ResponseGenerated",
            "ResponseFailed",
            "ResponseAborted",
            "ResponseCanceled",
        ],
        30,
    )
    .await;
    assert!(ended.is_some(), "the canceled turn never ended");
    assert_eq!(
        mcp_server_rows(&pool, &server_id).await,
        0,
        "a canceled card must leave no MCP server behind"
    );
}
