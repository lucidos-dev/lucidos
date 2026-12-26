use super::events_snapshot::{
    is_tool_call_event, label_legacy_coding_agent_preview, rename_legacy_section_size,
    rename_legacy_section_size_in_payload, strip_app_capture_in_tool_result,
    strip_context_capture_sections, strip_image_content_in_tool_result,
    strip_inline_image_payloads, strip_tool_call_args, strip_tool_result_content,
    LEGACY_PREVIEW_NOTE,
};
use crate::core::ThreadEventRow;
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

fn row(event_type: &str, payload: serde_json::Value) -> ThreadEventRow {
    ThreadEventRow {
        sequence: 1,
        event_type: event_type.to_string(),
        payload,
        created: Utc::now(),
        event_id: Uuid::new_v4(),
    }
}

#[test]
fn the_threads_router_builds_with_both_path_param_names() {
    let _router = super::router();
}

#[test]
fn read_time_strip_replaces_image_content_in_tool_result() {
    let huge_b64 = "A".repeat(2 * 1024 * 1024);
    let mut row = row(
        "ToolResult",
        json!({
            "name": "read_file",
            "result": format!("[IMAGE_CONTENT:image/png]\n{}", huge_b64),
            "images": [],
        }),
    );
    let original_size = row.payload["result"].as_str().unwrap().len();
    assert!(original_size > 1_000_000, "setup: payload should be huge");

    strip_image_content_in_tool_result(&mut row);

    let stripped = row.payload["result"].as_str().unwrap();
    assert!(stripped.len() < 100, "stripped to {} bytes", stripped.len());
    assert!(stripped.contains("image/png"));
}

#[test]
fn read_time_strip_leaves_non_image_tool_results_alone() {
    let mut row = row(
        "ToolResult",
        json!({ "name": "list_files", "result": "file1.txt\nfile2.txt", "images": [] }),
    );
    strip_image_content_in_tool_result(&mut row);
    assert_eq!(row.payload["result"], "file1.txt\nfile2.txt");
}

#[test]
fn read_time_strip_ignores_non_tool_result_events() {
    let mut row = row(
        "MessageReceived",
        json!({ "text": "[IMAGE_CONTENT:image/png]\nABCD" }),
    );
    let before = row.payload.clone();
    strip_image_content_in_tool_result(&mut row);
    assert_eq!(row.payload, before, "unrelated events untouched");
}

#[test]
fn read_time_strip_handles_missing_result_field() {
    let mut row = row("ToolResult", json!({ "name": "x", "images": [] }));
    let before = row.payload.clone();
    strip_image_content_in_tool_result(&mut row);
    assert_eq!(row.payload, before, "missing result field is a no-op");
}

#[test]
fn read_time_strip_replaces_app_capture_in_tool_result() {
    let huge_b64 = "A".repeat(2 * 1024 * 1024);
    let mut row = row(
        "ToolResult",
        json!({
            "name": "capture_app",
            "result": format!("[APP_CAPTURE:{}]\nDOM snapshot:\n<html>hi</html>", huge_b64),
            "images": [],
        }),
    );
    assert!(row.payload["result"].as_str().unwrap().len() > 1_000_000);

    strip_app_capture_in_tool_result(&mut row);

    let stripped = row.payload["result"].as_str().unwrap();
    assert!(stripped.len() < 200, "stripped to {} bytes", stripped.len());
    assert!(
        stripped.contains("<html>hi</html>"),
        "the DOM is the part worth keeping, got: {}",
        stripped
    );
    assert!(!stripped.contains(&huge_b64));
}

#[test]
fn read_time_app_capture_strip_leaves_other_results_alone() {
    let mut row = row(
        "ToolResult",
        json!({ "name": "list_files", "result": "file1.txt", "images": [] }),
    );
    strip_app_capture_in_tool_result(&mut row);
    assert_eq!(row.payload["result"], "file1.txt");
}

#[test]
fn combined_strip_covers_both_sentinels() {
    let b64 = "A".repeat(2000);

    let mut image_row = row(
        "ToolResult",
        json!({ "name": "read_file", "result": format!("[IMAGE_CONTENT:image/png]\n{}", b64) }),
    );
    strip_inline_image_payloads(&mut image_row);
    assert!(!image_row.payload["result"].as_str().unwrap().contains(&b64));

    let mut capture_row = row(
        "ToolResult",
        json!({ "name": "capture_app", "result": format!("[APP_CAPTURE:{}]\nDOM", b64) }),
    );
    strip_inline_image_payloads(&mut capture_row);
    assert!(!capture_row.payload["result"]
        .as_str()
        .unwrap()
        .contains(&b64));
}

