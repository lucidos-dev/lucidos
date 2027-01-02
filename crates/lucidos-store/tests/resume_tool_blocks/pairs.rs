use chrono::Utc;
use lucidos_store::core::EventRow;
use serde_json::json;
use uuid::Uuid;

#[test]
fn build_resume_tool_blocks_emits_paired_tool_use_and_result_for_recent_tool() {
    let now = Utc::now();
    let tool_called_id = uuid::Uuid::new_v4();
    let events = vec![
        EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "MessageReceived".into(),
            payload: json!({"text": "Run the nightly pipeline."}),
            created: now,
            thread_id: None,
            sequence: Some(1),
        },
        EventRow {
            id: tool_called_id,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "read_file", "args": {"path": "x"}, "description": "Reading"}),
            created: now,
            thread_id: None,
            sequence: Some(2),
        },
        EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": "read_file", "result": "PROCEDURE BODY", "success": true}),
            created: now,
            thread_id: None,
            sequence: Some(3),
        },
        EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ResponseGenerated".into(),
            payload: json!({"text": "I see the procedure"}),
            created: now,
            thread_id: None,
            sequence: Some(4),
        },
    ];
    let (blocks, _skip_ids) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        3,
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        blocks.len(),
        2,
        "expect assistant ToolUse + user ToolResult"
    );

    use lucidos_store::llm::{ContentBlock, MessageContent};
    match &blocks[0].content {
        MessageContent::Blocks(b) => match &b[0] {
            ContentBlock::ToolUse {
                id, name, input, ..
            } => {
                assert_eq!(name, "read_file");
                assert_eq!(input["path"], "x");
                assert!(id.starts_with("evt-"), "id should be synthesized: {}", id);
            }
            _ => panic!("expected ToolUse block"),
        },
        _ => panic!("expected Blocks content"),
    }
    match &blocks[1].content {
        MessageContent::Blocks(b) => match &b[0] {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
            } => {
                assert!(tool_use_id.starts_with("evt-"));
                assert!(
                    content.contains("PROCEDURE BODY"),
                    "result body should be verbatim, got: {}",
                    content
                );
            }
            _ => panic!("expected ToolResult block"),
        },
        _ => panic!("expected Blocks content"),
    }
}

#[test]
fn resume_preserves_the_outcome_of_a_persisted_tool_result() {
    use lucidos_store::llm::{ContentBlock, MessageContent};

    let call_id = uuid::Uuid::new_v4();
    let now = chrono::Utc::now();
    let events = [
        EventRow {
            id: call_id,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "http_request", "args": {}}),
            created: now,
            thread_id: None,
            sequence: Some(1),
        },
        EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({
                "name": "http_request", "result": "response data", "success": true,
                "tool_called_event_id": call_id, "outcome": "partial",
                "summary": "Rate-limited (HTTP 429); retry succeeded"
            }),
            created: now,
            thread_id: None,
            sequence: Some(2),
        },
    ];
    let (messages, _) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        1,
        &std::collections::HashSet::new(),
    );
    let MessageContent::Blocks(blocks) = &messages[1].content else {
        panic!("expected a paired tool result");
    };
    let handle = lucidos_store::core::store::synthesize_tool_use_id(&call_id);
    assert!(
        matches!(
            &blocks[0], ContentBlock::ToolResult { tool_use_id, content }
            if tool_use_id == &handle
                && content == &format!("[tool_outcome: partial] Rate-limited (HTTP 429); retry succeeded\nresponse data\n[{handle}]")
        ),
        "{blocks:?}"
    );
}

