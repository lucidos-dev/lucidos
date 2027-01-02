use crate::support::{
    base_url, count_events_of_type, db_url, git, git_in, http_client, insert_session_started,
    local_process_client, seed_cc_thread_summary, seed_chat_thread_summary, unique_marker,
    user_client, workspace_path,
};
use lucidos_engine::core::prefs;
use lucidos_engine::engine::handoff_state::HANDOFF_OFFER_TOKENS;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

static KEEP_ALIVE_MODE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// INVARIANT: Hold across every fixture `git worktree` add and remove. Two at
/// once can read each other's half-written admin folder and fail.
static WORKTREE_ADMIN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn worktree_admin() -> std::sync::MutexGuard<'static, ()> {
    WORKTREE_ADMIN.lock().unwrap_or_else(|e| e.into_inner())
}

async fn set_keep_alive_mode(client: &reqwest::Client, mode: Option<&str>) {
    let url = format!(
        "{}/api/v1/preferences?key={}",
        base_url(),
        prefs::CACHE_KEEP_ALIVE_MODE.key()
    );
    let body: Value = match mode {
        Some(value) => client.put(url).json(&json!({ "value": value })).send(),
        None => client.delete(url).send(),
    }
    .await
    .expect("keep-alive mode write failed")
    .json()
    .await
    .expect("keep-alive mode reply is not JSON");
    let unset = mode.is_none()
        && body["error"]
            .as_str()
            .is_some_and(|e| e.ends_with("not found"));
    assert!(body["success"] == true || unset, "{body}");
}

async fn connect() -> sqlx::PgPool {
    sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database")
}

async fn insert_capture(pool: &sqlx::PgPool, thread_id: Uuid, payload: serde_json::Value) {
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES ($1, 'ContextCaptured', $2, $3, 'thread', $3::text)",
    )
    .bind(Uuid::new_v4())
    .bind(payload)
    .bind(thread_id)
    .execute(pool)
    .await
    .expect("insert ContextCaptured failed");
}

async fn get_context(client: &reqwest::Client, thread_id: Uuid) -> serde_json::Value {
    let resp = client
        .get(format!(
            "{}/api/v1/threads/{}/context",
            base_url(),
            thread_id
        ))
        .send()
        .await
        .expect("context request failed");
    assert_eq!(resp.status().as_u16(), 200, "context route must answer 200");
    resp.json().await.expect("context response was not JSON")
}

async fn post_successor(
    client: &reqwest::Client,
    thread_id: Uuid,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    let resp = client
        .post(format!(
            "{}/api/v1/threads/{}/successor",
            base_url(),
            thread_id
        ))
        .json(&body)
        .send()
        .await
        .expect("successor request failed");
    let status = resp.status().as_u16();
    let text = resp.text().await.expect("read body failed");
    let body = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
    (status, body)
}

async fn post_continue(
    client: &reqwest::Client,
    thread_id: Uuid,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    let resp = client
        .post(format!(
            "{}/api/v1/threads/{}/successor-offer/continue",
            base_url(),
            thread_id
        ))
        .json(&body)
        .send()
        .await
        .expect("continue request failed");
    let status = resp.status().as_u16();
    let text = resp.text().await.expect("read body failed");
    let body = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
    (status, body)
}

async fn handoff_payload(pool: &sqlx::PgPool, thread_id: Uuid) -> Option<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT payload FROM events \
         WHERE thread_id = $1 AND event_type = 'SessionHandedOff' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .expect("read the handoff")
}

async fn successor_session_input(pool: &sqlx::PgPool, thread_id: Uuid) -> Option<Value> {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let text: Option<Value> = sqlx::query_scalar(
            "SELECT payload FROM events \
             WHERE thread_id = $1 AND event_type = 'MessageReceived' \
               AND sequence > (SELECT MAX(sequence) FROM events \
                     WHERE thread_id = $1 AND event_type = 'SessionHandedOff') \
             ORDER BY sequence LIMIT 1",
        )
        .bind(thread_id)
        .fetch_optional(pool)
        .await
        .expect("read the successor session's first message");
        if text.is_some() || std::time::Instant::now() >= deadline {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn successor_threads_of(pool: &sqlx::PgPool, thread_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM thread_summaries WHERE successor_of = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .expect("count legacy successor threads")
}

fn head_of(worktree: &std::path::Path) -> String {
    String::from_utf8(git_in(worktree, &["rev-parse", "HEAD"]).stdout)
        .expect("a sha is utf-8")
        .trim()
        .to_string()
}

async fn delete_thread_rows(pool: &sqlx::PgPool, thread_id: Uuid) {
    sqlx::query("DELETE FROM events WHERE thread_id = $1")
        .bind(thread_id)
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .execute(pool)
        .await
        .ok();
}

struct WorktreeThread {
    thread_id: Uuid,
    branch: String,
    worktree: PathBuf,
    _tmp: tempfile::TempDir,
}

impl WorktreeThread {
    async fn seed(pool: &sqlx::PgPool, label: &str) -> Self {
        let thread_id = Uuid::new_v4();
        let branch = format!("claude-code/{}", unique_marker(label));
        let tmp = tempfile::tempdir().expect("tempdir");
        let worktree = tmp.path().join("wt");
        {
            let _admin = worktree_admin();
            git(&[
                "worktree",
                "add",
                worktree.to_str().unwrap(),
                "-b",
                &branch,
                "main",
            ]);
        }
        std::fs::write(worktree.join("successor-e2e.txt"), "carried work\n").unwrap();
        git_in(&worktree, &["add", "successor-e2e.txt"]);
        git_in(&worktree, &["commit", "-q", "-m", "e2e: work to carry"]);

        seed_cc_thread_summary(pool, thread_id, "idle").await;
        insert_session_started(pool, thread_id, &branch).await;
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
             VALUES ($1, 'CodingAgentIdled', $2, $3, 'thread', $3::text)",
        )
        .bind(Uuid::new_v4())
        .bind(json!({
            "worktree_path": worktree.to_str().unwrap(),
            "has_changes": false,
        }))
        .bind(thread_id)
        .execute(pool)
        .await
        .expect("insert CodingAgentIdled failed");

        Self {
            thread_id,
            branch,
            worktree,
            _tmp: tmp,
        }
    }

    /// INVARIANT: Call before the fixture drops. A session still starting
    /// would build the removed worktree again, from the engine's own checkout.
    async fn finish(&self, client: &reqwest::Client, pool: &sqlx::PgPool) {
        settle_sessions(client, pool, self.thread_id).await;
        client
            .post(format!("{}/api/v1/threads/archive", base_url()))
            .json(&json!({ "thread_id": self.thread_id.to_string() }))
            .send()
            .await
            .ok();
    }
}

/// Settled: every message has a turn end after it, and every handoff has the
/// successor's message after it. The old turn can end after the handoff.
///
/// A real agent may park on a permission card, so a started turn is stopped.
/// Only a started one: its worktree setup is over.
async fn settle_sessions(client: &reqwest::Client, pool: &sqlx::PgPool, thread_id: Uuid) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let unsettled: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events input \
              WHERE input.thread_id = $1 \
                AND input.event_type IN ('MessageReceived', 'SessionHandedOff') \
                AND NOT EXISTS ( \
                    SELECT 1 FROM events later \
                     WHERE later.thread_id = $1 AND later.sequence > input.sequence \
                       AND CASE input.event_type \
                           WHEN 'SessionHandedOff' THEN later.event_type = 'MessageReceived' \
                           ELSE later.event_type IN ('CodingAgentIdled', 'ResponseFailed', \
                               'ResponseAborted', 'ResponseCanceled') \
                           END)",
        )
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .expect("count unsettled session inputs");
        if unsettled == 0 {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "thread {thread_id} still has a session starting or running"
        );
        let started: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM events \
              WHERE thread_id = $1 AND event_type = 'SessionStarted' \
                AND sequence > (SELECT MAX(sequence) FROM events \
                    WHERE thread_id = $1 AND event_type = 'MessageReceived'))",
        )
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .expect("read whether the turn started");
        if started {
            client
                .post(format!(
                    "{}/api/v1/claude-code/stop?thread_id={thread_id}",
                    base_url()
                ))
                .send()
                .await
                .expect("stop request failed");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

impl Drop for WorktreeThread {
    fn drop(&mut self) {
        let ws = workspace_path();
        let _admin = worktree_admin();
        std::process::Command::new("git")
            .args(["worktree", "remove", "--force"])
            .arg(&self.worktree)
            .current_dir(&ws)
            .output()
            .ok();
        std::process::Command::new("git")
            .args(["branch", "-D", &self.branch])
            .current_dir(&ws)
            .output()
            .ok();
    }
}

async fn insert_settings(pool: &sqlx::PgPool, thread_id: Uuid, model: &str, effort: &str) {
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES ($1, 'CodingAgentSettingsChanged', $2, $3, 'thread', $3::text)",
    )
    .bind(Uuid::new_v4())
    .bind(json!({"model": model, "reasoning_effort": effort, "coding_agent": "claude-code"}))
    .bind(thread_id)
    .execute(pool)
    .await
    .expect("insert CodingAgentSettingsChanged failed");
}