#[test]
fn combined_strip_works_on_the_lazy_fetch_row_type() {
    let b64 = "A".repeat(2000);
    let mut event_row = crate::core::events::EventRow::new(
        "ToolResult",
        json!({ "name": "capture_app", "result": format!("[APP_CAPTURE:{}]\nDOM", b64) }),
    );

    strip_inline_image_payloads(&mut event_row);

    assert!(!event_row.payload["result"].as_str().unwrap().contains(&b64));
}

#[test]
fn context_capture_strip_drops_sections_and_tools_stamps_marker() {
    let mut row = row(
        "ContextCaptured",
        json!({
            "producer": "main_llm",
            "model": "claude-opus-4-7",
            "context_window": 200_000,
            "sections": [
                { "name": "system", "budget_delta_chars": 10_000, "content_chars": 10_000, "content": "A".repeat(10_000) },
                { "name": "history", "budget_delta_chars": 5_000, "content_chars": 5_000 },
            ],
            "tools": ["search", "edit"],
            "estimated_total_tokens": 4_200,
            "usage": { "input_tokens": 4_100, "output_tokens": 50, "cache_read_tokens": 0, "cache_creation_tokens": 0 },
            "trimmed": false,
        }),
    );
    strip_context_capture_sections(&mut row);
    let obj = row.payload.as_object().unwrap();
    assert!(!obj.contains_key("sections"), "sections must be dropped");
    assert!(!obj.contains_key("tools"), "tools must be dropped");
    assert_eq!(obj.get("sections_stripped"), Some(&json!(true)));
    assert_eq!(obj.get("producer"), Some(&json!("main_llm")));
    assert_eq!(obj.get("model"), Some(&json!("claude-opus-4-7")));
    assert_eq!(obj.get("context_window"), Some(&json!(200_000)));
    assert_eq!(obj.get("estimated_total_tokens"), Some(&json!(4_200)));
    assert!(obj.get("usage").is_some(), "usage preserved");
}

#[test]
fn a_stored_char_count_reaches_the_client_as_the_budget_delta() {
    let mut sections = json!([
        { "name": "System Instructions", "char_count": 49_380 },
        { "name": "Conversation", "char_count": 500 },
    ]);
    rename_legacy_section_size(&mut sections);
    assert_eq!(sections[0]["budget_delta_chars"], 49_380);
    assert_eq!(sections[1]["budget_delta_chars"], 500);
    assert!(sections[0].get("char_count").is_none());
    assert!(
        sections[0].get("content_chars").is_none(),
        "nobody measured the content size when this row was written"
    );
}

#[test]
fn a_current_row_passes_through_the_rename_untouched() {
    let mut sections = json!([
        { "name": "Conversation", "budget_delta_chars": 600, "content_chars": 645_368 },
        { "name": "Odd", "budget_delta_chars": 7, "char_count": 9 },
    ]);
    let before = sections.clone();
    rename_legacy_section_size(&mut sections);
    assert_eq!(sections, before);
}

#[test]
fn the_payload_arm_renames_a_legacy_assembled_row() {
    let mut payload = json!({
        "model": "claude-opus-4-7",
        "sections": [{ "name": "System Instructions", "char_count": 147_800 }],
        "tools": [],
    });
    rename_legacy_section_size_in_payload(&mut payload);
    assert_eq!(payload["sections"][0]["budget_delta_chars"], 147_800);
}

#[test]
fn the_rename_is_a_no_op_on_a_payload_with_nothing_to_rename() {
    let mut stripped = json!({ "sections_stripped": true });
    rename_legacy_section_size_in_payload(&mut stripped);
    assert_eq!(stripped, json!({ "sections_stripped": true }));

    let mut corrupt = json!({ "sections": "not an array" });
    rename_legacy_section_size_in_payload(&mut corrupt);
    assert_eq!(corrupt, json!({ "sections": "not an array" }));
}

#[test]
fn context_capture_strip_ignores_other_event_types() {
    let mut row = row(
        "ToolCalled",
        json!({ "name": "do_thing", "args": {}, "sections": ["should_not_be_touched"] }),
    );
    let before = row.payload.clone();
    strip_context_capture_sections(&mut row);
    assert_eq!(row.payload, before);
}

