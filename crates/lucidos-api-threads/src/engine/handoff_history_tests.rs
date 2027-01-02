use super::*;
use crate::engine::event_bus::EventBus;
use crate::engine::handoff_estimate::{handoff_verdict, CheckpointRun, HandoffEstimate};
use crate::engine::thread_events::WakeMode;
use crate::test_support::{
    seed_coding_thread, seed_coding_thread_as, seed_handoff, setup_test_db, teardown_test_db,
};
use lucidos_engine::engine::todo_state::CHILD_RESOLUTION_EVENT_TYPES;

const OPUS: &str = "claude-opus-5-5";

async fn insert(
    pool: &PgPool,
    thread_id: Uuid,
    event_type: &str,
    payload: serde_json::Value,
) -> (Uuid, i64) {
    sqlx::query_as(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES (gen_random_uuid(), $1, $2, $3, 'thread', $3::text) RETURNING id, sequence",
    )
    .bind(event_type)
    .bind(payload)
    .bind(thread_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn calls(pool: &PgPool, thread_id: Uuid, n: usize) {
    for _ in 0..n {
        insert(
            pool,
            thread_id,
            "ContextCaptured",
            serde_json::json!({"model": OPUS, "usage": {"input_tokens": 50_000}}),
        )
        .await;
    }
}

async fn idle(pool: &PgPool, thread_id: Uuid) {
    insert(pool, thread_id, "ResponseGenerated", serde_json::json!({})).await;
    insert(pool, thread_id, "CodingAgentIdled", serde_json::json!({})).await;
}

async fn checkpoint(
    pool: &PgPool,
    thread_id: Uuid,
    name: &str,
    tokens: u64,
    progress: Option<(u32, u32)>,
    effort: Option<&str>,
) -> i64 {
    let mut payload = serde_json::json!({
        "name": name, "context_tokens": tokens, "model": format!("{OPUS}[1m]"),
        "reasoning_effort": effort,
    });
    if let Some((done, total)) = progress {
        payload["progress"] = serde_json::json!({"done": done, "total": total});
    }
    insert(pool, thread_id, "HandoffCheckpointReached", payload)
        .await
        .1
}

#[tokio::test]
async fn a_sample_ends_at_the_first_clean_turn_end() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_coding_thread(&bus, None).await;
    let (first_message, _) = insert(
        &pool,
        thread,
        "MessageReceived",
        serde_json::json!({"text": "go"}),
    )
    .await;
    insert(
        &pool,
        thread,
        "CodingAgentInputRead",
        serde_json::json!({"input_event_id": first_message}),
    )
    .await;
    let wait = Uuid::new_v4();
    insert(
        &pool,
        thread,
        "EventWaitStarted",
        serde_json::json!({"wait_id": wait}),
    )
    .await;
    let start = checkpoint(&pool, thread, "pre-harden", 300_000, None, None).await;
    assert_eq!(sample_calls(&pool, thread, start).await.unwrap(), None);

    calls(&pool, thread, 2).await;
    insert(&pool, thread, "ResponseGenerated", serde_json::json!({})).await;
    let question =
        serde_json::json!({"tool_use_id": "toolu_q", "cc_session_id": "s", "question": "?"});
    insert(&pool, thread, "UserQuestionAsked", question).await;
    insert(&pool, thread, "CodingAgentIdled", serde_json::json!({})).await;
    calls(&pool, thread, 1).await;
    let answer =
        serde_json::json!({"tool_use_id": "toolu_q", "answer": {"kind": "text", "text": "y"}});
    insert(&pool, thread, "UserQuestionAnswered", answer).await;

    let stop = serde_json::json!({"cause": "user_stop"});
    insert(&pool, thread, "ResponseCanceled", stop).await;
    insert(&pool, thread, "CodingAgentIdled", serde_json::json!({})).await;
    calls(&pool, thread, 1).await;

    idle(&pool, thread).await;
    calls(&pool, thread, 1).await;
    insert(
        &pool,
        thread,
        "EventWaitDelivered",
        serde_json::json!({"wait_id": wait}),
    )
    .await;

    let (queued, _) = insert(
        &pool,
        thread,
        "MessageReceived",
        serde_json::json!({"text": "also"}),
    )
    .await;
    idle(&pool, thread).await;
    insert(
        &pool,
        thread,
        "CodingAgentIdled",
        serde_json::json!({"reason": KEEP_ALIVE}),
    )
    .await;
    calls(&pool, thread, 1).await;
    insert(
        &pool,
        thread,
        "CodingAgentInputRead",
        serde_json::json!({"input_event_id": queued}),
    )
    .await;
    assert_eq!(
        sample_calls(&pool, thread, start).await.unwrap(),
        None,
        "every idle so far held something open"
    );
    idle(&pool, thread).await;
    calls(&pool, thread, 9).await;
    assert_eq!(sample_calls(&pool, thread, start).await.unwrap(), Some(6));

    teardown_test_db(&db).await;
}

const KEEP_ALIVE: &str = crate::engine::thread_events::KEEP_ALIVE_IDLE_REASON;

#[tokio::test]
async fn a_sample_follows_the_handoff() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_coding_thread(&bus, None).await;
    let start = checkpoint(&pool, thread, "pre-harden", 300_000, None, None).await;
    calls(&pool, thread, 3).await;
    let successor = seed_handoff(&bus, thread, None).await;
    calls(&pool, thread, 1).await;
    idle(&pool, thread).await;
    calls(&pool, successor, 6).await;
    assert_eq!(
        sample_calls(&pool, thread, start).await.unwrap(),
        None,
        "the successor has not finished"
    );
    idle(&pool, successor).await;
    assert_eq!(sample_calls(&pool, thread, start).await.unwrap(), Some(9));

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_sample_runs_on_across_a_successor_session() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_coding_thread(&bus, None).await;
    let start = checkpoint(&pool, thread, "pre-harden", 300_000, None, None).await;
    calls(&pool, thread, 3).await;
    insert(&pool, thread, "SessionHandedOff", serde_json::json!({})).await;
    idle(&pool, thread).await;
    assert_eq!(
        sample_calls(&pool, thread, start).await.unwrap(),
        None,
        "the handed-off session's idle ends no sample"
    );
    insert(
        &pool,
        thread,
        "SessionStarted",
        serde_json::json!({"continuity": {"kind": "handoff", "opening": "brief"}}),
    )
    .await;
    calls(&pool, thread, 4).await;
    idle(&pool, thread).await;
    assert_eq!(sample_calls(&pool, thread, start).await.unwrap(), Some(7));

    teardown_test_db(&db).await;
}

