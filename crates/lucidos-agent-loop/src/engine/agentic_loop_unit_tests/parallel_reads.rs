use super::{
    is_parallel_safe, parallel_run_end, run_concurrently, run_tool_with_cancel, FailedLookup,
    MAX_PARALLEL_TOOL_CALLS, PARALLEL_SAFE_TOOLS,
};
use crate::engine::ports::tools::ToolExecutionOutcome;
use crate::engine::thread_events::ToolResultOutcome;
use crate::llm::provider::ToolCall;
use crate::llm::tool_names as tn;
use crate::tokio_util::sync::CancellationToken;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        id: format!("toolu_{name}"),
        name: name.to_string(),
        arguments,
        thought_signature: None,
    }
}

fn read(path: &str) -> ToolCall {
    call(tn::READ_FILE, json!({ "path": path }))
}

fn write(path: &str) -> ToolCall {
    call(tn::WRITE_FILE, json!({ "path": path, "content": "x" }))
}

#[test]
fn no_parallel_safe_tool_is_intercepted_before_execute_tool() {
    let intercepted = [
        tn::ASK_USER_QUESTION,
        tn::CAPTURE_APP,
        tn::REFRESH_APP,
        tn::RUN_CODING_AGENT,
        tn::RUN_CLAUDE_LEGACY,
        tn::RUN_THREAD,
        tn::TODO_WRITE,
        tn::AWAIT_EVENT,
        tn::LIST_EVENT_WAITS,
        tn::CANCEL_EVENT_WAIT,
    ];
    for name in PARALLEL_SAFE_TOOLS {
        assert!(
            !intercepted.contains(name),
            "{name} is intercepted before execute_tool"
        );
        assert!(
            crate::mcp::parse_mcp_tool_name(name).is_none(),
            "{name} routes to an MCP server"
        );
    }
}

#[test]
fn writes_commands_and_spawns_are_not_parallel_safe() {
    for name in [
        tn::WRITE_FILE,
        tn::EDIT_FILE,
        tn::DELETE_FILE,
        tn::RUN_BASH,
        tn::RUN_PYTHON,
        tn::BROWSER_OPEN,
        tn::HTTP_REQUEST,
        tn::ASK_USER_QUESTION,
        tn::RUN_THREAD,
        tn::EMIT_EVENT,
    ] {
        assert!(!is_parallel_safe(name, &json!({})), "{name} must run alone");
    }
}

#[test]
fn a_grouped_tool_is_parallel_safe_only_for_a_read_action() {
    assert!(is_parallel_safe(tn::EVENTS, &json!({ "action": "query" })));
    assert!(!is_parallel_safe(tn::EVENTS, &json!({ "action": "emit" })));
    assert!(!is_parallel_safe(tn::EVENTS, &json!({})));
}

#[test]
fn a_flat_alias_is_judged_by_its_own_name_not_its_action() {
    assert!(!is_parallel_safe(
        tn::EMIT_EVENT,
        &json!({ "action": "query" })
    ));
    assert!(is_parallel_safe(
        tn::QUERY_EVENTS,
        &json!({ "action": "emit" })
    ));
}

#[test]
fn a_single_read_is_a_run_of_one() {
    let calls = [read("a")];
    assert_eq!(parallel_run_end(&calls, 0), 1);
}

#[test]
fn a_run_stops_at_the_first_call_that_must_run_alone() {
    let calls = [read("a"), read("b"), write("c"), read("c"), read("d")];
    assert_eq!(
        parallel_run_end(&calls, 0),
        2,
        "the write ends the first run"
    );
    assert_eq!(parallel_run_end(&calls, 2), 2, "the write is no run at all");
    assert_eq!(
        parallel_run_end(&calls, 3),
        5,
        "the reads after it form their own run"
    );
}

#[test]
fn a_read_after_a_write_never_joins_the_read_before_it() {
    let calls = [read("a"), write("a"), read("a")];
    assert_eq!(parallel_run_end(&calls, 0), 1);
    assert_eq!(parallel_run_end(&calls, 2), 3);
}

#[test]
fn a_retry_proves_the_same_read_before_arguments_are_stripped() {
    use ToolResultOutcome::{Empty, Error, Partial, Success};
    let first_id = uuid::Uuid::new_v4();
    let retry_id = uuid::Uuid::new_v4();
    for (name, args, changed) in [
        (
            tn::WEB_SEARCH,
            json!({"query": "train times"}),
            json!({"query": "fares"}),
        ),
        (
            tn::FETCH_NEWS,
            json!({"topic": "train times"}),
            json!({"topic": "fares"}),
        ),
        (
            tn::HTTP_REQUEST,
            json!({"url": "https://transit.example/times"}),
            json!({"url": "https://transit.example/fares"}),
        ),
        (
            tn::PROXY_REQUEST,
            json!({"name": "transit", "path": "/times"}),
            json!({"name": "other", "path": "/times"}),
        ),
    ] {
        let first = call(name, args);
        let failed = FailedLookup::record(&first, Error, Some(first_id)).unwrap();
        for outcome in [Success, Partial, Empty] {
            assert_eq!(
                failed.recovered_by(&first, outcome, Some(retry_id)),
                Some(first_id)
            );
        }
        assert_eq!(failed.recovered_by(&first, Error, Some(retry_id)), None);
        assert_eq!(failed.recovered_by(&first, Success, None), None);
        assert_eq!(
            failed.recovered_by(&call(name, changed), Success, Some(retry_id)),
            None
        );
        assert!(FailedLookup::record(&first, Partial, Some(first_id)).is_none());
        assert!(FailedLookup::record(&first, Error, None).is_none());
    }
}