#[test]
fn context_capture_strip_is_idempotent() {
    let mut row = row(
        "ContextCaptured",
        json!({
            "producer": "main_llm",
            "model": "m",
            "context_window": 1,
            "sections": [],
            "tools": [],
            "estimated_total_tokens": 0,
            "trimmed": false,
        }),
    );
    strip_context_capture_sections(&mut row);
    let after_first = row.payload.clone();
    strip_context_capture_sections(&mut row);
    assert_eq!(row.payload, after_first, "second call is a no-op");
}

#[test]
fn tool_result_strip_drops_result_keeps_name_and_images_stamps_marker() {
    let huge_output = "bash output line\n".repeat(10_000);
    let mut row = row(
        "ToolResult",
        json!({
            "name": "run_bash",
            "result": huge_output,
            "images": ["abc123", "def456"],
            "success": false,
            "outcome": "error",
            "failure_kind": "routine",
            "summary": "Command exited with code 1",
        }),
    );
    strip_tool_result_content(&mut row);
    let obj = row.payload.as_object().unwrap();
    assert!(!obj.contains_key("result"), "result must be dropped");
    assert_eq!(obj.get("result_stripped"), Some(&json!(true)));
    assert_eq!(obj.get("name"), Some(&json!("run_bash")));
    assert_eq!(obj.get("images"), Some(&json!(["abc123", "def456"])));
    assert_eq!(obj.get("failure_kind"), Some(&json!("routine")));
    assert_eq!(obj.get("success"), Some(&json!(false)));
    assert_eq!(obj.get("outcome"), Some(&json!("error")));
    assert_eq!(
        obj.get("summary"),
        Some(&json!("Command exited with code 1"))
    );
}

#[test]
fn tool_result_strip_keeps_a_retry_link() {
    let first = uuid::Uuid::new_v4();
    let retry = uuid::Uuid::new_v4();
    let mut row = row(
        "ToolResult",
        json!({
            "name": "http_request",
            "result": "schedule",
            "tool_called_event_id": retry,
            "retry_of_tool_called_event_id": first,
        }),
    );
    strip_tool_result_content(&mut row);
    assert_eq!(row.payload["result_stripped"], true);
    assert_eq!(row.payload["tool_called_event_id"], json!(retry));
    assert_eq!(row.payload["retry_of_tool_called_event_id"], json!(first));
}

#[test]
fn tool_result_strip_ignores_other_event_types() {
    let mut row = row(
        "ContextCaptured",
        json!({ "producer": "main_llm", "result": "should_not_be_touched" }),
    );
    let before = row.payload.clone();
    strip_tool_result_content(&mut row);
    assert_eq!(row.payload, before);
}

#[test]
fn tool_result_strip_is_idempotent() {
    let mut row = row(
        "ToolResult",
        json!({ "name": "x", "result": "out", "images": [] }),
    );
    strip_tool_result_content(&mut row);
    let after_first = row.payload.clone();
    strip_tool_result_content(&mut row);
    assert_eq!(row.payload, after_first, "second call is a no-op");
}

#[test]
fn tool_result_strip_handles_missing_result_field() {
    let mut row = row("ToolResult", json!({ "name": "x", "images": ["abc"] }));
    strip_tool_result_content(&mut row);
    let obj = row.payload.as_object().unwrap();
    assert!(!obj.contains_key("result"), "no result to begin with");
    assert_eq!(obj.get("result_stripped"), Some(&json!(true)));
    assert_eq!(obj.get("images"), Some(&json!(["abc"])));
}

#[test]
fn tool_result_strip_covers_the_coding_agent_channel() {
    let huge_output = "bash output line\n".repeat(10_000);
    let mut row = row(
        "CodingAgentToolResult",
        json!({
            "name": "Bash", "result": huge_output, "tool_use_id": "tu-A",
            "success": false, "outcome": "error", "failure_kind": "routine",
            "summary": "Command exited with code 1",
        }),
    );
    strip_tool_result_content(&mut row);
    let obj = row.payload.as_object().unwrap();
    assert!(!obj.contains_key("result"), "result must be dropped");
    assert_eq!(obj.get("result_stripped"), Some(&json!(true)));
    assert_eq!(obj.get("name"), Some(&json!("Bash")));
    assert_eq!(obj.get("tool_use_id"), Some(&json!("tu-A")));
    assert_eq!(obj.get("failure_kind"), Some(&json!("routine")));
    assert_eq!(obj.get("success"), Some(&json!(false)));
    assert_eq!(obj.get("outcome"), Some(&json!("error")));
    assert_eq!(
        obj.get("summary"),
        Some(&json!("Command exited with code 1"))
    );
}