#[tokio::test]
async fn context_reports_the_latest_main_session_capture() {
    let client = user_client().await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    insert_settings(&pool, thread_id, "claude-opus-5-5", "high").await;
    let implementer = json!({
        "coding_agent": "claude-code",
        "model": "claude-opus-5-5",
        "reasoning_effort": "high",
    });

    let empty = get_context(&client, thread_id).await;

    let offer_size = HANDOFF_OFFER_TOKENS + 1;
    let grown_size = offer_size + 1;
    insert_capture(
        &pool,
        thread_id,
        json!({"usage": {"input_tokens": offer_size, "output_tokens": 1}}),
    )
    .await;
    insert_capture(
        &pool,
        thread_id,
        json!({"usage": {"input_tokens": grown_size}, "parent_tool_use_id": "toolu_e2e"}),
    )
    .await;
    let offered = get_context(&client, thread_id).await;

    insert_capture(
        &pool,
        thread_id,
        json!({"usage": {"input_tokens": grown_size, "output_tokens": 1}}),
    )
    .await;
    let grown = get_context(&client, thread_id).await;

    delete_thread_rows(&pool, thread_id).await;

    assert_eq!(
        empty,
        json!({"input_tokens": null, "can_hand_off": true, "offer": false, "applied": false, "implementer": implementer}),
        "a thread with no captures has no size"
    );
    assert_eq!(
        offered,
        json!({"input_tokens": offer_size, "can_hand_off": true, "offer": true, "applied": false, "implementer": implementer}),
        "the later sub-agent capture must not count"
    );
    assert_eq!(
        grown,
        json!({"input_tokens": grown_size, "can_hand_off": true, "offer": true, "applied": false, "implementer": implementer}),
        "a newer main-session capture is the size"
    );
}

#[tokio::test]
async fn context_names_the_effort_in_force_not_a_pick() {
    let client = user_client().await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    insert_settings(&pool, thread_id, "claude-opus-5-5", "medium").await;
    insert_capture(
        &pool,
        thread_id,
        json!({"usage": {"input_tokens": 1000, "output_tokens": 1}, "reasoning_effort": "medium"}),
    )
    .await;
    insert_settings(&pool, thread_id, "claude-opus-5-5", "xhigh").await;

    let context = get_context(&client, thread_id).await;
    delete_thread_rows(&pool, thread_id).await;

    assert_eq!(
        context["implementer"]["reasoning_effort"], "medium",
        "{context}"
    );
}

#[tokio::test]
async fn switch_estimate_warns_only_when_the_switch_rewrites_a_warm_cache() {
    let client = user_client().await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    insert_settings(&pool, thread_id, "claude-opus-5-5", "medium").await;
    insert_capture(
        &pool,
        thread_id,
        json!({
            "model": "claude-opus-5-5",
            "usage": {"input_tokens": 200_000, "cache_creation_tokens": 1000, "cache_creation_1h_tokens": 0},
        }),
    )
    .await;
    let estimate = |query: &'static str| {
        let (client, thread) = (client.clone(), thread_id);
        async move {
            let resp = client
                .get(format!(
                    "{}/api/v1/threads/{}/switch-estimate?{query}",
                    base_url(),
                    thread
                ))
                .send()
                .await
                .expect("switch-estimate request failed");
            assert_eq!(resp.status().as_u16(), 200);
            resp.json::<serde_json::Value>().await.expect("not JSON")
        }
    };

    let switched = estimate("model=claude-fable-5-1&effort=medium").await;
    let same = estimate("model=claude-opus-5-5&effort=medium").await;
    let unknown = client
        .get(format!(
            "{}/api/v1/threads/{}/switch-estimate",
            base_url(),
            Uuid::new_v4()
        ))
        .send()
        .await
        .expect("switch-estimate request failed");
    delete_thread_rows(&pool, thread_id).await;

    assert_eq!(switched["context_tokens"], 200_000);
    assert_eq!(switched["rebuilds_cache"], "yes");
    assert!(switched["extra_cost_usd"].as_f64().unwrap() > 0.0);
    assert_eq!(same["rebuilds_cache"], "no", "the same pair is a no-op");
    assert_eq!(unknown.status().as_u16(), 404);
}

