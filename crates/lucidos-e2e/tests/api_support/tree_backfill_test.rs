use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::support::{base_url, http_client, local_process_client, user_client};

async fn backfill() -> Value {
    let resp = http_client()
        .get(format!("{}/api/v1/memory/tree-backfill", base_url()))
        .send()
        .await
        .expect("tree-backfill request failed");
    assert_eq!(resp.status(), 200);
    resp.json().await.expect("Invalid JSON")
}

fn assert_off(body: &Value) {
    assert_eq!(body["state"], "off", "{body}");
    assert!(body["started"].is_boolean(), "{body}");
}

async fn set_memory_module(value: &str) {
    let resp = user_client()
        .await
        .put(format!(
            "{}/api/v1/preferences?key=memory_module",
            base_url()
        ))
        .json(&json!({ "value": value }))
        .send()
        .await
        .expect("preference write failed");
    assert!(
        resp.status().is_success(),
        "memory_module={value}: {}",
        resp.status()
    );
}

#[tokio::test]
async fn the_estimate_prices_a_backfill_before_anything_is_spent() {
    let resp = http_client()
        .get(format!(
            "{}/api/v1/memory/tree-backfill/estimate",
            base_url()
        ))
        .send()
        .await
        .expect("estimate request failed");
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.expect("Invalid JSON");
    for field in ["calls", "usable_secs", "complete_secs", "daily_calls"] {
        let low = body[field]["low"]
            .as_u64()
            .unwrap_or_else(|| panic!("{field}.low: {body}"));
        let high = body[field]["high"]
            .as_u64()
            .unwrap_or_else(|| panic!("{field}.high: {body}"));
        assert!(low <= high, "{field}: {low} > {high}");
    }
    let costs = body["costs"].as_array().expect("costs");
    let hydrogen = costs
        .iter()
        .find(|c| c["model"] == "gemini-4-hydrogen")
        .expect("a compactor model is priced");
    let by_effort = hydrogen["by_effort"].as_array().expect("by_effort");
    let low_row = by_effort
        .iter()
        .find(|e| e["effort"] == "low")
        .expect("a low-tier row");
    let low_usd = low_row["backfill_usd"]["low"].as_f64().unwrap();
    let high_usd = low_row["backfill_usd"]["high"].as_f64().unwrap();
    assert!(low_usd <= high_usd);
    let central = low_row["backfill_usd_central"].as_f64().unwrap();
    assert!((low_usd..=high_usd).contains(&central), "{low_row}");

    let row = |effort: &str| {
        by_effort
            .iter()
            .find(|e| e["effort"] == effort)
            .unwrap_or_else(|| panic!("a {effort}-tier row: {by_effort:?}"))
    };
    assert!(
        row("high")["backfill_usd"]["high"].as_f64().unwrap() >= high_usd,
        "a higher reasoning tier must not cost less: {by_effort:?}"
    );
    for effort in ["low", "medium", "high"] {
        for field in ["usable_secs", "complete_secs"] {
            let bounds = &row(effort)[field];
            let (low, high) = (bounds["low"].as_u64(), bounds["high"].as_u64());
            assert!(low <= high, "{effort} {field}: {bounds}");
        }
    }
    let central = |effort: &str| row(effort)["backfill_usd_central"].as_f64().unwrap();
    if central("low") > 0.0 {
        assert!(central("medium") > central("low"), "{by_effort:?}");
    }
    let complete_high = |effort: &str| row(effort)["complete_secs"]["high"].as_u64().unwrap();
    assert!(
        complete_high("medium") >= complete_high("low"),
        "{by_effort:?}"
    );

    let turn_calls = &body["turn_calls"];
    let (calls_low, calls_high) = (
        turn_calls["low"].as_f64().unwrap(),
        turn_calls["high"].as_f64().unwrap(),
    );
    assert!(0.0 < calls_low && calls_low <= calls_high, "{body}");
    let turn = &row("low")["turn_usd"];
    let (turn_low, turn_high) = (
        turn["low"].as_f64().unwrap(),
        turn["high"].as_f64().unwrap(),
    );
    let turn_central = row("low")["turn_usd_central"].as_f64().unwrap();
    assert!(0.0 < turn_low && turn_low <= turn_high, "{by_effort:?}");
    assert!(
        (turn_low..=turn_high).contains(&turn_central),
        "{by_effort:?}"
    );
}