#[test]
fn an_old_200_char_coding_agent_result_is_served_with_a_note() {
    let preview = "x".repeat(199) + "é";
    let mut row = row(
        "CodingAgentToolResult",
        json!({ "name": "", "result": preview.clone() }),
    );
    label_legacy_coding_agent_preview(&mut row);
    assert_eq!(
        row.payload["result"],
        json!(format!("{preview}{LEGACY_PREVIEW_NOTE}"))
    );
}

#[test]
fn a_whole_coding_agent_result_is_served_as_stored() {
    for result in ["x".repeat(199), "x".repeat(201), "x".repeat(5_000)] {
        let mut row = row(
            "CodingAgentToolResult",
            json!({ "name": "Bash", "result": result.clone() }),
        );
        label_legacy_coding_agent_preview(&mut row);
        assert_eq!(row.payload["result"], json!(result));
    }
}

#[test]
fn a_chat_tool_result_of_200_chars_gets_no_note() {
    let mut row = row(
        "ToolResult",
        json!({ "name": "read_file", "result": "x".repeat(200) }),
    );
    label_legacy_coding_agent_preview(&mut row);
    assert_eq!(row.payload["result"], json!("x".repeat(200)));
}

#[test]
fn combined_strip_covers_the_coding_agent_channel() {
    let b64 = "A".repeat(2000);
    let mut image_row = row(
        "CodingAgentToolResult",
        json!({ "name": "Read", "result": format!("[IMAGE_CONTENT:image/png]\n{}", b64) }),
    );
    strip_inline_image_payloads(&mut image_row);
    assert!(!image_row.payload["result"].as_str().unwrap().contains(&b64));

    let mut capture_row = row(
        "CodingAgentToolResult",
        json!({ "name": "Read", "result": format!("[APP_CAPTURE:{}]\nDOM", b64) }),
    );
    strip_inline_image_payloads(&mut capture_row);
    assert!(!capture_row.payload["result"]
        .as_str()
        .unwrap()
        .contains(&b64));
}

#[test]
fn tool_call_strip_drops_args_keeps_the_label_fields_stamps_marker() {
    let mut row = row(
        "CodingAgentToolCalled",
        json!({
            "name": "Write",
            "description": "Write shell.css",
            "args": { "file_path": "/a/shell.css", "content": "x".repeat(90_000) },
            "tool_use_id": "tu-A",
            "coding_agent": "claude-code",
        }),
    );
    strip_tool_call_args(&mut row);
    let obj = row.payload.as_object().unwrap();
    assert!(!obj.contains_key("args"), "args must be dropped");
    assert_eq!(obj.get("args_stripped"), Some(&json!(true)));
    assert_eq!(obj.get("description"), Some(&json!("Write shell.css")));
    assert_eq!(obj.get("name"), Some(&json!("Write")));
    assert_eq!(obj.get("tool_use_id"), Some(&json!("tu-A")));
}

#[test]
fn tool_call_strip_fills_a_missing_description_before_dropping_the_args() {
    let mut row = row(
        "CodingAgentToolCalled",
        json!({ "name": "Read", "args": { "file_path": "/a/b/main.rs" } }),
    );
    strip_tool_call_args(&mut row);
    assert_eq!(row.payload.get("description"), Some(&json!("Read main.rs")));
    assert!(!row.payload.as_object().unwrap().contains_key("args"));
}

#[test]
fn tool_call_strip_treats_an_empty_description_as_missing() {
    let mut row = row(
        "CodingAgentToolCalled",
        json!({ "name": "Bash", "description": "", "args": { "command": "git status" } }),
    );
    strip_tool_call_args(&mut row);
    assert_eq!(
        row.payload.get("description"),
        Some(&json!("Run git status"))
    );
}