async fn spawn_child(pool: &PgPool, bus: &EventBus, parent: Uuid, wake_mode: WakeMode) -> Uuid {
    let child = seed_coding_thread(bus, Some(parent)).await;
    sqlx::query(
        "UPDATE thread_summaries SET wake_mode = $2, awaited_by_parent = $3 WHERE thread_id = $1",
    )
    .bind(child)
    .bind(wake_mode.as_str())
    .bind(wake_mode != WakeMode::NoWake)
    .execute(pool)
    .await
    .unwrap();
    child
}

async fn resolve_child(pool: &PgPool, parent: Uuid, child: Uuid, event_type: &str) {
    let card = serde_json::json!({"child_thread_id": child});
    insert(pool, parent, event_type, card).await;
    sqlx::query(
        "UPDATE thread_summaries SET awaited_by_parent = FALSE, \
                parent_thread_id = CASE WHEN $2 THEN NULL ELSE parent_thread_id END \
          WHERE thread_id = $1",
    )
    .bind(child)
    .bind(event_type == "ChildThreadDetached")
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_sample_runs_on_through_a_wait_on_a_sub_thread() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for resolution in CHILD_RESOLUTION_EVENT_TYPES {
        let thread = seed_coding_thread(&bus, None).await;
        let start = checkpoint(&pool, thread, "plan-approval", 300_000, None, None).await;
        calls(&pool, thread, 3).await;
        let child = spawn_child(&pool, &bus, thread, WakeMode::Wake).await;
        idle(&pool, thread).await;
        assert_eq!(
            sample_calls(&pool, thread, start).await.unwrap(),
            None,
            "{resolution}: the child is still awaited"
        );
        resolve_child(&pool, thread, child, resolution).await;
        assert_eq!(
            sample_calls(&pool, thread, start).await.unwrap(),
            None,
            "{resolution}: the idle came before the child's result"
        );
        calls(&pool, thread, 4).await;
        idle(&pool, thread).await;
        calls(&pool, thread, 9).await;
        assert_eq!(
            sample_calls(&pool, thread, start).await.unwrap(),
            Some(7),
            "{resolution}"
        );
    }
    teardown_test_db(&db).await;
}