#[tokio::test]
async fn cache_warmth_counts_down_a_fresh_cache_write() {
    let _mode = KEEP_ALIVE_MODE.lock().await;
    let client = user_client().await;
    set_keep_alive_mode(&client, None).await;
    let pool = connect().await;
    let warm = Uuid::new_v4();
    let silent = Uuid::new_v4();
    let unsplit = Uuid::new_v4();
    let read_only = Uuid::new_v4();
    seed_cc_thread_summary(&pool, read_only, "idle").await;
    insert_capture(
        &pool,
        read_only,
        json!({
            "model": "claude-opus-5-5",
            "usage": {"input_tokens": 1000, "cache_read_tokens": 900, "cache_creation_tokens": 0},
        }),
    )
    .await;
    seed_cc_thread_summary(&pool, warm, "idle").await;
    seed_cc_thread_summary(&pool, silent, "idle").await;
    seed_cc_thread_summary(&pool, unsplit, "idle").await;
    insert_capture(
        &pool,
        unsplit,
        json!({
            "model": "claude-opus-5-5",
            "usage": {"input_tokens": 1000, "cache_creation_tokens": 1000},
        }),
    )
    .await;
    insert_capture(
        &pool,
        warm,
        json!({
            "model": "claude-opus-5-5",
            "usage": {"input_tokens": 1000, "cache_creation_tokens": 1000, "cache_creation_1h_tokens": 0},
        }),
    )
    .await;
    let warmth = |thread: Uuid| {
        let client = client.clone();
        async move {
            client
                .get(format!(
                    "{}/api/v1/threads/{thread}/cache-warmth",
                    base_url()
                ))
                .send()
                .await
                .expect("cache-warmth request failed")
        }
    };
    let fresh = warmth(warm).await;
    let fresh_status = fresh.status().as_u16();
    let fresh_body = fresh.json::<serde_json::Value>().await.expect("not JSON");
    let cold = warmth(silent)
        .await
        .json::<serde_json::Value>()
        .await
        .expect("not JSON");
    let lifetime_unknown = warmth(unsplit)
        .await
        .json::<serde_json::Value>()
        .await
        .expect("not JSON");
    let reads_no_write = warmth(read_only)
        .await
        .json::<serde_json::Value>()
        .await
        .expect("not JSON");
    let unknown = warmth(Uuid::new_v4()).await;
    delete_thread_rows(&pool, read_only).await;
    delete_thread_rows(&pool, warm).await;
    delete_thread_rows(&pool, silent).await;
    delete_thread_rows(&pool, unsplit).await;

    assert_eq!(fresh_status, 200);
    assert_eq!(fresh_body["warmth"], "warm");
    let left = fresh_body["remaining_secs"].as_i64().expect("a number");
    assert!(
        (200..=300).contains(&left),
        "a fresh 5-minute write: {left}"
    );
    assert_eq!(
        fresh_body["ttl"],
        json!({"lifetime": "5m", "evidence": "reported"}),
        "a warm cache names the lifetime it was measured on, and what says so"
    );
    assert_eq!(
        fresh_body["keep_alive"],
        json!({"state": "not_kept", "reason": "off"}),
        "the keep-alive is off by default"
    );
    assert_eq!(cold["warmth"], "cold");
    assert!(cold["remaining_secs"].is_null(), "no call, no warmth");
    assert_eq!(lifetime_unknown["warmth"], "unknown");
    assert!(lifetime_unknown["remaining_secs"].is_null());
    assert!(
        lifetime_unknown["ttl"].is_null(),
        "no evidence, no lifetime"
    );
    assert_eq!(
        lifetime_unknown["keep_alive"],
        json!({"state": "not_kept", "reason": "off"}),
        "an unknown lifetime still says what the keep-alive does"
    );
    assert_eq!(
        reads_no_write, lifetime_unknown,
        "cache reads with no reported write are unknown, never cold"
    );
    assert!(
        cold["keep_alive"].is_null(),
        "a cold cache has no keep-alive"
    );
    assert_eq!(unknown.status().as_u16(), 404);
}

#[tokio::test]
async fn the_keep_alive_switch_is_recorded_under_the_device() {
    let _mode = KEEP_ALIVE_MODE.lock().await;
    let client = user_client().await;
    set_keep_alive_mode(&client, Some("on")).await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "waiting_for_user_answer").await;
    let switch = |client: reqwest::Client, state: &'static str| async move {
        client
            .post(format!(
                "{}/api/v1/threads/{thread_id}/cache-keep-alive",
                base_url()
            ))
            .json(&json!({ "state": state }))
            .send()
            .await
            .expect("cache-keep-alive request failed")
            .status()
            .as_u16()
    };
    let off_at = || async {
        sqlx::query_scalar::<_, bool>(
            "SELECT cache_keep_alive_off_at IS NOT NULL FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .expect("read the switch")
    };

    let refused = switch(http_client(), "off").await;
    let after_refusal = count_events_of_type(&pool, thread_id, "CacheKeepAliveTurnedOff").await;
    let turned_off = switch(client.clone(), "off").await;
    let actor: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload->'actor' FROM events \
          WHERE thread_id = $1 AND event_type = 'CacheKeepAliveTurnedOff'",
    )
    .bind(thread_id)
    .fetch_optional(&pool)
    .await
    .expect("read the switch event");
    let off = off_at().await;
    let card_state: Option<String> = sqlx::query_scalar(
        "SELECT cache_keep_alive_status->>'state' FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .expect("read the keep-alive status");
    let turned_on = switch(client.clone(), "on").await;
    let on = off_at().await;
    let bad = switch(client.clone(), "later").await;
    set_keep_alive_mode(&client, None).await;
    delete_thread_rows(&pool, thread_id).await;

    assert_eq!(refused, 401, "a caller with no actor");
    assert_eq!(after_refusal, 0, "a refusal records nothing");
    assert_eq!(turned_off, 204);
    assert!(
        actor.is_some_and(|a| !a.is_null()),
        "the switch names who turned it off"
    );
    assert!(off, "the column projects the event");
    assert_eq!(
        card_state.as_deref(),
        Some("turned_off"),
        "the status follows the click, not the next tick"
    );
    assert_eq!(turned_on, 204);
    assert!(!on, "on clears it");
    assert_eq!(bad, 400);
}

