use super::*;
use std::time::Duration;

pub(super) const TEST_BOUND: Duration = Duration::from_secs(60);

fn stalls_once(tools: &[&str]) -> StubServer {
    let stub = StubServer::new(&priced_tools(tools));
    let stalled = stub.dir.path().join("stalled").display().to_string();
    stub.sets("STUB_STALLED_FILE", stalled)
}

async fn shorten_the_limit(manager: &McpManager, id: &str, limit: Duration) {
    let client = Arc::clone(&manager.running.read().await[id].client);
    client.lock().await.request_timeout = limit;
}

/// More than a pipe holds, so a server that does not read blocks the send.
fn large_arguments() -> serde_json::Value {
    serde_json::json!({ "text": "x".repeat(1_000_000) })
}

#[tokio::test]
async fn a_request_the_server_does_not_read_ends_and_the_server_can_be_stopped() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = stalls_once(&["alpha"]);
    let (manager, _bus) = manager_with(&pool, "stub", &stub).await;
    let thread = thread_enabling(&manager, &["stub"]).await;
    manager.start_server("stub").await.unwrap();
    shorten_the_limit(&manager, "stub", Duration::from_millis(300)).await;

    let error = tokio::time::timeout(
        TEST_BOUND,
        manager.call_tool(thread, "stub", "alpha", large_arguments()),
    )
    .await
    .expect("the send must end within its limit")
    .expect_err("nothing answered")
    .to_string();
    assert!(
        error.contains("'stub'") && error.contains("timed out"),
        "{error}"
    );
    tokio::time::timeout(TEST_BOUND, manager.stop_server("stub"))
        .await
        .expect("Stop must not hang")
        .unwrap();
    stub.await_exit().await;

    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_call_queued_behind_a_cut_request_runs_on_a_fresh_process() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = stalls_once(&["alpha", "beta"]);
    let (manager, _bus) = manager_with(&pool, "stub", &stub).await;
    let thread = thread_enabling(&manager, &["stub"]).await;
    manager.start_server("stub").await.unwrap();
    let stalled_pid = stub.pid();
    shorten_the_limit(&manager, "stub", Duration::from_millis(600)).await;

    let queued = |delay| {
        let manager = &manager;
        async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            manager
                .call_tool(thread, "stub", "beta", serde_json::json!({}))
                .await
        }
    };
    let (cut, first, second) = tokio::time::timeout(TEST_BOUND, async {
        tokio::join!(
            manager.call_tool(thread, "stub", "alpha", large_arguments()),
            queued(100),
            queued(200),
        )
    })
    .await
    .expect("every call must end");

    assert!(cut.is_err());
    for answered in [first, second] {
        assert_eq!(
            answered.expect("a queued call sent nothing yet").0,
            McpToolOutput::text("stub ran")
        );
    }
    assert_ne!(stub.pid(), stalled_pid);

    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_request_cancelled_in_the_middle_leaves_no_half_message_behind() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = stalls_once(&["alpha"]);
    let (manager, _bus) = manager_with(&pool, "stub", &stub).await;
    let thread = thread_enabling(&manager, &["stub"]).await;
    manager.start_server("stub").await.unwrap();
    let stalled_pid = stub.pid();

    tokio::time::timeout(
        Duration::from_millis(300),
        manager.call_tool(thread, "stub", "alpha", large_arguments()),
    )
    .await
    .expect_err("the send blocks until it is cancelled");

    let answered = tokio::time::timeout(
        TEST_BOUND,
        manager.call_tool(thread, "stub", "alpha", serde_json::json!({})),
    )
    .await
    .expect("the next call must not wait for the limit")
    .expect("a fresh process answers");
    assert_eq!(answered.0, McpToolOutput::text("stub ran"));
    assert_ne!(stub.pid(), stalled_pid);

    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_server_that_closed_its_output_is_replaced_though_its_process_lives() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = StubServer::new(&priced_tools(&["alpha"]));
    let muted = stub.dir.path().join("muted").display().to_string();
    let stub = stub.sets("STUB_MUTED_FILE", muted);
    let (manager, _bus) = manager_with(&pool, "stub", &stub).await;
    let thread = thread_enabling(&manager, &["stub"]).await;
    manager.start_server("stub").await.unwrap();
    let muted_pid = stub.pid();
    let call = || manager.call_tool(thread, "stub", "alpha", serde_json::json!({}));

    let error = call().await.expect_err("no answer can come").to_string();
    assert!(error.contains("closed its output"), "{error}");
    let answered = call().await.expect("a fresh process answers");
    assert_eq!(answered.0, McpToolOutput::text("stub ran"));
    assert_ne!(stub.pid(), muted_pid);

    crate::test_support::teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_request_from_the_server_never_ends_a_call_and_gets_a_reply() {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = StubServer::new(&priced_tools(&["alpha"]));
    let asks = stub.dir.path().join("asks");
    std::fs::write(
        &asks,
        [
            r#"{"jsonrpc":"2.0","method":"notifications/message","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":@ID@,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":"p-1","method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":12345678901234567890123,"method":"roots/list"}"#,
            "",
        ]
        .join("\n"),
    )
    .unwrap();
    let replies = stub.dir.path().join("replies");
    let stub = stub
        .sets("STUB_ASKS_FILE", asks.display().to_string())
        .sets("STUB_REPLIES_FILE", replies.display().to_string());
    let (manager, _bus) = manager_with(&pool, "stub", &stub).await;
    let thread = thread_enabling(&manager, &["stub"]).await;

    let answered = tokio::time::timeout(
        TEST_BOUND,
        manager.call_tool(thread, "stub", "alpha", serde_json::json!({})),
    )
    .await
    .expect("the server waits for its replies")
    .expect("only the result ends the call");
    assert_eq!(answered.0, McpToolOutput::text("stub ran"));

    let replies = std::fs::read_to_string(&replies).unwrap();
    let replies: Vec<&str> = replies.lines().collect();
    assert_eq!(replies.len(), 3, "{replies:?}");
    let same_id: serde_json::Value = serde_json::from_str(replies[0]).unwrap();
    assert!(same_id["id"].is_u64(), "{same_id}");
    assert_eq!(same_id["result"], serde_json::json!({}));
    assert_eq!(replies[1], r#"{"jsonrpc":"2.0","id":"p-1","result":{}}"#);
    assert!(
        replies[2].contains(r#""id":12345678901234567890123,"#) && replies[2].contains("-32601"),
        "{}",
        replies[2]
    );

    crate::test_support::teardown_test_db(&db_name).await;
}

fn page(tools: &[&str], next: Option<&str>) -> String {
    let mut result = serde_json::json!({ "tools": priced_tools(tools) });
    if let Some(next) = next {
        result["nextCursor"] = next.into();
    }
    format!("\"result\":{result}")
}

/// Starts a server that answers `tools/list` for each cursor with the page given for it.
/// A cursor without a page gets an empty page and a new cursor.
async fn start_with_pages(pages: &[(&str, String)]) -> Result<Vec<String>, String> {
    let (pool, db_name) = crate::test_support::setup_test_db().await;
    let stub = StubServer::new(&[]);
    for (cursor, answer) in pages {
        std::fs::write(stub.dir.path().join(format!("page-{cursor}")), answer).unwrap();
    }
    let dir = stub.dir.path().display().to_string();
    let stub = stub.sets("STUB_PAGES_DIR", dir);
    let (manager, _bus) = manager_with(&pool, "stub", &stub).await;

    let started = tokio::time::timeout(TEST_BOUND, manager.start_server("stub"))
        .await
        .expect("the list must end")
        .map_err(|e| e.to_string());
    let status = manager.list_servers().await.unwrap().remove(0);
    assert_eq!(status.running, started.is_ok());
    crate::test_support::teardown_test_db(&db_name).await;
    started.map(|_| status.tools.into_iter().map(|tool| tool.name).collect())
}

#[tokio::test]
async fn every_page_of_a_tool_list_is_read() {
    let tools = start_with_pages(&[
        ("", page(&["alpha", "beta"], Some("two"))),
        ("two", page(&["gamma"], Some(""))),
    ])
    .await
    .unwrap();
    assert_eq!(tools, ["alpha", "beta", "gamma"]);
}

#[tokio::test]
async fn a_tool_list_that_cannot_be_read_whole_fails_the_start() {
    let repeated = start_with_pages(&[
        ("", page(&["alpha"], Some("again"))),
        ("again", page(&["beta"], Some("again"))),
    ])
    .await
    .unwrap_err();
    assert!(repeated.contains("repeated"), "{repeated}");

    let endless = start_with_pages(&[]).await.unwrap_err();
    assert!(
        endless.contains(&client::MAX_TOOL_PAGES.to_string()),
        "{endless}"
    );

    let failed = start_with_pages(&[
        ("", page(&["alpha"], Some("two"))),
        (
            "two",
            r#""error":{"code":-32000,"message":"no page two"}"#.to_string(),
        ),
    ])
    .await
    .unwrap_err();
    assert!(failed.contains("no page two"), "{failed}");
}
