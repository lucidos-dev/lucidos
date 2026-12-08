use serde_json::json;
use uuid::Uuid;

use super::event;
use crate::engine::summary_tree::log::{
    cap, project, EntryKind, StoredEvent, ThreadKind, ENTRY_EVENT_TYPES, LOADED_KNOWHOW_POINTER,
    TURN_END_EVENT_TYPES,
};
use crate::engine::thread_events::{ActorMode, EventMeta};
use crate::llm::tool_names::LOAD_KNOWHOW;

fn stored(values: Vec<serde_json::Value>) -> Vec<StoredEvent> {
    values
        .into_iter()
        .map(|v| StoredEvent {
            id: Uuid::new_v4(),
            actor: EventMeta::from_payload(&v).actor,
            event: event(v),
        })
        .collect()
}

fn kinds_and_texts(kind: ThreadKind, values: Vec<serde_json::Value>) -> Vec<(EntryKind, String)> {
    project(kind, &stored(values))
        .entries
        .into_iter()
        .map(|e| (e.kind, e.text))
        .collect()
}

#[test]
fn a_device_actor_names_only_the_human_prompt() {
    let events = stored(vec![
        json!({"type": "MessageReceived", "text": "find the plan", "mode": "human",
            "actor": {"kind": "device", "device_id": "sending-device"}}),
        json!({"type": "ResponseGenerated", "text": "Here it is.",
            "actor": {"kind": "device", "device_id": "sending-device"}}),
        json!({"type": "MessageReceived", "text": "engine prompt", "mode": "engine",
            "actor": {"kind": "device", "device_id": "sending-device"}}),
        json!({"type": "MessageReceived", "text": "old message", "mode": "human"}),
    ]);
    let log = project(ThreadKind::LucidosAgent, &events);
    assert_eq!(
        log.entries[0].sender_device_id.as_deref(),
        Some("sending-device")
    );
    assert_eq!(log.entries[0].message(), "prompt (human): find the plan");
    assert!(log.entries[1..]
        .iter()
        .all(|entry| entry.sender_device_id.is_none()));
}

#[test]
fn a_lucidos_agent_turn_logs_at_full_fidelity() {
    let entries = kinds_and_texts(
        ThreadKind::LucidosAgent,
        vec![
            json!({"type": "MessageReceived", "text": "find the plan", "mode": "human"}),
            json!({"type": "ToolCalled", "name": "read_file", "args": {"path": "plan.md"}}),
            json!({"type": "ToolResult", "name": "read_file", "result": "# Plan"}),
            json!({"type": "TextStreamed", "text": "The plan has one heading."}),
            json!({"type": "ResponseGenerated", "text": "The plan has one heading."}),
        ],
    );
    assert_eq!(
        entries,
        vec![
            (
                EntryKind::Prompt(ActorMode::Human),
                "find the plan".to_string()
            ),
            (
                EntryKind::Call,
                r#"read_file {"path":"plan.md"}"#.to_string()
            ),
            (EntryKind::Result, "[read_file] # Plan".to_string()),
            (EntryKind::Response, "The plan has one heading.".to_string()),
        ]
    );
}

#[test]
fn a_load_knowhow_result_logs_a_pointer_not_the_body() {
    let body = "[SYSTEM-KNOWHOW: lucidos-cli]\nthe whole recipe";
    let missing = "System knowhow 'nope' not found.";
    let entries = kinds_and_texts(
        ThreadKind::LucidosAgent,
        vec![
            json!({"type": "MessageReceived", "text": "load it", "mode": "human"}),
            json!({"type": "ToolCalled", "name": LOAD_KNOWHOW, "args": {"id": "lucidos-cli"}}),
            json!({"type": "ToolResult", "name": LOAD_KNOWHOW, "result": body}),
            json!({"type": "ToolCalled", "name": LOAD_KNOWHOW, "args": {"id": "nope"}}),
            json!({"type": "ToolResult", "name": LOAD_KNOWHOW, "result": missing}),
            json!({"type": "ToolCalled", "name": LOAD_KNOWHOW, "args": {}}),
            json!({"type": "ToolResult", "name": LOAD_KNOWHOW, "result": "id is required", "success": false}),
        ],
    );
    let results: Vec<&str> = entries
        .iter()
        .filter(|(kind, _)| *kind == EntryKind::Result)
        .map(|(_, text)| text.as_str())
        .collect();
    assert_eq!(
        results,
        vec![
            format!("[{LOAD_KNOWHOW}] {LOADED_KNOWHOW_POINTER}").as_str(),
            format!("[{LOAD_KNOWHOW}] {missing}").as_str(),
            format!("[{LOAD_KNOWHOW}] id is required").as_str(),
        ]
    );
}