#[tokio::test]
async fn a_cold_continue_starts_a_successor_session_in_the_same_thread() {
    let client = user_client().await;
    let pool = connect().await;
    let old = WorktreeThread::seed(&pool, "successor-composer").await;
    insert_capture(
        &pool,
        old.thread_id,
        json!({"usage": {"input_tokens": HANDOFF_OFFER_TOKENS + 1, "output_tokens": 1}}),
    )
    .await;
    let head = head_of(&old.worktree);

    let (status, body) = post_continue(
        &client,
        old.thread_id,
        json!({"message": "Say exactly: \"successor-ok\""}),
    )
    .await;
    let handoff = handoff_payload(&pool, old.thread_id).await;
    let input = successor_session_input(&pool, old.thread_id).await;
    let spawned = count_events_of_type(&pool, old.thread_id, "SuccessorThreadSpawned").await;
    let threads = successor_threads_of(&pool, old.thread_id).await;
    let head_after = head_of(&old.worktree);
    old.finish(&client, &pool).await;

    assert_eq!(status, 200, "the handoff must succeed: {body}");
    assert_eq!(body["path"], "brief", "an unwritten cache is cold: {body}");
    assert_eq!(body["starts"], "now", "{body}");
    assert!(body.get("successor_thread_id").is_none(), "{body}");
    assert_eq!((spawned, threads), (0, 0), "a handoff creates no thread");
    assert_eq!(head_after, head, "a handoff moves no branch");
    let handoff = handoff.expect("the handoff is recorded before the reply");
    assert_eq!(handoff["opening"], "brief", "{handoff}");
    let message = handoff["message"].as_str().expect("a message");
    assert!(
        message.contains(&format!(
            "lucidos events query --thread-id {}",
            old.thread_id
        )) && !message.contains("successor-ok"),
        "the brief leaves the request to the first message: {message}"
    );
    assert_eq!(
        handoff["request"]["message"], "Say exactly: \"successor-ok\"",
        "{handoff}"
    );
    let input = input.expect("the successor session starts in the same thread");
    assert_eq!(input["text"], "Say exactly: \"successor-ok\"", "{input}");
    assert_eq!(
        input["mode"], "human",
        "the request starts the session as the user's own message: {input}"
    );
}

#[tokio::test]
async fn successor_runs_on_the_implementer_it_was_handed() {
    let client = user_client().await;
    let pool = connect().await;
    let old = WorktreeThread::seed(&pool, "successor-implementer").await;
    insert_settings(&pool, old.thread_id, "claude-opus-5-5", "high").await;

    let (status, body) = post_continue(
        &client,
        old.thread_id,
        json!({
            "message": "Say exactly: \"successor-ok\"",
            "coding_agent_model": "sonnet",
            "reasoning_effort": "medium",
        }),
    )
    .await;
    let handoff = handoff_payload(&pool, old.thread_id).await;
    old.finish(&client, &pool).await;
    assert_eq!(status, 200, "the handoff must succeed: {body}");
    assert_eq!(
        body["implementer"],
        json!({"coding_agent": "claude-code", "model": "sonnet", "reasoning_effort": "medium"}),
        "the reply names what the successor runs on: {body}"
    );
    let handoff = handoff.expect("the handoff is recorded before the reply");
    assert_eq!(handoff["coding_agent"], "claude-code", "{handoff}");
    assert_eq!(handoff["coding_agent_model"], "sonnet", "{handoff}");
    assert_eq!(handoff["reasoning_effort"], "medium", "{handoff}");
}

#[tokio::test]
async fn successor_keeps_the_context_variant_of_its_model() {
    let client = user_client().await;
    let pool = connect().await;
    let old = WorktreeThread::seed(&pool, "successor-context-variant").await;
    insert_settings(&pool, old.thread_id, "claude-opus-5-5[1m]", "high").await;

    let (status, body) = post_continue(
        &client,
        old.thread_id,
        json!({
            "message": "Say exactly: \"successor-ok\"",
            "coding_agent_model": "claude-opus-5-5",
            "reasoning_effort": "medium",
        }),
    )
    .await;
    let handoff_model = handoff_payload(&pool, old.thread_id)
        .await
        .and_then(|handoff| handoff["coding_agent_model"].as_str().map(str::to_string));
    old.finish(&client, &pool).await;
    assert_eq!(status, 200, "the handoff must succeed: {body}");
    assert_eq!(
        body["implementer"],
        json!({"coding_agent": "claude-code", "model": "claude-opus-5-5[1m]", "reasoning_effort": "medium"}),
        "the successor keeps the old model's exact id: {body}"
    );
    assert_eq!(handoff_model.as_deref(), Some("claude-opus-5-5[1m]"));
}

#[tokio::test]
async fn successor_refuses_an_implementer_the_backend_lacks() {
    let client = user_client().await;
    let pool = connect().await;
    let old = WorktreeThread::seed(&pool, "successor-bad-implementer").await;

    let (status, body) = post_continue(
        &client,
        old.thread_id,
        json!({"message": "carry on", "coding_agent": "codex", "coding_agent_model": "sonnet"}),
    )
    .await;
    let handed_off = count_events_of_type(&pool, old.thread_id, "SessionHandedOff").await;
    old.finish(&client, &pool).await;
    delete_thread_rows(&pool, old.thread_id).await;

    assert_eq!(status, 400, "an unoffered model must refuse: {body}");
    assert_eq!(body["reason"], "implementer-not-offered", "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("gpt-6.2-sol")),
        "the refusal lists the offered models: {body}"
    );
    assert_eq!(handed_off, 0, "a refused handoff records nothing");
}

#[tokio::test]
async fn a_warm_continue_refuses_an_unoffered_implementer_before_the_narrative_turn() {
    let client = user_client().await;
    let pool = connect().await;
    let old = WorktreeThread::seed(&pool, "successor-warm-bad-implementer").await;
    insert_capture(
        &pool,
        old.thread_id,
        json!({
            "model": "claude-opus-5-5",
            "usage": {
                "input_tokens": HANDOFF_OFFER_TOKENS + 1,
                "cache_creation_tokens": HANDOFF_OFFER_TOKENS + 1,
                "cache_creation_1h_tokens": 0,
            },
        }),
    )
    .await;
    let messages_before = count_events_of_type(&pool, old.thread_id, "MessageReceived").await;

    let (status, body) = post_continue(
        &client,
        old.thread_id,
        json!({"message": "carry on", "coding_agent": "codex", "coding_agent_model": "sonnet"}),
    )
    .await;
    let requested = count_events_of_type(&pool, old.thread_id, "SuccessorRequested").await;
    let messages = count_events_of_type(&pool, old.thread_id, "MessageReceived").await;
    old.finish(&client, &pool).await;
    delete_thread_rows(&pool, old.thread_id).await;

    assert_eq!(status, 400, "an unoffered model must refuse: {body}");
    assert_eq!(body["reason"], "implementer-not-offered", "{body}");
    assert_eq!(requested, 0, "a refused Continue records no request");
    assert_eq!(
        messages, messages_before,
        "a refused Continue wakes nothing"
    );
}