#[test]
fn a_retired_execute_intent_pair_still_replays_on_resume() {
    use lucidos_store::llm::{ContentBlock, MessageContent};
    let now = chrono::Utc::now();
    let row = |event_type: &str, payload: serde_json::Value, sequence| EventRow {
        id: uuid::Uuid::new_v4(),
        event_type: event_type.into(),
        payload,
        created: now,
        thread_id: None,
        sequence: Some(sequence),
    };
    let events = vec![
        row("MessageReceived", json!({"text": "Check my calendar."}), 1),
        row(
            "ToolCalled",
            json!({"name": "execute_intent", "args": {"intent_id": "calendar/check"}}),
            2,
        ),
        row(
            "ToolResult",
            json!({"name": "execute_intent", "result": "Calendar is clear.", "success": true}),
            3,
        ),
        row(
            "ResponseGenerated",
            json!({"text": "Your calendar is clear."}),
            4,
        ),
    ];
    let (blocks, _skip_ids) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        3,
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        blocks.len(),
        2,
        "expect assistant ToolUse + user ToolResult"
    );
    let MessageContent::Blocks(call) = &blocks[0].content else {
        panic!("expected Blocks content");
    };
    assert!(
        matches!(&call[0], ContentBlock::ToolUse { name, input, .. }
            if name == "execute_intent" && input["intent_id"] == "calendar/check"),
        "{call:?}"
    );
    let MessageContent::Blocks(result) = &blocks[1].content else {
        panic!("expected Blocks content");
    };
    assert!(
        matches!(&result[0], ContentBlock::ToolResult { content, .. }
            if content.contains("Calendar is clear.")),
        "{result:?}"
    );
}

#[test]
fn build_resume_tool_blocks_returns_empty_when_no_tools() {
    let now = Utc::now();
    let events = vec![EventRow {
        id: uuid::Uuid::new_v4(),
        event_type: "MessageReceived".into(),
        payload: json!({"text": "hi"}),
        created: now,
        thread_id: None,
        sequence: Some(1),
    }];
    let (blocks, skip_ids) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        3,
        &std::collections::HashSet::new(),
    );
    assert!(blocks.is_empty());
    assert!(skip_ids.is_empty());
}

#[test]
fn build_resume_tool_blocks_caps_at_n() {
    let now = Utc::now();
    let mut events = Vec::new();
    for i in 0..5_i64 {
        events.push(EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolCalled".into(),
            payload: json!({"name": format!("tool_{}", i), "args": {}, "description": "d"}),
            created: now + chrono::Duration::seconds(i * 2),
            thread_id: None,
            sequence: Some(i * 2 + 1),
        });
        events.push(EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": format!("tool_{}", i), "result": format!("result_{}", i), "success": true}),
            created: now + chrono::Duration::seconds(i * 2 + 1),
            thread_id: None,
            sequence: Some(i * 2 + 2),
        });
    }
    let (blocks, _skip_ids) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        2,
        &std::collections::HashSet::new(),
    );
    assert_eq!(blocks.len(), 4, "2 pairs * 2 messages each");

    use lucidos_store::llm::{ContentBlock, MessageContent};
    match &blocks[2].content {
        MessageContent::Blocks(b) => match &b[0] {
            ContentBlock::ToolUse { name, .. } => assert_eq!(name, "tool_4"),
            _ => panic!("expected ToolUse"),
        },
        _ => panic!("expected Blocks"),
    }
}

