use crate::support::{as_stamped_workspace_call, base_url, local_process_client, user_client};
use lucidos_engine::engine::thread_events::SpawnVerdict;
use serde_json::json;

async fn get_ladder(query: &str) -> serde_json::Value {
    get_ladder_at("intelligence-ladder", query).await
}

async fn get_ladder_at(route: &str, query: &str) -> serde_json::Value {
    let resp = user_client()
        .await
        .get(format!("{}/api/v1/{route}{query}", base_url()))
        .send()
        .await
        .expect("ladder request failed");
    assert_eq!(resp.status().as_u16(), 200, "the ladder route answers 200");
    resp.json().await.expect("ladder response was not JSON")
}

#[tokio::test]
async fn the_route_serves_the_claude_code_ladder_with_its_default_rung() {
    let ladder = get_ladder("?surface=claude-code").await;
    assert_eq!(ladder["surface"], "claude-code", "{ladder}");
    assert_eq!(ladder["coding_agent"], "claude-code", "{ladder}");
    assert_eq!(ladder["customised"], false, "{ladder}");
    assert_eq!(ladder["climbs"], true, "{ladder}");
    assert_eq!(
        ladder["default_rung"],
        json!({"model": "claude-opus-5-6", "effort": "medium"}),
        "{ladder}"
    );
    let rungs = ladder["rungs"].as_array().expect("rungs");
    let on: Vec<serde_json::Value> = rungs
        .iter()
        .filter(|r| r["on"] == true)
        .map(|r| json!({"model": r["model"], "effort": r["effort"]}))
        .collect();
    assert_eq!(
        serde_json::Value::from(on),
        ladder["shipped_rungs"],
        "{ladder}"
    );
    assert!(
        rungs.iter().any(|r| r["on"] == false),
        "off pairs are served too"
    );
    assert!(
        rungs.iter().all(|r| r.get("score").is_none()),
        "no third-party figure is served: {ladder}"
    );
    let default = rungs
        .iter()
        .find(|r| r["is_default"] == true)
        .expect("one rung is the default");
    assert_eq!(default["cost"]["label"], "1.0×", "{default}");
    assert_eq!(default["time"]["label"], "1.0×", "{default}");
}

#[tokio::test]
async fn the_codex_ladder_compares_against_its_own_default() {
    let ladder = get_ladder("?surface=codex").await;
    assert_ne!(ladder["default_rung"], serde_json::Value::Null, "{ladder}");
    assert_eq!(ladder["reference"], ladder["default_rung"], "{ladder}");
}

#[tokio::test]
async fn the_coding_agent_route_still_serves_the_ladder() {
    let old = get_ladder_at("coding-agent/intelligence-ladder", "?coding_agent=codex").await;
    assert_eq!(old, get_ladder("?surface=codex").await);
    assert_eq!(get_ladder("?coding_agent=codex").await["surface"], "codex");
}

#[tokio::test]
async fn the_route_serves_the_chat_ladder() {
    let ladder = get_ladder("?surface=chat").await;
    assert_eq!(ladder["surface"], "chat", "{ladder}");
    assert!(ladder.get("coding_agent").is_none(), "{ladder}");
    let rungs = ladder["rungs"].as_array().expect("rungs");
    assert!(rungs.iter().any(|r| r["on"] == true), "{ladder}");
    let mut seen = std::collections::HashSet::new();
    for r in rungs {
        assert!(
            seen.insert((r["model"].to_string(), r["effort"].to_string())),
            "one row per model and effort: {ladder}"
        );
    }
    let default_estimated = rungs
        .iter()
        .any(|r| r["is_default"] == true && r["estimated"] == true);
    let expected = if default_estimated {
        ladder["default_rung"].clone()
    } else {
        get_ladder("?surface=claude-code").await["default_rung"].clone()
    };
    assert_eq!(ladder["reference"], expected, "{ladder}");
}