#[tokio::test]
async fn a_warm_continue_asks_the_old_agent_for_its_narrative() {
    let client = user_client().await;
    let pool = connect().await;
    let old = WorktreeThread::seed(&pool, "successor-warm-narrative").await;
    insert_capture(
        &pool,
        old.thread_id,
        json!({
            "model": "claude-opus-5-5",
            "usage": {
                "input_tokens": HANDOFF_OFFER_TOKENS + 1,
                "cache_creation_tokens": HANDOFF_OFFER_TOKENS + 1,
                "cache_creation_1h_tokens": 0,
            },
        }),
    )
    .await;
    let messages_before = count_events_of_type(&pool, old.thread_id, "MessageReceived").await;

    let (status, body) =
        post_continue(&client, old.thread_id, json!({"message": "carry on"})).await;
    let requested = count_events_of_type(&pool, old.thread_id, "SuccessorRequested").await;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let messages = loop {
        let messages = count_events_of_type(&pool, old.thread_id, "MessageReceived").await;
        if messages > messages_before || std::time::Instant::now() >= deadline {
            break messages;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    old.finish(&client, &pool).await;
    delete_thread_rows(&pool, old.thread_id).await;

    assert_eq!(status, 200, "a warm Continue must succeed: {body}");
    assert_eq!(
        body["path"], "narrative",
        "a fresh cache write is warm: {body}"
    );
    assert_eq!(requested, 1, "the card's request is recorded");
    assert_eq!(
        messages,
        messages_before + 1,
        "the old agent is asked for its narrative"
    );
}

#[tokio::test]
async fn a_blocked_thread_continues_from_a_brief_even_with_a_warm_cache() {
    let client = user_client().await;
    let pool = connect().await;
    let old = WorktreeThread::seed(&pool, "successor-blocked").await;
    insert_capture(
        &pool,
        old.thread_id,
        json!({
            "model": "claude-opus-5-5",
            "usage": {
                "input_tokens": HANDOFF_OFFER_TOKENS + 1,
                "cache_creation_tokens": HANDOFF_OFFER_TOKENS + 1,
                "cache_creation_1h_tokens": 0,
            },
        }),
    )
    .await;
    insert_event(
        &pool,
        old.thread_id,
        "ResponseFailed",
        json!({
            "error": "This request was blocked by our safety systems.",
            "provider_error": {"code": "misalignment_policy_violation"},
        }),
    )
    .await;
    sqlx::query("UPDATE thread_summaries SET status = 'failed' WHERE thread_id = $1")
        .bind(old.thread_id)
        .execute(&pool)
        .await
        .expect("mark the thread failed");

    let (status, body) =
        post_continue(&client, old.thread_id, json!({"message": "carry on"})).await;
    let requested = count_events_of_type(&pool, old.thread_id, "SuccessorRequested").await;
    let handoff = handoff_payload(&pool, old.thread_id).await;
    old.finish(&client, &pool).await;
    delete_thread_rows(&pool, old.thread_id).await;

    assert_eq!(status, 200, "Continue must succeed: {body}");
    assert_eq!(
        body["path"], "brief",
        "a block outranks a warm cache: {body}"
    );
    assert_eq!(
        requested, 0,
        "no narrative is requested from the blocked session"
    );
    let handoff = handoff.expect("the handoff is recorded before the reply");
    assert_eq!(handoff["opening"], "brief", "{handoff}");
    let message = handoff["message"].as_str().expect("a message");
    assert!(
        message.contains("potentially unintended activity"),
        "the brief names the block: {message}"
    );
}

#[tokio::test]
async fn stay_here_records_the_size_it_declined_at() {
    let client = user_client().await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    insert_capture(
        &pool,
        thread_id,
        json!({"usage": {"input_tokens": HANDOFF_OFFER_TOKENS + 1, "output_tokens": 1}}),
    )
    .await;

    let resp = client
        .post(format!(
            "{}/api/v1/threads/{thread_id}/successor-offer/decline",
            base_url()
        ))
        .send()
        .await
        .expect("decline request failed");
    let status = resp.status().as_u16();
    let declined_at: Option<i64> = sqlx::query_scalar(
        "SELECT (payload->>'input_tokens')::bigint FROM events \
         WHERE thread_id = $1 AND event_type = 'SuccessorOfferDeclined'",
    )
    .bind(thread_id)
    .fetch_optional(&pool)
    .await
    .expect("read the decline");
    delete_thread_rows(&pool, thread_id).await;

    assert_eq!(status, 204, "Stay here must succeed");
    assert_eq!(
        declined_at,
        Some((HANDOFF_OFFER_TOKENS + 1) as i64),
        "the decline carries the size it was made at"
    );
}

#[tokio::test]
async fn stay_here_on_a_working_thread_records_nothing() {
    let client = user_client().await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "active").await;
    insert_capture(
        &pool,
        thread_id,
        json!({"usage": {"input_tokens": HANDOFF_OFFER_TOKENS + 1, "output_tokens": 1}}),
    )
    .await;

    let resp = client
        .post(format!(
            "{}/api/v1/threads/{thread_id}/successor-offer/decline",
            base_url()
        ))
        .send()
        .await
        .expect("decline request failed");
    let status = resp.status().as_u16();
    let declined = count_events_of_type(&pool, thread_id, "SuccessorOfferDeclined").await;
    delete_thread_rows(&pool, thread_id).await;

    assert_eq!(status, 409, "a working thread must refuse");
    assert_eq!(declined, 0, "a refused Stay here records no decision");
}

async fn insert_event(pool: &sqlx::PgPool, thread_id: Uuid, event_type: &str, payload: Value) {
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES ($1, $2, $3, $4, 'thread', $4::text)",
    )
    .bind(Uuid::new_v4())
    .bind(event_type)
    .bind(payload)
    .bind(thread_id)
    .execute(pool)
    .await
    .expect("insert event failed");
}

