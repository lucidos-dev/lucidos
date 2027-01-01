use super::*;
#[cfg(test)]
use crate::engine::AgentUserInput;
#[cfg(test)]
use crate::test_support::{setup_test_db, teardown_test_db};
use uuid::Uuid;

pub fn opt(id: &str, label: &str) -> QuestionOption {
    QuestionOption {
        id: id.into(),
        label: label.into(),
        description: None,
        preview: None,
        widget: None,
        quiet: false,
        quiet_reply: None,
        emits: None,
    }
}

pub fn cc_meta() -> EventMeta {
    EventMeta {
        channel: Some(EventChannel::CodingAgent),
        ..EventMeta::NONE
    }
}

#[cfg(test)]
pub(crate) fn make_session(
    process_exited: bool,
) -> (
    AgentSession,
    tokio::sync::mpsc::UnboundedReceiver<AgentUserInput>,
) {
    let (mut session, msg_rx) = AgentSession::for_test();
    session.is_waiting = !process_exited;
    session.process_exited = process_exited;
    (session, msg_rx)
}

#[cfg(test)]
pub(crate) async fn count_continuation_requests(pool: &sqlx::PgPool, thread_id: Uuid) -> i64 {
    count_events_of_type(pool, thread_id, "ContinuationRequested").await
}

#[cfg(any(test, feature = "test-support"))]
pub async fn count_response_aborted(pool: &sqlx::PgPool, thread_id: Uuid) -> i64 {
    count_events_of_type(pool, thread_id, "ResponseAborted").await
}

pub async fn seed_cc_thread(bus: &EventBus, thread_id: Uuid) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            session_id: "sid-test".into(),
            branch: "claude-code/test".into(),
            repo_id: None,
            coding_agent_kind: Default::default(),
            coding_agent_folder: String::new(),
            app_id: None,
            integrated: false,
            fork_sha: None,
            review: None,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity: None,
        },
        meta: cc_meta(),
    })
    .await
    .expect("SessionStarted emit")
    .expect("SessionStarted persisted");
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) async fn count_events_of_type(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    event_type: &str,
) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM events WHERE aggregate_id = $1 AND event_type = $2",
    )
    .bind(thread_id.to_string())
    .bind(event_type)
    .fetch_one(pool)
    .await
    .expect("count query")
}

pub async fn seed_chat_thread(bus: &EventBus, thread_id: Uuid, text: &str) -> Uuid {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: None,
            text: text.into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: None,
            spawning_event_id: None,
            mode: crate::engine::thread_events::ActorMode::Human,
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
    .expect("MessageReceived emit")
    .expect("MessageReceived persisted")
    .event_id
}

#[cfg(test)]
pub(crate) async fn emit_ask_user_question_call(
    bus: &EventBus,
    thread_id: Uuid,
    turn_request_event_id: Option<Uuid>,
) -> Uuid {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ToolCalled {
            name: crate::llm::tool_names::ASK_USER_QUESTION.to_string(),
            args: serde_json::json!({ "questions": questions() }),
            description: "Executing ask_user_question...".into(),
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            request_event_id: turn_request_event_id,
            ..EventMeta::NONE
        },
    })
    .await
    .expect("ToolCalled emit")
    .expect("ToolCalled persisted")
    .event_id
}

#[cfg(test)]
pub(crate) async fn count_coding_agent_prompt_sent(pool: &sqlx::PgPool, thread_id: Uuid) -> i64 {
    count_events_of_type(pool, thread_id, "CodingAgentPromptSent").await
}

pub async fn emit_user_question(bus: &EventBus, thread_id: Uuid, tool_use_id: &str) {
    emit_user_question_with_batch(bus, thread_id, tool_use_id, None).await;
}

pub async fn emit_user_question_with_batch(
    bus: &EventBus,
    thread_id: Uuid,
    tool_use_id: &str,
    batch: Option<crate::engine::thread_events::QuestionBatch>,
) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::UserQuestionAsked {
            tool_use_id: tool_use_id.into(),
            batch,
            cc_session_id: "sid-test".into(),
            question: "Pick one".into(),
            options: vec![opt("opt-0", "A")],
            worktree_path: None,
            multi_select: false,
            owner_approval: None,
            permission_request: None,
            prepared_card: None,
            hook_input: None,
        },
        meta: cc_meta(),
    })
    .await
    .expect("UserQuestionAsked emit")
    .expect("UserQuestionAsked persisted");
}

#[cfg(test)]
pub(crate) async fn emit_answered_question(
    bus: &EventBus,
    thread_id: Uuid,
    tool_use_id: &str,
    question: &str,
    option_labels: &[&str],
    answer: AnswerKind,
) {
    let options: Vec<QuestionOption> = option_labels
        .iter()
        .enumerate()
        .map(|(i, label)| opt(&format!("opt-{i}"), label))
        .collect();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::UserQuestionAsked {
            tool_use_id: tool_use_id.into(),
            batch: None,
            cc_session_id: "sid-test".into(),
            question: question.into(),
            options,
            worktree_path: None,
            multi_select: matches!(answer, AnswerKind::MultiSelected { .. }),
            owner_approval: None,
            permission_request: None,
            prepared_card: None,
            hook_input: None,
        },
        meta: cc_meta(),
    })
    .await
    .expect("UserQuestionAsked emit")
    .expect("UserQuestionAsked persisted");

    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: tool_use_id.into(),
            quiet: false,
            answer,
        },
        meta: cc_meta(),
    })
    .await
    .expect("UserQuestionAnswered emit")
    .expect("UserQuestionAnswered persisted");
}

#[cfg(test)]
pub(crate) async fn assert_terminator_orphans_only_active_lookup<F, Fut>(
    tool_use_id: &str,
    emit_terminator: F,
) where
    F: FnOnce(EventBus, Uuid) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    emit_user_question(&bus, thread_id, tool_use_id).await;
    emit_terminator(bus, thread_id).await;

    let active = lookup_active_question_tool_use_id(&pool, thread_id).await;
    assert!(
        active.is_none(),
        "orphaned question must not intercept follow-ups via active lookup, got {active:?}"
    );
    assert_eq!(
        lookup_pending_question_tool_use_id(&pool, thread_id)
            .await
            .as_deref(),
        Some(tool_use_id),
        "broad lookup must still surface the orphan so archive can cancel-stamp the card"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[cfg(test)]
pub(crate) fn questions() -> serde_json::Value {
    serde_json::json!([{
        "question": "Fav color?",
        "options": [
            {"label": "Red", "description": ""},
            {"label": "Blue", "description": ""}
        ]
    }])
}

#[cfg(test)]
pub(crate) fn three_questions() -> serde_json::Value {
    serde_json::json!([
        {
            "question": "Fav color?",
            "options": [{"label": "Red"}, {"label": "Blue"}],
        },
        {
            "question": "Fav animal?",
            "options": [{"label": "Cat"}, {"label": "Dog"}],
        },
        {
            "question": "Pick all toppings",
            "multiSelect": true,
            "options": [{"label": "Cheese"}, {"label": "Olives"}],
        },
    ])
}