const TRIGGER_NAME: &str = "ladder e2e off-ladder trigger";

#[tokio::test]
async fn a_persons_off_ladder_trigger_model_is_not_refused() {
    let client = user_client().await;
    let created: serde_json::Value = client
        .post(format!("{}/api/v1/triggers", base_url()))
        .json(&json!({
            "name": TRIGGER_NAME,
            "run": {"type": "intent", "intent": "noop"},
            "cron_expressions": ["0 0 3 1 1 *"],
            "model": "claude-sonnet-5-5",
            "reasoning_effort": "low",
        }))
        .send()
        .await
        .expect("POST /triggers failed")
        .json()
        .await
        .expect("trigger response was not JSON");
    assert_eq!(created["success"], true, "{created}");
    let list: serde_json::Value = client
        .get(format!("{}/api/v1/triggers", base_url()))
        .send()
        .await
        .expect("GET /triggers failed")
        .json()
        .await
        .expect("trigger list was not JSON");
    let id = list["triggers"]
        .as_array()
        .and_then(|all| all.iter().find(|t| t["name"] == TRIGGER_NAME))
        .and_then(|t| t["id"].as_str())
        .unwrap_or_else(|| panic!("the created trigger is listed: {list}"))
        .to_string();
    client
        .delete(format!("{}/api/v1/triggers?id={id}", base_url()))
        .send()
        .await
        .expect("DELETE /triggers failed");
}

/// The first pair the served ladder keeps off. A ladder release can turn any
/// fixed pair on, so the tests read the pair instead of naming one.
async fn off_rung(surface: &str) -> (String, String) {
    let ladder = get_ladder(&format!("?surface={surface}")).await;
    let rung = ladder["rungs"]
        .as_array()
        .and_then(|rungs| rungs.iter().find(|r| r["on"] == false))
        .unwrap_or_else(|| panic!("the {surface} ladder serves an off pair: {ladder}"));
    let field = |name: &str| rung[name].as_str().expect(name).to_string();
    (field("model"), field("effort"))
}

async fn off_ladder_spawn(mode: &str) -> serde_json::Value {
    let (model, effort) = off_rung("claude-code").await;
    json!({
        "message": "test",
        "mode": mode,
        "use_coding_agent": true,
        "cc_model": model,
        "reasoning_effort": effort,
        "repo_id": "no-such-repo-for-the-ladder-e2e",
    })
}

async fn post_chat(client: &reqwest::Client, body: serde_json::Value) -> (u16, serde_json::Value) {
    send_chat(
        client.post(format!("{}/api/v1/chat/stream", base_url())),
        body,
    )
    .await
}

async fn send_chat(
    request: reqwest::RequestBuilder,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    let resp = request
        .json(&body)
        .send()
        .await
        .expect("chat request failed");
    let status = resp.status().as_u16();
    let text = resp.text().await.expect("body");
    (
        status,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
}

#[tokio::test]
async fn an_agents_off_ladder_pick_is_refused() {
    let mut spawn = off_ladder_spawn("agent").await;
    spawn["caller_workspace"] = "ladder-e2e-caller".into();
    let (status, body) = send_chat(
        as_stamped_workspace_call(
            local_process_client().post(format!("{}/api/v1/chat/stream", base_url())),
            "ladder-e2e-caller",
            &SpawnVerdict::Allowed,
        ),
        spawn,
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["reason"], "off-intelligence-ladder", "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("claude-opus-5-6=medium")),
        "the refusal names the rungs: {body}"
    );
}

#[tokio::test]
async fn a_persons_off_ladder_pick_is_not_refused_for_the_ladder() {
    let (status, body) = post_chat(&user_client().await, off_ladder_spawn("human").await).await;
    assert_eq!(status, 400, "the missing repo refuses it: {body}");
    assert_ne!(body["reason"], "off-intelligence-ladder", "{body}");
}

#[tokio::test]
async fn an_agents_off_ladder_chat_pick_is_refused() {
    let (model, effort) = off_rung("chat").await;
    let spawn = json!({
        "message": "test",
        "mode": "agent",
        "caller_workspace": "ladder-e2e-caller",
        "model": model,
        "reasoning_effort": effort,
    });
    let (status, body) = post_chat(&local_process_client(), spawn).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["reason"], "off-intelligence-ladder", "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("Lucidos Agent intelligence ladder")),
        "the refusal names the Lucidos Agent's ladder: {body}"
    );
}