async fn queue_child(pool: &PgPool, parent: Uuid, wake_mode: WakeMode) -> Uuid {
    let (child, entry) = (Uuid::new_v4(), Uuid::new_v4());
    let request = serde_json::json!({
        "type": "agent-chat", "parent_thread_id": parent, "wake_mode": wake_mode.as_str(),
    });
    sqlx::query(
        "INSERT INTO thread_queue (id, kind, thread_id, request) \
         VALUES ($1, 'coding-agent', $2, $3)",
    )
    .bind(entry)
    .bind(child)
    .bind(&request)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, aggregate, aggregate_id) \
         VALUES (gen_random_uuid(), 'ThreadQueued', $1, 'thread_queue', $2::text)",
    )
    .bind(serde_json::json!({"type": "ThreadQueued", "data": {
        "entry_id": entry, "thread_id": child, "request": request,
    }}))
    .bind(entry)
    .execute(pool)
    .await
    .unwrap();
    child
}

#[tokio::test]
async fn a_sample_runs_on_through_a_wait_on_a_queued_sub_thread() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = seed_coding_thread(&bus, None).await;
    let start = checkpoint(&pool, thread, "plan-approval", 300_000, None, None).await;
    calls(&pool, thread, 3).await;
    let child = queue_child(&pool, thread, WakeMode::Wake).await;
    idle(&pool, thread).await;
    assert_eq!(
        sample_calls(&pool, thread, start).await.unwrap(),
        None,
        "the child is still queued"
    );

    seed_coding_thread_as(&bus, child, Some(thread)).await;
    sqlx::query("DELETE FROM thread_queue WHERE thread_id = $1")
        .bind(child)
        .execute(&pool)
        .await
        .unwrap();
    resolve_child(&pool, thread, child, "ChildThreadCompleted").await;
    assert_eq!(
        sample_calls(&pool, thread, start).await.unwrap(),
        None,
        "the child started after the idle that waited on it"
    );
    calls(&pool, thread, 4).await;
    idle(&pool, thread).await;
    assert_eq!(sample_calls(&pool, thread, start).await.unwrap(), Some(7));

    let quiet = seed_coding_thread(&bus, None).await;
    let start = checkpoint(&pool, quiet, "plan-approval", 300_000, None, None).await;
    calls(&pool, quiet, 2).await;
    queue_child(&pool, quiet, WakeMode::NoWake).await;
    idle(&pool, quiet).await;
    assert_eq!(
        sample_calls(&pool, quiet, start).await.unwrap(),
        Some(2),
        "a queued no-wake child"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_sample_runs_on_through_a_wait_on_a_sub_thread_dropped_from_the_queue() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for (wake_mode, expected) in [(WakeMode::Wake, 7), (WakeMode::NoWake, 3)] {
        let thread = seed_coding_thread(&bus, None).await;
        let start = checkpoint(&pool, thread, "plan-approval", 300_000, None, None).await;
        calls(&pool, thread, 3).await;
        let child = queue_child(&pool, thread, wake_mode).await;
        idle(&pool, thread).await;
        sqlx::query("DELETE FROM thread_queue WHERE thread_id = $1")
            .bind(child)
            .execute(&pool)
            .await
            .unwrap();
        resolve_child(&pool, thread, child, "ChildThreadCompleted").await;
        calls(&pool, thread, 4).await;
        idle(&pool, thread).await;
        assert_eq!(
            sample_calls(&pool, thread, start).await.unwrap(),
            Some(expected),
            "{wake_mode:?}"
        );
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_sub_thread_nobody_waited_on_holds_no_sample_open() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let thread = seed_coding_thread(&bus, None).await;
    let start = checkpoint(&pool, thread, "plan-approval", 300_000, None, None).await;
    calls(&pool, thread, 3).await;
    let quiet = spawn_child(&pool, &bus, thread, WakeMode::NoWake).await;
    idle(&pool, thread).await;
    calls(&pool, thread, 4).await;
    assert_eq!(sample_calls(&pool, thread, start).await.unwrap(), Some(3));
    resolve_child(&pool, thread, quiet, "ChildReportFiled").await;
    assert_eq!(
        sample_calls(&pool, thread, start).await.unwrap(),
        Some(3),
        "a no-wake report after the idle"
    );

    let late = spawn_child(&pool, &bus, thread, WakeMode::Wake).await;
    assert_eq!(
        sample_calls(&pool, thread, start).await.unwrap(),
        Some(3),
        "a child spawned after the idle"
    );
    resolve_child(&pool, thread, late, "ChildThreadCompleted").await;
    assert_eq!(sample_calls(&pool, thread, start).await.unwrap(), Some(3));

    for resolution in CHILD_RESOLUTION_EVENT_TYPES {
        let thread = seed_coding_thread(&bus, None).await;
        let start = checkpoint(&pool, thread, "plan-approval", 300_000, None, None).await;
        let child = spawn_child(&pool, &bus, thread, WakeMode::Wake).await;
        calls(&pool, thread, 2).await;
        resolve_child(&pool, thread, child, resolution).await;
        idle(&pool, thread).await;
        calls(&pool, thread, 4).await;
        assert_eq!(
            sample_calls(&pool, thread, start).await.unwrap(),
            Some(2),
            "{resolution} before the idle"
        );
    }
    teardown_test_db(&db).await;
}

async fn finished_run(
    pool: &PgPool,
    bus: &EventBus,
    name: &str,
    tokens: u64,
    progress: Option<(u32, u32)>,
    effort: Option<&str>,
    n: usize,
) -> Uuid {
    let thread = seed_coding_thread(bus, None).await;
    checkpoint(pool, thread, name, tokens, progress, effort).await;
    calls(pool, thread, n).await;
    idle(pool, thread).await;
    thread
}

fn key(name: &str, effort: Option<&str>) -> HistoryKey {
    HistoryKey {
        repo: None,
        name: name.into(),
        model: OPUS.into(),
        reasoning_effort: effort.map(str::to_string),
    }
}

#[tokio::test]
async fn the_median_reads_the_band_then_all_sizes() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let per_unit = |tokens| {
        let key = key("phase-commit", Some("high"));
        let pool = pool.clone();
        async move { calls_per_unit(&pool, &key, tokens).await.unwrap() }
    };
    for n in [10, 20] {
        finished_run(&pool, &bus, "phase-commit", 60_000, None, Some("high"), n).await;
    }
    assert_eq!(per_unit(60_000).await, None, "two samples are too few");
    finished_run(
        &pool,
        &bus,
        "phase-commit",
        60_000,
        Some((1, 3)),
        Some("high"),
        60,
    )
    .await;
    assert_eq!(per_unit(60_000).await, Some(20.0), "60 calls over 2 units");
    assert_eq!(
        per_unit(400_000).await,
        Some(20.0),
        "no band samples at 400k, so all sizes"
    );
    for n in [40, 50, 60] {
        finished_run(&pool, &bus, "phase-commit", 300_000, None, Some("high"), n).await;
    }
    assert_eq!(
        per_unit(400_000).await,
        Some(50.0),
        "the band at 200k to 800k"
    );
    assert_eq!(
        per_unit(60_000).await,
        Some(20.0),
        "the band at 30k to 120k"
    );

    teardown_test_db(&db).await;
}