#[test]
fn writes_and_unidentified_lookups_cannot_be_retry_predecessors() {
    for candidate in [
        call(
            tn::HTTP_REQUEST,
            json!({"method": "POST", "url": "https://transit.example/times"}),
        ),
        call(
            tn::PROXY_REQUEST,
            json!({"method": "put", "name": "transit"}),
        ),
        call(tn::HTTP_REQUEST, json!({})),
        call(tn::WEB_SEARCH, json!({"query": ""})),
        write("notes"),
    ] {
        assert!(FailedLookup::record(
            &candidate,
            ToolResultOutcome::Error,
            Some(uuid::Uuid::new_v4())
        )
        .is_none());
    }
}

async fn job(delay_ms: u64, text: &'static str) -> ToolExecutionOutcome {
    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    ToolExecutionOutcome::success(text)
}

#[tokio::test(start_paused = true)]
async fn outcomes_come_back_in_call_order_and_the_calls_overlap() {
    let started = tokio::time::Instant::now();
    let outcomes = run_concurrently(vec![job(30, "a"), job(10, "b"), job(20, "c")]).await;

    assert_eq!(
        outcomes,
        vec![
            ToolExecutionOutcome::success("a"),
            ToolExecutionOutcome::success("b"),
            ToolExecutionOutcome::success("c")
        ]
    );
    assert_eq!(started.elapsed(), Duration::from_millis(30));
}

#[tokio::test(start_paused = true)]
async fn each_call_reports_when_it_finishes_not_in_call_order() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let reporting = |delay_ms: u64, label: &'static str| {
        let log = log.clone();
        async move {
            let outcome = job(delay_ms, label).await;
            log.lock().unwrap().push(label);
            outcome
        }
    };

    let outcomes = run_concurrently(vec![
        reporting(30, "a"),
        reporting(10, "b"),
        reporting(20, "c"),
    ])
    .await;

    assert_eq!(*log.lock().unwrap(), vec!["b", "c", "a"]);
    assert_eq!(outcomes.len(), 3);
}

async fn counted_job(in_flight: Arc<AtomicUsize>, peak: Arc<AtomicUsize>) {
    let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    peak.fetch_max(now, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(10)).await;
    in_flight.fetch_sub(1, Ordering::SeqCst);
}

#[tokio::test(start_paused = true)]
async fn no_more_than_the_cap_run_at_once() {
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let calls = (0..10)
        .map(|_| counted_job(in_flight.clone(), peak.clone()))
        .collect();

    let outcomes = run_concurrently(calls).await;

    assert_eq!(outcomes.len(), 10);
    assert_eq!(peak.load(Ordering::SeqCst), MAX_PARALLEL_TOOL_CALLS);
}

#[tokio::test(start_paused = true)]
async fn a_slow_call_does_not_hold_up_the_calls_behind_it() {
    let started = tokio::time::Instant::now();
    let mut calls = vec![job(100, "slow")];
    calls.extend((0..8).map(|_| job(10, "fast")));

    let outcomes = run_concurrently(calls).await;

    assert_eq!(outcomes.len(), 9);
    assert_eq!(started.elapsed(), Duration::from_millis(100));
}

#[tokio::test(start_paused = true)]
async fn a_stop_settles_every_call_and_each_still_reports_both_ends() {
    let token = CancellationToken::new();
    let canceler = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        canceler.cancel();
    });
    let log = Arc::new(Mutex::new(Vec::new()));
    let calls = (0..6)
        .map(|i| {
            let (log, token) = (log.clone(), token.clone());
            async move {
                log.lock().unwrap().push(format!("start {i}"));
                let outcome = run_tool_with_cancel(job(3_600_000, "never"), &token).await;
                log.lock().unwrap().push(format!("end {i}"));
                outcome
            }
        })
        .collect();
    let started = tokio::time::Instant::now();

    let outcomes = run_concurrently(calls).await;

    for outcome in &outcomes {
        assert!(
            matches!(outcome, ToolExecutionOutcome::Error { text, .. } if text == "Error: canceled by user")
        );
    }
    let log = log.lock().unwrap();
    for i in 0..6 {
        assert!(log.contains(&format!("start {i}")) && log.contains(&format!("end {i}")));
    }
    assert_eq!(started.elapsed(), Duration::from_millis(5));
}