#[tokio::test]
async fn copy_from_chat_refuses_the_chat_surface() {
    let resp = user_client()
        .await
        .post(format!(
            "{}/api/v1/intelligence-ladder/copy-from-chat",
            base_url()
        ))
        .json(&json!({"surface": "chat"}))
        .send()
        .await
        .expect("copy request failed");
    assert_eq!(resp.status().as_u16(), 400);
    let body: serde_json::Value = resp.json().await.expect("JSON error body");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("onto itself")),
        "{body}"
    );
}

#[tokio::test]
async fn sorting_a_climbing_ladder_restates_it_and_stores_nothing() {
    let before = get_ladder("?surface=claude-code").await;
    let resp = user_client()
        .await
        .post(format!("{}/api/v1/intelligence-ladder/sort", base_url()))
        .json(&json!({"surface": "claude-code"}))
        .send()
        .await
        .expect("sort request failed");
    assert_eq!(resp.status().as_u16(), 200);
    let body: serde_json::Value = resp.json().await.expect("JSON body");
    assert_eq!(body["rungs"], before["shipped_rungs"], "{body}");
    let after = get_ladder("?surface=claude-code").await;
    assert_eq!(after["customised"], false, "{after}");
    assert_eq!(after["climbs"], true, "{after}");
}

#[tokio::test]
async fn thread_ladder_serves_other_installed_backends_on_a_common_reference() {
    let pool = sqlx::PgPool::connect(&crate::support::db_url())
        .await
        .unwrap();
    let thread = uuid::Uuid::new_v4();
    crate::support::seed_cc_thread_summary(&pool, thread, "idle").await;
    let ladder = get_ladder(&format!("?thread_id={thread}")).await;
    let other = ladder["other_backend_ladders"]
        .as_array()
        .expect("alternative ladders");
    let mut installed = Vec::new();
    for (agent, key, binary) in [
        (
            lucidos_engine::runtime::CodingAgent::ClaudeCode,
            "coding_agent_claude_path",
            "claude",
        ),
        (
            lucidos_engine::runtime::CodingAgent::Codex,
            "coding_agent_codex_path",
            "codex",
        ),
    ] {
        let path = lucidos_engine::core::preferences::read_pref_optional(&pool, key).await;
        if lucidos_engine::runtime::binary_probe::detect_cli_binary(
            binary,
            std::ffi::OsString::from(binary),
            path.as_deref(),
            key,
        )
        .valid
        {
            installed.push(agent);
        }
    }
    let expected = installed
        .iter()
        .filter(|a| serde_json::to_value(a).unwrap() != ladder["coding_agent"])
        .count();
    assert_eq!(other.len(), expected, "{ladder}");
    for alternative in other {
        assert_ne!(alternative["coding_agent"], ladder["coding_agent"]);
        assert_eq!(alternative["reference"], ladder["reference"]);
    }
}

#[tokio::test]
async fn setting_an_unknown_ladder_default_is_refused() {
    let before = get_ladder("?surface=codex").await;
    let response = user_client()
        .await
        .post(format!("{}/api/v1/intelligence-ladder/default", base_url()))
        .json(&json!({"surface": "codex", "model": "unknown-model", "effort": "medium"}))
        .send()
        .await
        .expect("default request failed");
    assert_eq!(response.status().as_u16(), 400);
    assert_eq!(get_ladder("?surface=codex").await, before);
}