#[test]
fn a_rounds_text_deltas_are_one_entry() {
    let entries = kinds_and_texts(
        ThreadKind::LucidosAgent,
        vec![
            json!({"type": "MessageReceived", "text": "go", "mode": "human"}),
            json!({"type": "TextStreamed", "text": "First, "}),
            json!({"type": "TextStreamed", "text": "the plan.\n\n"}),
            json!({"type": "ToolCalled", "name": "read_file", "args": {}}),
            json!({"type": "ToolResult", "name": "read_file", "result": "ok"}),
            json!({"type": "TextStreamed", "text": "P1\n\n"}),
            json!({"type": "TextStreamed", "text": "P2"}),
            json!({"type": "ResponseGenerated", "text": "P1\n\nP2"}),
        ],
    );
    assert_eq!(
        entries,
        vec![
            (EntryKind::Prompt(ActorMode::Human), "go".to_string()),
            (EntryKind::Response, "First, the plan.".to_string()),
            (EntryKind::Call, "read_file {}".to_string()),
            (EntryKind::Result, "[read_file] ok".to_string()),
            (EntryKind::Response, "P1\n\nP2".to_string()),
        ]
    );
}

#[test]
fn a_coding_agent_turn_logs_one_prompt_and_one_reply() {
    let entries = kinds_and_texts(
        ThreadKind::CodingAgent,
        vec![
            json!({"type": "MessageReceived", "text": "fix the bug", "mode": "human"}),
            json!({"type": "CodingAgentTextStreamed", "text": "Let me look."}),
            json!({"type": "CodingAgentToolCalled", "name": "Read", "args": {}}),
            json!({"type": "CodingAgentToolResult", "name": "Read", "result": "code"}),
            json!({"type": "CodingAgentTextStreamed", "text": "Fixed it."}),
            json!({"type": "ResponseGenerated", "text": "Fixed it, and the tests pass."}),
            json!({"type": "CodingAgentIdled"}),
        ],
    );
    assert_eq!(
        entries,
        vec![
            (
                EntryKind::Prompt(ActorMode::Human),
                "fix the bug".to_string()
            ),
            (
                EntryKind::Response,
                "Fixed it, and the tests pass.".to_string()
            ),
        ]
    );
}

#[test]
fn a_coding_agent_question_and_its_answer_are_entries() {
    let entries = kinds_and_texts(
        ThreadKind::CodingAgent,
        vec![
            json!({"type": "MessageReceived", "text": "plan it", "mode": "human"}),
            json!({"type": "CodingAgentTextStreamed", "text": "The plan is ready."}),
            json!({"type": "UserQuestionAsked", "tool_use_id": "q1", "cc_session_id": "s",
                   "question": "Approve the plan?",
                   "options": [{"id": "opt-0", "label": "Approve"}, {"id": "opt-1", "label": "Request changes"}]}),
            json!({"type": "UserQuestionAnswered", "tool_use_id": "q1",
                   "answer": {"kind": "Selected", "option_id": "opt-0"}}),
            json!({"type": "CodingAgentPromptSent", "text": ""}),
            json!({"type": "CodingAgentTextStreamed", "text": "Done."}),
            json!({"type": "CodingAgentIdled"}),
        ],
    );
    assert_eq!(
        entries,
        vec![
            (EntryKind::Prompt(ActorMode::Human), "plan it".to_string()),
            (
                EntryKind::Response,
                "The plan is ready.\n\nAsked: Approve the plan? [Approve | Request changes]"
                    .to_string()
            ),
            (
                EntryKind::Prompt(ActorMode::Human),
                "Answered: Approve".to_string()
            ),
            (EntryKind::Response, "Done.".to_string()),
        ]
    );
}