#[test]
fn tool_call_strip_is_idempotent() {
    let mut row = row(
        "CodingAgentToolCalled",
        json!({ "name": "Read", "args": { "file_path": "/a/b.rs" } }),
    );
    strip_tool_call_args(&mut row);
    let after_first = row.payload.clone();
    strip_tool_call_args(&mut row);
    assert_eq!(row.payload, after_first, "second call is a no-op");
}

#[test]
fn tool_call_strip_ignores_other_event_types() {
    for event_type in ["ContextCaptured", "MessageReceived", "ToolResult"] {
        let mut row = row(
            event_type,
            json!({ "name": "write_file", "args": { "path": "notes.md" } }),
        );
        let before = row.payload.clone();
        strip_tool_call_args(&mut row);
        assert_eq!(row.payload, before, "{event_type} must be untouched");
    }
}

use super::actions::refuse_event_waits_for_another_thread;
use crate::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
};
use axum::http::HeaderMap;

fn agent_headers(thread_id: Option<Uuid>) -> HeaderMap {
    init_agent_origin_secret("harden-test-secret".to_string());
    let mut h = HeaderMap::new();
    let token = mint_agent_origin_token(thread_id, 0, None)
        .expect("the secret is installed above, so minting cannot fail");
    h.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
    h
}

#[test]
fn an_agent_may_only_reach_its_own_thread_s_event_waits() {
    let mine = Uuid::new_v4();
    let theirs = Uuid::new_v4();

    assert!(
        refuse_event_waits_for_another_thread(&agent_headers(Some(mine)), mine).is_ok(),
        "its own thread is the whole point of the route"
    );

    let refused = refuse_event_waits_for_another_thread(&agent_headers(Some(mine)), theirs)
        .expect_err("another thread's id must be refused");
    assert_eq!(refused.0, axum::http::StatusCode::FORBIDDEN);
    assert!(refused.1.contains("event-waits"), "{}", refused.1);
}

#[test]
fn a_threadless_subprocess_is_refused_rather_than_given_every_thread() {
    let headers = agent_headers(None);
    assert!(
        refuse_event_waits_for_another_thread(&headers, Uuid::new_v4()).is_err(),
        "a caller with no thread of its own cannot act on one"
    );
}

#[test]
fn an_agent_may_only_ask_for_its_own_reply_to_be_read() {
    use super::actions::refuse_an_agent_from_another_thread;
    use super::read_request::READ_REQUEST_IS_THE_CALLERS;
    let mine = Uuid::new_v4();
    assert!(refuse_an_agent_from_another_thread(
        &agent_headers(Some(mine)),
        mine,
        READ_REQUEST_IS_THE_CALLERS
    )
    .is_ok());
    let refused = refuse_an_agent_from_another_thread(
        &agent_headers(Some(mine)),
        Uuid::new_v4(),
        READ_REQUEST_IS_THE_CALLERS,
    )
    .expect_err("another thread's id must be refused");
    assert_eq!(refused.0, axum::http::StatusCode::FORBIDDEN);
    assert!(refused.1.contains("lucidos request-read"), "{}", refused.1);
}

#[test]
fn an_agent_may_only_state_its_own_expected_wake() {
    use super::actions::refuse_an_agent_from_another_thread;
    use super::expected_wake::EXPECTED_WAKE_IS_THE_CALLERS;
    let mine = Uuid::new_v4();
    assert!(refuse_an_agent_from_another_thread(
        &agent_headers(Some(mine)),
        mine,
        EXPECTED_WAKE_IS_THE_CALLERS
    )
    .is_ok());
    let refused = refuse_an_agent_from_another_thread(
        &agent_headers(Some(mine)),
        Uuid::new_v4(),
        EXPECTED_WAKE_IS_THE_CALLERS,
    )
    .expect_err("another thread's id must be refused");
    assert_eq!(refused.0, axum::http::StatusCode::FORBIDDEN);
    assert!(refused.1.contains("lucidos expect-wake"), "{}", refused.1);
}

#[test]
fn an_untokened_caller_is_left_to_the_ordinary_local_api_rules() {
    assert!(refuse_event_waits_for_another_thread(&HeaderMap::new(), Uuid::new_v4()).is_ok());
}

#[cfg(test)]
async fn seed_parked_cc_thread(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    live_event_waits: i32,
    active_children: i32,
) {
    sqlx::query(
        "INSERT INTO thread_summaries
            (thread_id, is_coding_agent, status, coding_agent_change_state,
             live_event_wait_count, active_children_count)
         VALUES ($1, true, 'idle', 'proposed', $2, $3)",
    )
    .bind(thread_id)
    .bind(live_event_waits)
    .bind(active_children)
    .execute(pool)
    .await
    .expect("seed thread_summaries");
}