async fn post_withdraw(client: &reqwest::Client, thread_id: Uuid) -> (u16, Value) {
    let resp = client
        .post(format!(
            "{}/api/v1/threads/{thread_id}/successor/withdraw",
            base_url()
        ))
        .send()
        .await
        .expect("withdraw request failed");
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn return_to_the_old_session_withdraws_the_ceiling_handoff() {
    let client = user_client().await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    insert_capture(
        &pool,
        thread_id,
        json!({"usage": {"input_tokens": 352_000, "output_tokens": 1}, "context_window": 1_000_000}),
    )
    .await;
    let crossing = json!({"context_tokens": 352_000, "ceiling": 300_000, "window": 1_000_000});
    insert_event(&pool, thread_id, "ContextCeilingReached", crossing.clone()).await;
    insert_event(
        &pool,
        thread_id,
        "SessionHandedOff",
        json!({
            "opening": "narrative", "message": "m", "coding_agent": "claude-code",
            "cause": "context-ceiling", "starts": "on-next-input", "crossing": crossing,
        }),
    )
    .await;

    let waiting = get_context(&client, thread_id).await;
    let (status, body) = post_withdraw(&client, thread_id).await;
    let (again, _) = post_withdraw(&client, thread_id).await;
    let withdrawn = count_events_of_type(&pool, thread_id, "SessionHandoffWithdrawn").await;
    let after = get_context(&client, thread_id).await;
    delete_thread_rows(&pool, thread_id).await;

    assert_eq!(
        waiting["ceiling_handoff"]["opening"], "narrative",
        "{waiting}"
    );
    assert_eq!(waiting["ceiling_handoff"]["crossing"], crossing);
    assert_eq!(waiting["ceiling_handoff"]["raises_to"], 452_000);
    assert_eq!(status, 200, "a person's return must succeed: {body}");
    assert_eq!(body["ceiling"], "452k");
    assert_eq!(withdrawn, 1);
    assert_eq!(again, 409, "a second return finds no handoff");
    assert!(after.get("ceiling_handoff").is_none(), "{after}");
}

#[tokio::test]
async fn return_to_the_old_session_needs_a_ceiling_handoff() {
    let client = user_client().await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;

    let (status, body) = post_withdraw(&client, thread_id).await;
    let recorded = count_events_of_type(&pool, thread_id, "SessionHandoffWithdrawn").await;
    delete_thread_rows(&pool, thread_id).await;

    assert_eq!(status, 409, "{body}");
    assert_eq!(body["reason"], "no-ceiling-handoff");
    assert_eq!(recorded, 0);
}

#[tokio::test]
async fn a_dirty_worktree_hands_off_with_its_work() {
    let client = user_client().await;
    let pool = connect().await;
    let old = WorktreeThread::seed(&pool, "successor-dirty").await;
    let uncommitted = old.worktree.join("uncommitted.txt");
    std::fs::write(&uncommitted, "not yet\n").unwrap();

    let (status, body) =
        post_successor(&client, old.thread_id, json!({"narrative": NARRATIVE})).await;
    let handed_off = count_events_of_type(&pool, old.thread_id, "SessionHandedOff").await;
    old.finish(&client, &pool).await;

    assert_eq!(status, 200, "a dirty worktree hands off: {body}");
    assert_eq!(handed_off, 1);
    assert!(uncommitted.exists(), "the handoff keeps uncommitted work");
}

#[tokio::test]
async fn composer_successor_refuses_a_working_thread() {
    let client = user_client().await;
    let pool = connect().await;
    let old = WorktreeThread::seed(&pool, "successor-busy").await;
    seed_cc_thread_summary(&pool, old.thread_id, "running").await;

    let (status, body) =
        post_continue(&client, old.thread_id, json!({"message": "carry on"})).await;
    let handed_off = count_events_of_type(&pool, old.thread_id, "SessionHandedOff").await;
    old.finish(&client, &pool).await;
    delete_thread_rows(&pool, old.thread_id).await;

    assert_eq!(status, 409, "a working thread must refuse: {body}");
    assert_eq!(body["reason"], "thread-busy", "{body}");
    assert_eq!(handed_off, 0, "a refused handoff records nothing");
}

#[tokio::test]
async fn successor_refuses_a_body_with_no_narrative() {
    let client = user_client().await;
    let thread_id = Uuid::new_v4();
    for body in [
        json!({}),
        json!({"message": "next"}),
        json!({"narrative": "   "}),
    ] {
        let (status, reply) = post_successor(&client, thread_id, body.clone()).await;
        assert_eq!(status, 400, "{body} must be refused: {reply}");
        assert_eq!(reply["reason"], "narrative-incomplete", "{reply}");
    }
}

#[tokio::test]
async fn the_narrative_handoff_carries_the_request_recorded_at_the_card() {
    let client = user_client().await;
    let pool = connect().await;
    let old = WorktreeThread::seed(&pool, "successor-pending-request").await;
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES (gen_random_uuid(), 'SuccessorRequested', $1, $2, 'thread', $2::text)",
    )
    .bind(json!({
        "message": "Add a dark-mode toggle",
        "coding_agent_model": "sonnet",
        "actor": {"kind": "device", "device_id": "e2e-device"},
    }))
    .bind(old.thread_id)
    .execute(&pool)
    .await
    .expect("record the request");

    let (status, body) =
        post_successor(&client, old.thread_id, json!({"narrative": NARRATIVE})).await;
    let handoff = handoff_payload(&pool, old.thread_id).await;
    old.finish(&client, &pool).await;

    assert_eq!(status, 200, "the handoff must succeed: {body}");
    assert_eq!(body["implementer"]["model"], "sonnet", "{body}");
    let handoff = handoff.expect("the handoff is recorded before the reply");
    assert_eq!(handoff["opening"], "narrative", "{handoff}");
    let message = handoff["message"].as_str().expect("a message");
    assert!(!message.contains("Add a dark-mode toggle"), "{message}");
    assert_eq!(
        handoff["request"],
        json!({
            "message": "Add a dark-mode toggle",
            "by": {"kind": "device", "device_id": "e2e-device"},
        }),
        "the request starts the successor session as its typist's message: {handoff}"
    );
    assert_eq!(handoff["coding_agent_model"], "sonnet", "{handoff}");
}

#[tokio::test]
async fn default_model_preferences_refuse_withdrawn_models() {
    let client = user_client().await;
    for (key, model) in [
        ("model_claude_code", "claude-sonnet-5"),
        ("model_codex", "gpt-6.1-sol"),
        ("model_copilot", "gpt-6.1-sol"),
        ("model_pi", "gpt-6.1-sol"),
    ] {
        let body: serde_json::Value = client
            .put(format!("{}/api/v1/preferences?key={key}", base_url()))
            .json(&json!({"value": model}))
            .send()
            .await
            .expect("preferences request failed")
            .json()
            .await
            .expect("preferences response was not JSON");
        assert_eq!(body["success"], false, "{key}: {body}");
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|error| error.contains(model)),
            "{key}: {body}"
        );
    }
}