#[test]
fn a_prompt_names_its_sender_and_a_failed_turn_is_a_response() {
    let device = json!({"kind": "device", "device_id": "phone"});
    let entries = kinds_and_texts(
        ThreadKind::LucidosAgent,
        vec![
            json!({"type": "MessageReceived", "text": "stop the downloads", "mode": "agent"}),
            json!({"type": "ResponseFailed", "error": "overloaded"}),
            json!({"type": "TriggerStarted", "trigger_id": "t1", "trigger_name": "Mail", "prompt": "check the mail"}),
            json!({"type": "ResponseGenerated", "text": "No new mail."}),
            json!({"type": "TriggerStarted", "trigger_id": "t1", "trigger_name": "Mail", "prompt": "check again", "origin": device}),
            json!({"type": "ImageDescribed", "source_event_id": Uuid::new_v4(), "hash": "h", "description": "a red door", "model": "m"}),
            json!({"type": "PromptInjected", "text": "the wait delivered", "mode": "engine"}),
            json!({"type": "ResponseGenerated", "text": "Checked."}),
        ],
    );
    let kinds: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "prompt (agent)",
            "response",
            "prompt (engine)",
            "response",
            "prompt (human)",
            "prompt (engine)",
            "prompt (engine)",
            "response",
        ]
    );
    assert_eq!(entries[1].1, "failed: overloaded");
}

#[test]
fn turns_cover_the_entries_their_settle_event_closed() {
    let events = stored(vec![
        json!({"type": "MessageReceived", "text": "one", "mode": "human"}),
        json!({"type": "ResponseGenerated", "text": "reply one"}),
        json!({"type": "CodingAgentIdled"}),
        json!({"type": "MessageReceived", "text": "two", "mode": "human"}),
        json!({"type": "ResponseFailed", "error": "provider down"}),
    ]);
    let log = project(ThreadKind::CodingAgent, &events);
    let ranges: Vec<_> = log.turns.iter().map(|t| t.entries.clone()).collect();
    assert_eq!(ranges, vec![0..2, 2..2, 2..4]);
    assert_eq!(log.turns[0].settle_event_id, events[1].id);
    assert_eq!(log.entries[3].text, "failed: provider down");
}

#[test]
fn the_log_only_grows_at_the_end() {
    let events = stored(vec![
        json!({"type": "MessageReceived", "text": "a", "mode": "human"}),
        json!({"type": "CodingAgentTextStreamed", "text": "working"}),
        json!({"type": "CodingAgentTextStreamed", "text": "done"}),
        json!({"type": "CodingAgentIdled"}),
        json!({"type": "MessageReceived", "text": "b", "mode": "human"}),
        json!({"type": "ResponseGenerated", "text": "ok"}),
    ]);
    let full = project(ThreadKind::CodingAgent, &events).entries;
    for n in 0..=events.len() {
        let prefix = project(ThreadKind::CodingAgent, &events[..n]).entries;
        assert_eq!(
            prefix[..],
            full[..prefix.len()],
            "prefix {n} rewrote an entry"
        );
    }
}

#[test]
fn no_two_entries_share_a_source_event() {
    let events = stored(vec![
        json!({"type": "MessageReceived", "text": "a", "mode": "human"}),
        json!({"type": "CodingAgentTextStreamed", "text": "half done"}),
        json!({"type": "ResponseFailed", "error": "boom"}),
    ]);
    let log = project(ThreadKind::CodingAgent, &events);
    let mut ids: Vec<_> = log.entries.iter().map(|e| e.event_id).collect();
    ids.dedup();
    assert_eq!(ids.len(), log.entries.len());
    assert_eq!(log.entries[1].text, "half done\n\nfailed: boom");
}