const APP_FOLDER: &str = "/home/user/workspaces/myws/data/apps/habit-tracker";

#[tokio::test]
async fn the_median_pools_only_on_its_own_key() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for n in [10, 10, 10] {
        finished_run(&pool, &bus, "pre-harden", 300_000, None, Some("high"), n).await;
    }
    for n in [90, 90, 90] {
        finished_run(&pool, &bus, "phase-commit", 300_000, None, Some("high"), n).await;
        finished_run(&pool, &bus, "pre-harden", 300_000, None, Some("medium"), n).await;
        finished_run(&pool, &bus, "pre-harden", 300_000, None, None, n).await;
        let elsewhere =
            finished_run(&pool, &bus, "pre-harden", 300_000, None, Some("high"), n).await;
        sqlx::query("UPDATE thread_summaries SET cc_repo_id = 'example-repo' WHERE thread_id = $1")
            .bind(elsewhere)
            .execute(&pool)
            .await
            .unwrap();
        let app = finished_run(&pool, &bus, "pre-harden", 300_000, None, Some("high"), n).await;
        sqlx::query("UPDATE thread_summaries SET coding_agent_folder = $2 WHERE thread_id = $1")
            .bind(app)
            .bind(APP_FOLDER)
            .execute(&pool)
            .await
            .unwrap();
        let sonnet = seed_coding_thread(&bus, None).await;
        insert(
            &pool,
            sonnet,
            "HandoffCheckpointReached",
            serde_json::json!({"name": "pre-harden", "context_tokens": 300_000,
                               "model": "claude-sonnet-5-5", "reasoning_effort": "high"}),
        )
        .await;
        calls(&pool, sonnet, n).await;
        idle(&pool, sonnet).await;
    }
    assert_eq!(
        calls_per_unit(&pool, &key("pre-harden", Some("high")), 300_000)
            .await
            .unwrap(),
        Some(10.0)
    );
    let repo_key = HistoryKey {
        repo: Some("example-repo".into()),
        ..key("pre-harden", Some("high"))
    };
    assert_eq!(
        calls_per_unit(&pool, &repo_key, 300_000).await.unwrap(),
        Some(90.0),
        "the other repository pools its own runs"
    );
    let app_key = HistoryKey {
        repo: Some(APP_FOLDER.into()),
        ..key("pre-harden", Some("high"))
    };
    assert_eq!(
        calls_per_unit(&pool, &app_key, 300_000).await.unwrap(),
        Some(90.0),
        "an app thread pools on its folder"
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_fresh_median_reads_the_tenth_call_of_recent_successors() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let at = |thread, tokens| {
        let pool = pool.clone();
        async move {
            insert(
                &pool,
                thread,
                "ContextCaptured",
                serde_json::json!({"model": OPUS, "usage": {"input_tokens": tokens}}),
            )
            .await;
        }
    };
    for tokens in [70_000, 80_000, 90_000] {
        let old = seed_coding_thread(&bus, None).await;
        let successor = seed_handoff(&bus, old, None).await;
        for _ in 0..9 {
            at(successor, 1_000).await;
        }
        at(successor, tokens).await;
        at(successor, 500_000).await;
    }
    let short = seed_handoff(&bus, seed_coding_thread(&bus, None).await, None).await;
    at(short, 1_000).await;
    assert_eq!(fresh_tokens_median(&pool).await.unwrap(), Some(80_000.0));

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_fresh_median_reads_the_tenth_call_of_a_successor_session() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let at = |thread, tokens| {
        let pool = pool.clone();
        async move {
            insert(
                &pool,
                thread,
                "ContextCaptured",
                serde_json::json!({"model": OPUS, "usage": {"input_tokens": tokens}}),
            )
            .await;
        }
    };
    for tokens in [60_000, 70_000, 75_000] {
        let thread = seed_coding_thread(&bus, None).await;
        for _ in 0..12 {
            at(thread, 400_000).await;
        }
        insert(
            &pool,
            thread,
            "SessionStarted",
            serde_json::json!({"continuity": {"kind": "handoff", "opening": "narrative"}}),
        )
        .await;
        for _ in 0..9 {
            at(thread, 1_000).await;
        }
        at(thread, tokens).await;
    }
    assert_eq!(fresh_tokens_median(&pool).await.unwrap(), Some(70_000.0));

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_fresh_median_limits_both_sources_together_before_skipping_missing_calls() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for index in 0..RECENT_SAMPLES + 2 {
        let parent = seed_coding_thread(&bus, None).await;
        let thread = if index % 2 == 0 {
            seed_handoff(&bus, parent, None).await
        } else {
            insert(
                &pool,
                parent,
                "SessionStarted",
                serde_json::json!({"continuity": {"kind": "handoff", "opening": "narrative"}}),
            )
            .await;
            parent
        };
        calls(&pool, thread, (FRESH_CALL - 1) as usize).await;
        if index == RECENT_SAMPLES + 1 {
            continue;
        }
        let tokens = if (2..2 + RECENT_SAMPLES / 2).contains(&index) {
            70_000
        } else {
            90_000
        };
        insert(
            &pool,
            thread,
            "ContextCaptured",
            serde_json::json!({"model": OPUS, "usage": {"input_tokens": tokens}}),
        )
        .await;
    }
    assert_eq!(fresh_tokens_median(&pool).await.unwrap(), Some(70_000.0));
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn cold_samples_match_serial_reads_across_the_full_candidate_window() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let name = "late-samples";
    finished_run(&pool, &bus, name, 60_000, None, None, 1).await;
    let mut candidates = Vec::new();
    for n in [2, 4, 6] {
        let thread = seed_coding_thread(&bus, None).await;
        let start = checkpoint(&pool, thread, name, 60_000, Some((1, 3)), None).await;
        calls(&pool, thread, n).await;
        idle(&pool, thread).await;
        candidates.push((thread, start));
    }
    let unfinished = seed_coding_thread(&bus, None).await;
    for _ in 0..CANDIDATE_RUNS - 3 {
        let start = checkpoint(&pool, unfinished, name, 60_000, None, None).await;
        candidates.push((unfinished, start));
    }

    let mut serial = Vec::new();
    for (thread, start) in candidates.into_iter().rev() {
        if let Some(calls) = sample_calls(&pool, thread, start).await.unwrap() {
            serial.push(Sample {
                context_tokens: 60_000,
                calls_per_unit: calls as f64 / 2.0,
            });
        }
    }
    assert_eq!(serial.len(), 3);
    assert_eq!(samples(&pool, &key(name, None)).await.unwrap(), serial);

    teardown_test_db(&db).await;
}