#[test]
fn build_resume_tool_blocks_drop_an_old_load_knowhow_like_any_tool() {
    let now = Utc::now();
    let mut events = Vec::new();
    events.push(EventRow {
        id: uuid::Uuid::new_v4(),
        event_type: "ToolCalled".into(),
        payload: json!({"name": "load_knowhow", "args": {"id": "recipe"}, "description": "Loading recipe"}),
        created: now,
        thread_id: None,
        sequence: Some(1),
    });
    events.push(EventRow {
        id: uuid::Uuid::new_v4(),
        event_type: "ToolResult".into(),
        payload: json!({"name": "load_knowhow", "result": "RECIPE BODY", "success": true}),
        created: now + chrono::Duration::seconds(1),
        thread_id: None,
        sequence: Some(2),
    });
    for i in 0..5_i64 {
        events.push(EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolCalled".into(),
            payload: json!({"name": format!("tool_{}", i), "args": {}, "description": "d"}),
            created: now + chrono::Duration::seconds(2 + i * 2),
            thread_id: None,
            sequence: Some(2 + i * 2 + 1),
        });
        events.push(EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": format!("tool_{}", i), "result": format!("r_{}", i), "success": true}),
            created: now + chrono::Duration::seconds(2 + i * 2 + 1),
            thread_id: None,
            sequence: Some(2 + i * 2 + 2),
        });
    }

    let (blocks, _skip_ids) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        2,
        &std::collections::HashSet::new(),
    );
    assert_eq!(blocks.len(), 4, "2 most recent pairs * 2 messages each");

    use lucidos_store::llm::{ContentBlock, MessageContent};
    let names: Vec<String> = blocks
        .iter()
        .filter_map(|m| {
            if let MessageContent::Blocks(b) = &m.content {
                if let ContentBlock::ToolUse { name, .. } = &b[0] {
                    return Some(name.clone());
                }
            }
            None
        })
        .collect();
    assert_eq!(names, vec!["tool_3".to_string(), "tool_4".into()]);

    let body_present = blocks.iter().any(|m| {
        if let MessageContent::Blocks(b) = &m.content {
            if let ContentBlock::ToolResult { content, .. } = &b[0] {
                return content.contains("RECIPE BODY");
            }
        }
        false
    });
    assert!(
        !body_present,
        "an old knowhow body must not ride in the resume blocks"
    );
}

#[test]
fn build_resume_tool_blocks_skip_set_contains_only_emitted_pairs() {
    let now = Utc::now();
    let mut events = Vec::new();
    let mut tool_called_ids = Vec::new();
    for i in 0..5_i64 {
        let id = uuid::Uuid::new_v4();
        tool_called_ids.push(id);
        events.push(EventRow {
            id,
            event_type: "ToolCalled".into(),
            payload: json!({"name": format!("tool_{}", i), "args": {}, "description": "d"}),
            created: now + chrono::Duration::seconds(i * 2),
            thread_id: None,
            sequence: Some(i * 2 + 1),
        });
        events.push(EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": format!("tool_{}", i), "result": format!("r_{}", i), "success": true}),
            created: now + chrono::Duration::seconds(i * 2 + 1),
            thread_id: None,
            sequence: Some(i * 2 + 2),
        });
    }
    let (_blocks, skip_ids) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        2,
        &std::collections::HashSet::new(),
    );
    assert_eq!(skip_ids.len(), 2);
    assert!(skip_ids.contains(&tool_called_ids[3].to_string()));
    assert!(skip_ids.contains(&tool_called_ids[4].to_string()));
    assert!(!skip_ids.contains(&tool_called_ids[0].to_string()));
    assert!(!skip_ids.contains(&tool_called_ids[1].to_string()));
    assert!(!skip_ids.contains(&tool_called_ids[2].to_string()));
}

#[test]
fn build_resume_tool_blocks_pairs_interleaved_tools_correctly() {
    let now = Utc::now();
    let t1_called = uuid::Uuid::new_v4();
    let t2_called = uuid::Uuid::new_v4();
    let events = vec![
        EventRow {
            id: t1_called,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "tool_a", "args": {"x": 1}, "description": "d"}),
            created: now,
            thread_id: None,
            sequence: Some(1),
        },
        EventRow {
            id: t2_called,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "tool_b", "args": {"y": 2}, "description": "d"}),
            created: now + chrono::Duration::seconds(1),
            thread_id: None,
            sequence: Some(2),
        },
        EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": "tool_a", "result": "result_a", "success": true}),
            created: now + chrono::Duration::seconds(2),
            thread_id: None,
            sequence: Some(3),
        },
        EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": "tool_b", "result": "result_b", "success": true}),
            created: now + chrono::Duration::seconds(3),
            thread_id: None,
            sequence: Some(4),
        },
    ];
    let (blocks, _skip_ids) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        5,
        &std::collections::HashSet::new(),
    );
    assert_eq!(blocks.len(), 4);
    use lucidos_store::llm::{ContentBlock, MessageContent};
    let (use_a_id, use_a_input) = match &blocks[0].content {
        MessageContent::Blocks(b) => match &b[0] {
            ContentBlock::ToolUse {
                id, name, input, ..
            } => {
                assert_eq!(name, "tool_a");
                (id.clone(), input.clone())
            }
            _ => panic!("expected ToolUse"),
        },
        _ => panic!("expected Blocks"),
    };
    assert_eq!(use_a_input["x"], 1);
    let result_a_id = match &blocks[1].content {
        MessageContent::Blocks(b) => match &b[0] {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
            } => {
                assert!(content.contains("result_a"));
                tool_use_id.clone()
            }
            _ => panic!("expected ToolResult"),
        },
        _ => panic!("expected Blocks"),
    };
    assert_eq!(use_a_id, result_a_id, "tool_a's use+result must share id");
    match &blocks[2].content {
        MessageContent::Blocks(b) => match &b[0] {
            ContentBlock::ToolUse { name, input, .. } => {
                assert_eq!(name, "tool_b");
                assert_eq!(input["y"], 2);
            }
            _ => panic!("expected ToolUse"),
        },
        _ => panic!("expected Blocks"),
    }
}