#[tokio::test]
async fn only_a_live_event_wait_refuses_apply_and_discard_server_side() {
    use crate::engine::thread_lifecycle::ThreadAction;
    use crate::test_support::{setup_test_db, teardown_test_db};

    let (pool, db_name) = setup_test_db().await;

    let subscribed = Uuid::new_v4();
    seed_parked_cc_thread(&pool, subscribed, 1, 0).await;
    let actions = super::available_thread_actions_for(&pool, subscribed)
        .await
        .expect("query the parked thread's actions");
    assert!(
        !actions.contains(&ThreadAction::Apply) && !actions.contains(&ThreadAction::Discard),
        "a thread holding a live event wait must not be resolvable: {:?}",
        actions
    );

    let subscribed_parent = Uuid::new_v4();
    seed_parked_cc_thread(&pool, subscribed_parent, 1, 2).await;
    let actions = super::available_thread_actions_for(&pool, subscribed_parent)
        .await
        .expect("query the subscribed parent's actions");
    assert!(
        !actions.contains(&ThreadAction::Apply) && !actions.contains(&ThreadAction::Discard),
        "a live event wait must gate whatever the children: {:?}",
        actions
    );

    let with_child = Uuid::new_v4();
    seed_parked_cc_thread(&pool, with_child, 0, 1).await;
    let actions = super::available_thread_actions_for(&pool, with_child)
        .await
        .expect("query the parent's actions");
    assert!(
        actions.contains(&ThreadAction::Apply) && actions.contains(&ThreadAction::Discard),
        "an active sub-thread alone must not withhold Apply or Discard: {:?}",
        actions
    );

    let settled = Uuid::new_v4();
    seed_parked_cc_thread(&pool, settled, 0, 0).await;
    let actions = super::available_thread_actions_for(&pool, settled)
        .await
        .expect("query the settled thread's actions");
    assert!(
        actions.contains(&ThreadAction::Apply) && actions.contains(&ThreadAction::Discard),
        "clearing the wait must restore both: {:?}",
        actions
    );

    teardown_test_db(&db_name).await;
}

#[test]
fn strips_args_from_a_chat_tool_call() {
    let mut row = row(
        "ToolCalled",
        json!({
            "name": "bash",
            "description": "Count the trace rows",
            "args": { "command": "python3 -c \"".to_string() + &"x".repeat(20_000) + "\"" },
        }),
    );
    strip_tool_call_args(&mut row);
    let obj = row.payload.as_object().unwrap();
    assert!(!obj.contains_key("args"), "args must be dropped");
    assert_eq!(obj.get("args_stripped"), Some(&json!(true)));
    assert_eq!(obj.get("description"), Some(&json!("Count the trace rows")));
    assert_eq!(obj.get("name"), Some(&json!("bash")));
}

#[test]
fn a_chat_tool_call_is_described_before_its_args_are_dropped() {
    let mut row = row(
        "ToolCalled",
        json!({
            "name": "read_file",
            "args": { "path": "artifacts/notes.md" },
        }),
    );
    strip_tool_call_args(&mut row);
    let obj = row.payload.as_object().unwrap();
    assert!(!obj.contains_key("args"), "args must be dropped");
    let described = obj
        .get("description")
        .and_then(|d| d.as_str())
        .unwrap_or_default();
    assert!(
        !described.is_empty(),
        "a stripped row must carry a description, or the step row reads as a bare tool name"
    );
}

#[test]
fn the_tool_call_predicate_covers_both_channels() {
    assert!(is_tool_call_event("ToolCalled"));
    assert!(is_tool_call_event("CodingAgentToolCalled"));
    assert!(!is_tool_call_event("ToolResult"));
    assert!(!is_tool_call_event("TextStreamed"));
}

#[test]
fn a_chat_tool_call_is_described_by_the_chat_describer() {
    let args = json!({ "path": "artifacts/notes.md" });
    let mut row = row("ToolCalled", json!({ "name": "read_file", "args": args }));
    strip_tool_call_args(&mut row);
    let described = row.payload["description"].as_str().unwrap_or_default();
    assert_eq!(
        described,
        crate::core::describe_tool("read_file", &json!({ "path": "artifacts/notes.md" })),
        "the chat describer names it"
    );
}