async fn advisory(pool: &PgPool, thread: Uuid, name: &str) -> HandoffEstimate {
    let run = CheckpointRun::parse(name, None).unwrap();
    handoff_verdict(pool, thread, &run)
        .await
        .unwrap()
        .estimate
        .unwrap()
}

async fn capture(pool: &PgPool, thread: Uuid, tokens: u64) {
    insert(
        pool,
        thread,
        "ContextCaptured",
        serde_json::json!({"model": OPUS, "usage": {"input_tokens": tokens}}),
    )
    .await;
}

#[tokio::test]
async fn advisory_samples_keep_distinct_keys_and_context_bands() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for _ in 0..MIN_SAMPLES {
        finished_run(&pool, &bus, "pre-harden", 60_000, None, None, 2).await;
        finished_run(&pool, &bus, "pre-harden", 300_000, None, None, 6).await;
        finished_run(&pool, &bus, "phase-commit", 60_000, None, None, 12).await;
    }
    let thread = seed_coding_thread(&bus, None).await;
    capture(&pool, thread, 60_000).await;
    assert_eq!(
        advisory(&pool, thread, "pre-harden").await.calls_per_unit,
        2.0
    );
    assert_eq!(
        advisory(&pool, thread, "phase-commit").await.calls_per_unit,
        12.0
    );

    for _ in 0..=MIN_SAMPLES {
        finished_run(&pool, &bus, "pre-harden", 300_000, None, None, 8).await;
    }
    capture(&pool, thread, 300_000).await;
    assert_eq!(
        advisory(&pool, thread, "pre-harden").await.calls_per_unit,
        6.0,
        "reuse the full cached samples, not the earlier band's median or the new history"
    );

    teardown_test_db(&db).await;
}