#[test]
fn an_injected_acknowledgement_is_not_logged_twice() {
    let entries = kinds_and_texts(
        ThreadKind::LucidosAgent,
        vec![
            json!({"type": "MessageReceived", "text": "and also this", "mode": "human"}),
            json!({"type": "PromptInjected", "text": "and also this",
                   "injected_message_id": Uuid::new_v4()}),
        ],
    );
    assert_eq!(entries.len(), 1);
}

#[test]
fn a_long_tool_result_keeps_its_head_and_tail() {
    let long = format!("HEAD{}TAIL", "x".repeat(40_000));
    let capped = cap(&long);
    assert!(capped.starts_with("HEAD"));
    assert!(capped.ends_with("TAIL"));
    assert!(capped.contains("chars omitted"));
    assert!(capped.chars().count() < 31_000);
}

#[test]
fn every_projected_type_is_in_a_type_list() {
    for name in [
        "MessageReceived",
        "TextStreamed",
        "ToolCalled",
        "ToolResult",
        "CodingAgentTextStreamed",
        "UserQuestionAsked",
        "UserQuestionAnswered",
    ] {
        assert!(ENTRY_EVENT_TYPES.contains(&name), "{name}");
    }
    for name in ["ResponseGenerated", "CodingAgentIdled"] {
        assert!(TURN_END_EVENT_TYPES.contains(&name), "{name}");
    }
}

#[test]
fn every_entry_kind_is_listed_once() {
    fn listed(kind: EntryKind) -> bool {
        match kind {
            EntryKind::Prompt(ActorMode::Human | ActorMode::Agent | ActorMode::Engine)
            | EntryKind::Response
            | EntryKind::Call
            | EntryKind::Result
            | EntryKind::Report
            | EntryKind::Turn
            | EntryKind::Artifact => EntryKind::ALL.contains(&kind),
        }
    }
    assert!(EntryKind::ALL.into_iter().all(listed));
    let names: std::collections::HashSet<&str> =
        EntryKind::ALL.iter().map(EntryKind::as_str).collect();
    assert_eq!(names.len(), EntryKind::ALL.len());
}

#[tokio::test]
async fn an_unused_home_costs_nothing() {
    use crate::engine::event_bus::EventBus;
    use crate::engine::home_thread::ensure_home_thread;
    use crate::engine::model_call::CallDetail;
    use crate::engine::thread_events::ContextPurpose;
    use crate::engine::AuxCapture;
    use crate::test_support::{setup_test_db, teardown_test_db};

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let home = ensure_home_thread(&bus, &pool).await.unwrap();
    let summary_of = |p: sqlx::PgPool| async move {
        sqlx::query_as::<_, (i32, Option<chrono::DateTime<chrono::Utc>>)>(
            "SELECT message_count, last_activity FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(home)
        .fetch_one(&p)
        .await
        .unwrap()
    };
    let before = summary_of(pool.clone()).await;

    for purpose in [ContextPurpose::Memory, ContextPurpose::Title] {
        AuxCapture::for_thread_or_home(&bus, None, purpose)
            .record_usage_detailed("gemini-3-flash-preview", 50, None, CallDetail::default())
            .await;
    }

    assert_eq!(summary_of(pool.clone()).await, before, "no badge, no move");
    let types: Vec<String> =
        sqlx::query_scalar("SELECT event_type FROM events WHERE thread_id = $1 ORDER BY sequence")
            .bind(home)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        types,
        ["HomeThreadCreated", "ContextCaptured", "ContextCaptured"],
        "no turn ever started"
    );
    let log = crate::engine::summary_tree::store::load_thread_log_now(
        &pool,
        home,
        crate::engine::summary_tree::log::ThreadKind::LucidosAgent,
    )
    .await
    .unwrap();
    assert!(
        log.entries.is_empty() && log.turns.is_empty(),
        "nothing to summarize"
    );

    teardown_test_db(&db).await;
}