#[test]
fn a_coding_agent_call_is_described_by_the_coding_agent_describer() {
    let args = json!({ "file_path": "/a/shell.css", "content": "x" });
    let mut row = row(
        "CodingAgentToolCalled",
        json!({ "name": "Write", "args": args }),
    );
    strip_tool_call_args(&mut row);
    let described = row.payload["description"].as_str().unwrap_or_default();
    assert_eq!(
        described,
        crate::core::describe_cc_tool(
            "Write",
            &json!({ "file_path": "/a/shell.css", "content": "x" })
        ),
        "the coding-agent describer names it"
    );
}

#[test]
fn strip_tool_call_args_re_describes_when_description_echoes_raw_tool_name() {
    let mut raw_name = row(
        "CodingAgentToolCalled",
        json!({
            "name": "view",
            "description": "view",
            "args": { "path": "/repo/README.md" },
        }),
    );
    strip_tool_call_args(&mut raw_name);
    assert_eq!(raw_name.payload["description"], json!("Read README.md"));
    assert_eq!(raw_name.payload["args_stripped"], json!(true));
    assert!(raw_name.payload.get("args").is_none());

    let mut humanized = row(
        "CodingAgentToolCalled",
        json!({
            "name": "list_dir",
            "description": "List dir",
            "args": { "path": "/repo/crates" },
        }),
    );
    strip_tool_call_args(&mut humanized);
    assert_eq!(humanized.payload["description"], json!("List crates"));
    assert_eq!(humanized.payload["args_stripped"], json!(true));
    assert!(humanized.payload.get("args").is_none());
}

#[test]
fn the_image_prompt_survives_the_args_strip() {
    let mut row = row(
        "ToolCalled",
        json!({
            "name": "generate_image",
            "args": { "prompt": "a lighthouse in fog" },
        }),
    );
    strip_tool_call_args(&mut row);
    let obj = row.payload.as_object().unwrap();
    assert_eq!(obj["args"]["prompt"], json!("a lighthouse in fog"));
    assert!(
        !obj.contains_key("args_stripped"),
        "nothing was stripped, so nothing may claim it was"
    );
}

use crate::api::thread_reach::refuse_without_authority;
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, ThreadEvent};
use crate::test_support::{setup_test_db, teardown_test_db};

async fn two_top_threads(bus: &EventBus) -> (Uuid, Uuid) {
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    for thread_id in [a, b] {
        bus.emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "work".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: ActorMode::Human,
                model: None,
                reasoning_effort: None,
                origin: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .expect("seed thread");
    }
    (a, b)
}