#[test]
fn build_resume_tool_blocks_with_skip_ids_excludes_dismissed_tool_pair() {
    let now = Utc::now();
    let tool_a_called = Uuid::new_v4();
    let events = vec![
        EventRow {
            id: tool_a_called,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "tool_a", "args": {}, "description": "d"}),
            created: now,
            thread_id: None,
            sequence: Some(1),
        },
        EventRow {
            id: Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": "tool_a", "result": "result_a", "success": true}),
            created: now + chrono::Duration::seconds(1),
            thread_id: None,
            sequence: Some(2),
        },
        EventRow {
            id: Uuid::new_v4(),
            event_type: "ContextDismissed".into(),
            payload: json!({"dismissed_event_id": tool_a_called.to_string()}),
            created: now + chrono::Duration::seconds(2),
            thread_id: None,
            sequence: Some(3),
        },
    ];
    let (blocks, skip_ids) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        5,
        &std::collections::HashSet::new(),
    );
    assert!(blocks.is_empty(), "dismissed pair should be excluded");
    assert!(
        skip_ids.is_empty(),
        "dismissed pair must NOT survive in skip_ids — the agent asked the entry to be gone, not just shrunk"
    );
}

#[test]
fn build_resume_tool_blocks_with_skip_ids_keeps_undismissed_tool_pair() {
    let now = Utc::now();
    let tool_a_called = Uuid::new_v4();
    let tool_b_called = Uuid::new_v4();
    let events = vec![
        EventRow {
            id: tool_a_called,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "tool_a", "args": {}, "description": "d"}),
            created: now,
            thread_id: None,
            sequence: Some(1),
        },
        EventRow {
            id: Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": "tool_a", "result": "result_a", "success": true}),
            created: now + chrono::Duration::seconds(1),
            thread_id: None,
            sequence: Some(2),
        },
        EventRow {
            id: tool_b_called,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "tool_b", "args": {}, "description": "d"}),
            created: now + chrono::Duration::seconds(2),
            thread_id: None,
            sequence: Some(3),
        },
        EventRow {
            id: Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": "tool_b", "result": "result_b", "success": true}),
            created: now + chrono::Duration::seconds(3),
            thread_id: None,
            sequence: Some(4),
        },
        EventRow {
            id: Uuid::new_v4(),
            event_type: "ContextDismissed".into(),
            payload: json!({"dismissed_event_id": tool_a_called.to_string()}),
            created: now + chrono::Duration::seconds(4),
            thread_id: None,
            sequence: Some(5),
        },
    ];
    let (blocks, skip_ids) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        5,
        &std::collections::HashSet::new(),
    );
    assert_eq!(blocks.len(), 2, "undismissed pair should survive");
    assert_eq!(skip_ids.len(), 1, "skip set has only the surviving pair");
    assert!(
        skip_ids.contains(&tool_b_called.to_string()),
        "surviving tool's id must be in skip set: {:?}",
        skip_ids
    );
    assert!(
        !skip_ids.contains(&tool_a_called.to_string()),
        "dismissed tool's id must NOT appear in skip set: {:?}",
        skip_ids
    );
}