#[tokio::test]
async fn the_backfill_read_follows_the_module_to_ready() {
    set_memory_module("classic").await;
    assert_off(&backfill().await);

    set_memory_module("tree").await;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let body = backfill().await;
        match body["state"].as_str() {
            Some("ready") => break,
            Some("running") => {
                let done = body["progress"]["done"].as_u64().expect("done");
                let total = body["progress"]["total"].as_u64().expect("total");
                assert!(done <= total, "{body}");
                assert!(body["progress"]["waiting_for_model"].is_boolean(), "{body}");
            }
            _ => panic!("Tree is chosen, so the read is running or ready: {body}"),
        }
        assert!(
            Instant::now() < deadline,
            "the backfill never finished: {body}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    set_memory_module("classic").await;
    assert_off(&backfill().await);
}

async fn get_json(path: &str) -> (u16, Value) {
    let resp = http_client()
        .get(format!("{}/api/v1{path}", base_url()))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{path}: {e}"));
    let status = resp.status().as_u16();
    (status, resp.json().await.expect("Invalid JSON"))
}

#[tokio::test]
async fn the_tree_browser_reads_a_top_and_the_threads_with_trees() {
    let (status, top) = get_json("/memory/tree").await;
    assert_eq!(status, 200, "{top}");
    assert!(top["entries"].is_u64(), "{top}");
    for line in top["lines"].as_array().expect("lines") {
        assert!(line["id"].as_str().unwrap().starts_with("w/"), "{line}");
        assert!(line["text"].is_string(), "{line}");
    }

    let (status, page) = get_json("/memory/tree/threads?limit=5").await;
    assert_eq!(status, 200, "{page}");
    let threads = page["threads"].as_array().expect("threads");
    assert!(threads.len() <= 5);
    assert!(
        page["total"].as_u64().unwrap() >= threads.len() as u64,
        "{page}"
    );
    assert!(page["has_more"].is_boolean(), "{page}");

    if let Some(thread) = threads.first() {
        let id = thread["thread_id"].as_str().expect("thread_id");
        assert!(thread["summarised"].is_u64(), "{thread}");
        let (status, top) = get_json(&format!("/memory/tree?thread={id}")).await;
        assert_eq!(status, 200, "{top}");
        for line in top["lines"].as_array().expect("lines") {
            assert!(line["id"].as_str().unwrap().starts_with(id), "{line}");
        }
    }

    let (status, body) = get_json(&format!("/memory/tree?thread={}", uuid::Uuid::new_v4())).await;
    assert_eq!(status, 400, "an unknown thread is refused: {body}");
}

#[tokio::test]
async fn raising_the_cap_of_an_uncapped_backfill_is_refused() {
    let resp = user_client()
        .await
        .post(format!("{}/api/v1/memory/tree-backfill/cap", base_url()))
        .json(&json!({ "from_cap_usd": 0.0 }))
        .send()
        .await
        .expect("cap request failed");
    assert_eq!(resp.status(), 409);
    let body: Value = resp.json().await.expect("Invalid JSON");
    assert!(
        body["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{body}"
    );
}

async fn allow_unpriced(client: reqwest::Client) -> (u16, Value) {
    let resp = client
        .post(format!(
            "{}/api/v1/memory/tree-backfill/unpriced-model",
            base_url()
        ))
        .json(&json!({ "model": "my-local-model" }))
        .send()
        .await
        .expect("unpriced-model request failed");
    let status = resp.status().as_u16();
    (status, resp.json().await.expect("Invalid JSON"))
}

#[tokio::test]
async fn only_the_owner_answers_an_unpriced_pause_and_only_while_it_lasts() {
    let (status, body) = allow_unpriced(local_process_client()).await;
    assert_eq!(status, 403, "{body}");

    let (status, body) = allow_unpriced(user_client().await).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["reason"], "not-paused", "{body}");
}