#[tokio::test]
async fn control_refuses_models_and_efforts_the_backend_does_not_offer() {
    let client = user_client().await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    insert_settings(&pool, thread_id, "claude-opus-5-5", "high").await;
    let control = |effort: &str| {
        client
            .post(format!("{}/api/v1/claude-code/control", base_url()))
            .json(&json!({
                "thread_id": thread_id,
                "request": {"subtype": "set_reasoning_effort", "effort": effort},
            }))
            .send()
    };

    for invalid in ["turbo", "  "] {
        let resp = control(invalid).await.expect("control request failed");
        assert_eq!(resp.status().as_u16(), 400, "{invalid:?} must be refused");
        let body: serde_json::Value = resp.json().await.expect("control body was not JSON");
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|e| e.contains("reasoning_effort")),
            "{body}"
        );
    }
    for model in ["claude-sonnet-5", "claude-example-model"] {
        let resp = client
            .post(format!("{}/api/v1/claude-code/control", base_url()))
            .json(&json!({
                "thread_id": thread_id,
                "request": {"subtype": "set_model", "model": model},
            }))
            .send()
            .await
            .expect("control request failed");
        assert_eq!(resp.status().as_u16(), 400, "{model} must be refused");
    }
    assert_eq!(
        count_events_of_type(&pool, thread_id, "CodingAgentSettingsChanged").await,
        1,
        "a refused pick records nothing beyond the seeded setting"
    );

    let resp = control("low").await.expect("control request failed");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "a pick between turns is recorded"
    );
    let pick: Option<(Option<String>, Option<serde_json::Value>)> = sqlx::query_as(
        "SELECT payload->>'reasoning_effort', payload->'actor' FROM events \
         WHERE thread_id = $1 AND event_type = 'CodingAgentSettingsChanged' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(&pool)
    .await
    .expect("read the recorded pick");
    let commands: serde_json::Value = client
        .get(format!(
            "{}/api/v1/claude-code/commands?thread_id={thread_id}",
            base_url()
        ))
        .send()
        .await
        .expect("commands request failed")
        .json()
        .await
        .expect("commands body was not JSON");
    delete_thread_rows(&pool, thread_id).await;
    let (effort, actor) = pick.expect("the pick is a settings event");
    assert_eq!(effort.as_deref(), Some("low"));
    assert!(
        actor.is_some_and(|a| !a.is_null()),
        "the pick names who made it"
    );
    assert_eq!(commands["current_reasoning_effort"], "low", "{commands}");
    assert_eq!(commands["current_model"], "claude-opus-5-5", "{commands}");
}

#[tokio::test]
async fn control_records_a_pending_pick_while_a_turn_runs() {
    let client = user_client().await;
    let pool = connect().await;
    for status in ["running", "waiting_for_user_answer"] {
        let thread_id = Uuid::new_v4();
        seed_cc_thread_summary(&pool, thread_id, status).await;
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
             VALUES ($1, 'CodingAgentSettingsChanged', $2, $3, 'thread', $3::text)",
        )
        .bind(Uuid::new_v4())
        .bind(json!({
            "model": "claude-opus-5-5",
            "reasoning_effort": "medium",
            "coding_agent": "claude-code",
            "request_event_id": Uuid::new_v4().to_string(),
        }))
        .bind(thread_id)
        .execute(&pool)
        .await
        .expect("insert applied CodingAgentSettingsChanged failed");
        let resp = client
            .post(format!("{}/api/v1/claude-code/control", base_url()))
            .json(&json!({
                "thread_id": thread_id,
                "request": {"subtype": "set_model", "model": "claude-sonnet-5-5", "effort": "high"},
            }))
            .send()
            .await
            .expect("control request failed");
        let code = resp.status().as_u16();
        let body: serde_json::Value = resp.json().await.expect("control body was not JSON");
        let commands_running: serde_json::Value = client
            .get(format!(
                "{}/api/v1/claude-code/commands?thread_id={}",
                base_url(),
                thread_id
            ))
            .send()
            .await
            .expect("commands request failed")
            .json()
            .await
            .expect("commands body was not JSON");
        sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
            .bind(thread_id)
            .execute(&pool)
            .await
            .expect("set idle failed");
        let commands_idle: serde_json::Value = client
            .get(format!(
                "{}/api/v1/claude-code/commands?thread_id={}",
                base_url(),
                thread_id
            ))
            .send()
            .await
            .expect("commands request failed")
            .json()
            .await
            .expect("commands body was not JSON");
        let recorded = count_events_of_type(&pool, thread_id, "CodingAgentSettingsChanged").await;
        delete_thread_rows(&pool, thread_id).await;

        assert_eq!(code, 200, "{status}: mid-turn pick must succeed: {body}");
        assert_eq!(recorded, 2, "{status}: applied + pending pick");
        assert_eq!(
            commands_running["current_model"], "claude-opus-5-5",
            "{commands_running}"
        );
        assert_eq!(
            commands_running["current_reasoning_effort"], "medium",
            "{commands_running}"
        );
        assert_eq!(
            commands_running["pending_model"], "claude-sonnet-5-5",
            "{commands_running}"
        );
        assert_eq!(
            commands_running["pending_reasoning_effort"], "high",
            "{commands_running}"
        );
        assert_eq!(
            commands_idle["current_model"], "claude-sonnet-5-5",
            "{commands_idle}"
        );
        assert_eq!(
            commands_idle["current_reasoning_effort"], "high",
            "{commands_idle}"
        );
        assert!(commands_idle["pending_model"].is_null(), "{commands_idle}");
        assert!(
            commands_idle["pending_reasoning_effort"].is_null(),
            "{commands_idle}"
        );
    }
}

const NARRATIVE: &str = "# Outcomes\nPlan approved.\n# Decisions\nNone.\n# Gotchas\nNone.\n\
    # State\nPlan committed.\n# Next step\nSay exactly: \"successor-ok\"\n# Files\nNone.\n";