#[test]
fn build_resume_tool_blocks_with_skip_ids_dismissal_works_regardless_of_order() {
    let now = Utc::now();
    let tool_called = Uuid::new_v4();
    let events = vec![
        EventRow {
            id: Uuid::new_v4(),
            event_type: "ContextDismissed".into(),
            payload: json!({"dismissed_event_id": tool_called.to_string()}),
            created: now,
            thread_id: None,
            sequence: Some(1),
        },
        EventRow {
            id: tool_called,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "tool_x", "args": {}, "description": "d"}),
            created: now + chrono::Duration::seconds(1),
            thread_id: None,
            sequence: Some(2),
        },
        EventRow {
            id: Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": "tool_x", "result": "result_x", "success": true}),
            created: now + chrono::Duration::seconds(2),
            thread_id: None,
            sequence: Some(3),
        },
    ];
    let (blocks, skip_ids) = lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(
        &events,
        5,
        &std::collections::HashSet::new(),
    );
    assert!(blocks.is_empty(), "dismissed pair should still be excluded");
    assert!(skip_ids.is_empty());
}

#[test]
fn every_rebuilt_tool_result_carries_its_event_address() {
    use lucidos_store::llm::{ContentBlock, MessageContent};
    let now = Utc::now();
    let plain_id = uuid::Uuid::new_v4();
    let orphan_id = uuid::Uuid::new_v4();
    let knowhow_id = uuid::Uuid::new_v4();
    let events = vec![
        EventRow {
            id: knowhow_id,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "load_knowhow", "args": {"id": "recipe"}}),
            created: now,
            thread_id: None,
            sequence: Some(1),
        },
        EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": "load_knowhow", "result": "BODY", "success": true}),
            created: now + chrono::Duration::seconds(1),
            thread_id: None,
            sequence: Some(2),
        },
        EventRow {
            id: plain_id,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "read_file", "args": {}}),
            created: now + chrono::Duration::seconds(2),
            thread_id: None,
            sequence: Some(3),
        },
        EventRow {
            id: uuid::Uuid::new_v4(),
            event_type: "ToolResult".into(),
            payload: json!({"name": "read_file", "result": "file body", "success": true}),
            created: now + chrono::Duration::seconds(3),
            thread_id: None,
            sequence: Some(4),
        },
        EventRow {
            id: orphan_id,
            event_type: "ToolCalled".into(),
            payload: json!({"name": "run_bash", "args": {}}),
            created: now + chrono::Duration::seconds(4),
            thread_id: None,
            sequence: Some(5),
        },
    ];
    let mut loaded = std::collections::HashSet::new();
    loaded.insert("recipe".to_string());
    let (blocks, _skip) =
        lucidos_store::core::store::build_resume_tool_blocks_with_skip_ids(&events, 3, &loaded);

    let results: Vec<(&String, &String)> = blocks
        .iter()
        .filter_map(|m| match &m.content {
            MessageContent::Blocks(b) => match b.first() {
                Some(ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                }) => Some((tool_use_id, content)),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 3, "one result per call, orphan included");

    for (tool_use_id, content) in results {
        let trailer = format!("[{tool_use_id}]");
        assert_eq!(
            content.lines().next_back().map(str::trim),
            Some(trailer.as_str()),
            "last line must be the result's own address; got:\n{content}"
        );
    }

    let bodies: Vec<String> = blocks
        .iter()
        .filter_map(|m| match &m.content {
            MessageContent::Blocks(b) => match b.first() {
                Some(ContentBlock::ToolResult { content, .. }) => Some(content.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert!(bodies.iter().any(|c| c.contains("[LOADED KNOWHOW]")));
    assert!(bodies
        .iter()
        .any(|c| c.contains(lucidos_store::llm::validate::ORPHAN_TOOL_RESULT_STUB)));
    assert!(bodies.iter().any(|c| c.contains("file body")));
}