#[tokio::test]
async fn a_token_for_one_thread_cannot_write_or_discard_another_thread_s_draft() {
    use crate::api::threads_compose::{COMPOSE_VERB, DISCARD_DRAFT_VERB};

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (a, b) = two_top_threads(&bus).await;

    for verb in [COMPOSE_VERB, DISCARD_DRAFT_VERB] {
        let err = refuse_without_authority(&bus, &agent_headers(Some(a)), Some(b), verb)
            .await
            .expect_err("a token for A must not touch B's draft");
        assert_eq!(err.status_code(), axum::http::StatusCode::FORBIDDEN);
        assert_eq!(err.reason(), "out_of_reach");

        for headers in [agent_headers(Some(b)), HeaderMap::new()] {
            assert!(
                refuse_without_authority(&bus, &headers, Some(b), verb)
                    .await
                    .is_ok(),
                "B itself and the user's device keep {verb:?}"
            );
        }
    }

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn only_the_owning_integrated_agent_can_record_a_decision_report_in_waking_modes() {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    let parent = crate::test_support::seed_coding_thread(bus, None).await;
    let state = crate::test_support::test_state(engine.clone(), workspace.path().into()).await;
    let router = super::router().with_state(state);
    for (mode, expected) in [
        ("wake", StatusCode::OK),
        ("wake-when-all-done", StatusCode::OK),
        ("no-wake", StatusCode::CONFLICT),
    ] {
        let child = crate::test_support::seed_coding_thread(bus, Some(parent)).await;
        sqlx::query("UPDATE thread_summaries SET wake_mode = $2, coding_agent_integrated = TRUE, parent_callback_pending = TRUE WHERE thread_id = $1")
            .bind(child).bind(mode).execute(&pool).await.unwrap();
        let decide = |caller, decision| {
            let mut request = Request::post(format!("/threads/{child}/wake-decision"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"wake": true, "decision": decision}).to_string(),
                ))
                .unwrap();
            request.headers_mut().extend(agent_headers(Some(caller)));
            router.clone().oneshot(request)
        };
        let plain = decide(child, false).await.unwrap();
        assert_eq!(plain.status(), StatusCode::OK);
        let plain: serde_json::Value =
            serde_json::from_slice(&to_bytes(plain.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(plain["status"], "declared");
        assert_eq!(
            decide(parent, true).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let response = decide(child, true).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(
            status,
            expected,
            "{mode}: {}",
            String::from_utf8_lossy(&bytes)
        );
        let events: Vec<serde_json::Value> = sqlx::query_scalar("SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ParentWakeRequested'")
            .bind(child).fetch_all(&pool).await.unwrap();
        if expected == StatusCode::OK {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0]["decision"], true);
            assert_eq!(events[0]["actor"]["source_thread_id"], child.to_string());
        } else {
            assert!(events.is_empty());
        }
    }
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn create_draft_route_saves_the_draft_under_its_token_caller() {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
    engine.model_registry().write().unwrap().insert(
        "mock".into(),
        crate::llm::model_registry::ModelRouting::single(crate::llm::ProviderKind::OpenAi, "mock"),
    );
    let (caller, _) = two_top_threads(&engine.event_bus).await;
    let state = crate::test_support::test_state(engine.clone(), workspace.path().into()).await;
    let router = super::router().with_state(state);
    let text = "Review this draft before sending.\n";
    let mut request = Request::post("/threads/drafts")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "mode": "lucidos",
                "text": text,
                "model": "mock",
                "retry_key": "route-test",
            })
            .to_string(),
        ))
        .unwrap();
    request.headers_mut().extend(agent_headers(Some(caller)));
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16_384).await.unwrap();
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["drafted_by"], caller.to_string());
    let draft: Uuid = body["thread_id"].as_str().unwrap().parse().unwrap();
    let saved: (String, Uuid) = sqlx::query_as(
        "SELECT compose_text, drafted_by_thread_id FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(draft)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(saved, (text.into(), caller));

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn a_before_cursor_needs_both_halves() {
    use super::events_snapshot::before_cursor;
    let now = Utc::now();
    assert_eq!(before_cursor(None, None).unwrap(), None);
    assert_eq!(before_cursor(Some(now), Some(7)).unwrap(), Some((now, 7)));
    for (created, seq) in [(Some(now), None), (None, Some(7))] {
        let (status, _) = before_cursor(created, seq).expect_err("one half alone is refused");
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
    }
}

#[test]
fn the_section_rename_is_gated_on_the_event_type() {
    use super::events_snapshot::rename_legacy_section_size_in_row;
    for event_type in ["ContextCaptured", "ContextAssembled"] {
        let mut r = row(event_type, json!({ "sections": [{ "char_count": 5 }] }));
        rename_legacy_section_size_in_row(&mut r);
        assert_eq!(r.payload["sections"][0]["budget_delta_chars"], 5);
    }
    let other = json!({ "sections": [{ "char_count": 5 }] });
    let mut r = row("MessageReceived", other.clone());
    rename_legacy_section_size_in_row(&mut r);
    assert_eq!(
        r.payload, other,
        "another event's sections key means something else"
    );
}

#[test]
fn a_context_capture_row_with_neither_key_is_not_served_as_empty() {
    use super::events_snapshot::context_capture_from_payload;
    let id = Uuid::new_v4();
    let (status, _) = context_capture_from_payload(&json!({ "model": "m" }), id)
        .err()
        .expect("a corrupted row must not become an empty 200");
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);

    let sections_only = context_capture_from_payload(&json!({ "sections": [] }), id).unwrap();
    assert_eq!(sections_only.tools, json!([]));
    let tools_only = context_capture_from_payload(&json!({ "tools": [] }), id).unwrap();
    assert_eq!(tools_only.sections, json!([]));

    let renamed =
        context_capture_from_payload(&json!({ "sections": [{ "char_count": 9 }] }), id).unwrap();
    assert_eq!(renamed.sections[0]["budget_delta_chars"], 9);
}