#[tokio::test]
async fn a_child_handoff_keeps_its_parent_and_asks_nobody() {
    for client in [user_client().await, local_process_client()] {
        let pool = connect().await;
        let parent = Uuid::new_v4();
        seed_cc_thread_summary(&pool, parent, "idle").await;
        let child = WorktreeThread::seed(&pool, "successor-child").await;
        sqlx::query(
            "UPDATE thread_summaries SET parent_thread_id = $2, wake_mode = 'wake' \
             WHERE thread_id = $1",
        )
        .bind(child.thread_id)
        .bind(parent)
        .execute(&pool)
        .await
        .expect("make the thread a child");

        let (status, body) =
            post_successor(&client, child.thread_id, json!({"narrative": NARRATIVE})).await;
        let (again, again_body) =
            post_successor(&client, child.thread_id, json!({"narrative": NARRATIVE})).await;
        let place: (Option<Uuid>, Option<String>) = sqlx::query_as(
            "SELECT parent_thread_id, wake_mode FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(child.thread_id)
        .fetch_one(&pool)
        .await
        .expect("read the child row");
        let requests =
            count_events_of_type(&pool, child.thread_id, "PermissionRequestPrepared").await;
        let spawned = count_events_of_type(&pool, child.thread_id, "SuccessorThreadSpawned").await;
        // INVARIANT: Detach before the child's turn ends, or the parent wakes
        // and starts a session on a worktree in the engine's own checkout.
        sqlx::query("UPDATE thread_summaries SET parent_thread_id = NULL WHERE thread_id = $1")
            .bind(child.thread_id)
            .execute(&pool)
            .await
            .expect("detach the child");
        child.finish(&user_client().await, &pool).await;
        delete_thread_rows(&pool, parent).await;

        assert_eq!(status, 200, "the handoff must succeed: {body}");
        assert_eq!(place, (Some(parent), Some("wake".to_string())));
        assert_eq!((requests, spawned), (0, 0));
        assert_eq!(again, 409, "{again_body}");
        assert_eq!(again_body["reason"], "handoff-pending", "{again_body}");
    }
}

#[tokio::test]
async fn a_checkpoint_run_is_recorded_under_any_name() {
    let client = user_client().await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    insert_capture(
        &pool,
        thread_id,
        json!({"model": "claude-opus-5-5", "usage": {"input_tokens": 900_000}}),
    )
    .await;
    let post = |body: serde_json::Value| {
        client
            .post(format!(
                "{}/api/v1/threads/{thread_id}/handoff-checkpoints",
                base_url()
            ))
            .json(&body)
            .send()
    };
    let verdict: serde_json::Value = post(json!({"name": "any-flow-step", "progress": "1/3"}))
        .await
        .expect("checkpoint request failed")
        .json()
        .await
        .expect("checkpoint body was not JSON");
    let bad = post(json!({"name": "Mid Build"}))
        .await
        .expect("checkpoint request failed");
    let recorded = count_events_of_type(&pool, thread_id, "HandoffCheckpointReached").await;
    let plain = get_context(&client, thread_id).await;
    delete_thread_rows(&pool, thread_id).await;

    let handoff = &verdict["handoff"];
    assert_eq!(handoff["name"], "any-flow-step", "{verdict}");
    assert_eq!(
        handoff["progress"],
        json!({"done": 1, "total": 3}),
        "{verdict}"
    );
    assert_eq!(handoff["pays"], true, "a 900k context pays: {verdict}");
    assert_eq!(handoff["estimate"]["units_left"], 2, "{verdict}");
    assert!(handoff["estimate"]["saving_usd"].is_number(), "{verdict}");
    assert!(handoff["estimate"]["floor_tokens"].is_number(), "{verdict}");
    assert!(
        handoff["estimate"]["ceiling"]["tokens"].is_number(),
        "{verdict}"
    );
    assert_eq!(
        handoff["estimate"]["near_ceiling"], false,
        "one capture gives no growth to forecast from: {verdict}"
    );
    assert!(
        handoff.get("stay_reason").is_none(),
        "a verdict that pays has no reason to stay: {verdict}"
    );
    assert!(verdict["implementer"].is_object(), "{verdict}");
    assert_eq!(bad.status().as_u16(), 400);
    assert_eq!(recorded, 1, "the malformed run records nothing");
    assert!(
        plain.get("handoff").is_none(),
        "the context read records no run: {plain}"
    );
}

#[tokio::test]
async fn the_cli_checkpoint_request_is_accepted_and_recorded() {
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    insert_capture(
        &pool,
        thread_id,
        json!({"model": "claude-opus-5-5", "usage": {"input_tokens": 900_000}}),
    )
    .await;
    let offer = |extra: &'static [&'static str]| {
        let thread = thread_id.to_string();
        async move {
            tokio::task::spawn_blocking(move || {
                crate::lucidos_cli_test::lucidos_cmd()
                    .env("LUCIDOS_THREAD_ID", thread)
                    .args(["successor", "offer", "--at", "plan-approval"])
                    .args(["--progress", "0/3"])
                    .args(extra)
                    .output()
                    .expect("lucidos successor offer should run")
            })
            .await
            .expect("the CLI task panicked")
        }
    };
    let automatic = offer(&[]).await;
    let offered = offer(&["--ask"]).await;
    let recorded = count_events_of_type(&pool, thread_id, "HandoffCheckpointReached").await;
    delete_thread_rows(&pool, thread_id).await;

    let text = |out: &std::process::Output| {
        format!(
            "stdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    assert!(automatic.status.success(), "{}", text(&automatic));
    assert!(
        String::from_utf8_lossy(&automatic.stdout).contains("Hand off now"),
        "a 900k context pays, so the automatic run hands off: {}",
        text(&automatic)
    );
    assert!(offered.status.success(), "{}", text(&offered));
    for out in [&automatic, &offered] {
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("This session holds 900k, past its"),
            "both CLI runs print this session's size against its ceiling: {}",
            text(out)
        );
    }
    assert_eq!(recorded, 2, "both CLI runs reach the route and record");
}

#[tokio::test]
async fn switch_estimate_prices_a_chat_threads_model_change() {
    let client = user_client().await;
    let pool = connect().await;
    let thread_id = Uuid::new_v4();
    seed_chat_thread_summary(&pool, thread_id, "idle").await;
    insert_capture(
        &pool,
        thread_id,
        json!({
            "model": "claude-opus-5-5",
            "reasoning_effort": "medium",
            "usage": {"input_tokens": 90_000, "cache_creation_tokens": 1000, "cache_creation_1h_tokens": 0},
        }),
    )
    .await;
    let estimate = |query: &'static str| {
        let (client, thread) = (client.clone(), thread_id);
        async move {
            let resp = client
                .get(format!(
                    "{}/api/v1/threads/{}/switch-estimate?{query}",
                    base_url(),
                    thread
                ))
                .send()
                .await
                .expect("switch-estimate request failed");
            assert_eq!(resp.status().as_u16(), 200);
            resp.json::<serde_json::Value>().await.expect("not JSON")
        }
    };

    let switched = estimate("model=claude-fable-5-1&effort=medium").await;
    let same = estimate("model=claude-opus-5-5&effort=medium").await;
    delete_thread_rows(&pool, thread_id).await;

    assert_eq!(switched["rebuilds_cache"], "yes");
    assert!(switched["extra_cost_usd"].as_f64().unwrap() > 0.0);
    assert_eq!(same["rebuilds_cache"], "no", "the same pair is a no-op");
}