async fn seed_advisory_history(pool: &PgPool, n: usize, fresh: u64, runs: usize) {
    let (bus, _rx) = EventBus::new(pool.clone());
    for _ in 0..runs {
        finished_run(pool, &bus, "pre-harden", 300_000, None, None, n).await;
        let thread = seed_coding_thread(&bus, None).await;
        insert(
            pool,
            thread,
            "SessionStarted",
            serde_json::json!({"continuity": {"kind": "handoff", "opening": "brief"}}),
        )
        .await;
        calls(pool, thread, (FRESH_CALL - 1) as usize).await;
        capture(pool, thread, fresh).await;
    }
}

#[tokio::test]
async fn advisory_history_is_pool_local_and_refreshes_after_expiry() {
    let (pool, db) = setup_test_db().await;
    let (other, other_db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (other_bus, _other_rx) = EventBus::new(other.clone());
    let thread = seed_coding_thread(&bus, None).await;
    let other_thread = seed_coding_thread(&other_bus, None).await;
    capture(&pool, thread, 300_000).await;
    capture(&other, other_thread, 300_000).await;
    seed_advisory_history(&pool, 2, 60_000, MIN_SAMPLES).await;
    seed_advisory_history(&other, 6, 90_000, MIN_SAMPLES).await;
    let medians = |verdict: HandoffEstimate| (verdict.calls_per_unit, verdict.fresh_tokens);
    assert_eq!(
        medians(advisory(&pool, thread, "pre-harden").await),
        (2.0, 60_000.0)
    );
    assert_eq!(
        medians(advisory(&other, other_thread, "pre-harden").await),
        (6.0, 90_000.0)
    );

    seed_advisory_history(&pool, 8, 80_000, MIN_SAMPLES + 1).await;
    assert_eq!(
        calls_per_unit(&pool, &key("pre-harden", None), 300_000)
            .await
            .unwrap(),
        Some(8.0),
        "direct sample reads stay uncached"
    );
    assert_eq!(fresh_tokens_median(&pool).await.unwrap(), Some(80_000.0));
    assert_eq!(
        medians(advisory(&pool.clone(), thread, "pre-harden").await),
        (2.0, 60_000.0),
        "a cloned pool handle sees the same cached history before expiry"
    );

    tokio::time::pause();
    tokio::time::advance(HISTORY_TTL).await;
    tokio::time::resume();
    assert_eq!(
        medians(advisory(&pool, thread, "pre-harden").await),
        (8.0, 80_000.0)
    );

    teardown_test_db(&db).await;
    teardown_test_db(&other_db).await;
}

#[test]
fn the_median_of_an_even_count_averages_the_middle_pair() {
    assert_eq!(median_of_recent(&[4.0, 1.0, 3.0, 2.0]), Some(2.5));
    assert_eq!(median_of_recent(&[1.0, 2.0]), None);
}
