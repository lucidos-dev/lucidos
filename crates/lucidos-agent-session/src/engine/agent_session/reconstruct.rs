#[cfg(test)]
use crate::engine::ports::agent_session::{
    reconstruct_summary, PER_EVENT_MAX, RECONSTRUCT_FOOTER as FOOTER, RECONSTRUCT_HEADER as HEADER,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::event_bus::{BusEvent, EventBus};
    use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, ThreadEvent};
    use crate::test_support::{setup_test_db, teardown_test_db};
    use serde_json::json;
    use uuid::Uuid;

    fn cc_meta() -> EventMeta {
        EventMeta {
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::NONE
        }
    }

    async fn emit(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) {
        bus.emit(BusEvent::Thread {
            thread_id,
            event,
            meta: cc_meta(),
        })
        .await
        .unwrap();
    }

    fn user_msg(text: &str) -> ThreadEvent {
        ThreadEvent::MessageReceived {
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
            mode: ActorMode::Human,
            model: None,
            reasoning_effort: None,
            origin: None,
        }
    }

    fn cc_text(text: &str) -> ThreadEvent {
        ThreadEvent::CodingAgentTextStreamed {
            text: text.into(),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            parent_tool_use_id: None,
            progress_note: false,
        }
    }

    fn cc_tool_called(name: &str, description: &str) -> ThreadEvent {
        ThreadEvent::CodingAgentToolCalled {
            name: name.into(),
            args: json!({}),
            description: description.into(),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            tool_use_id: String::new(),
            parent_tool_use_id: None,
            api_call_id: None,
        }
    }

    fn cc_tool_result(result: &str) -> ThreadEvent {
        ThreadEvent::CodingAgentToolResult {
            success: true,
            outcome: None,
            failure_kind: None,
            summary: None,
            name: String::new(),
            result: result.into(),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            tool_use_id: String::new(),
            parent_tool_use_id: None,
        }
    }

    #[tokio::test]
    async fn empty_thread_yields_empty_summary() {
        let (pool, db_name) = setup_test_db().await;
        let thread_id = Uuid::new_v4();
        let summary = reconstruct_summary(&pool, thread_id, 50_000).await;
        assert!(summary.is_empty());
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn projects_a_simple_two_turn_conversation() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();

        emit(&bus, thread_id, user_msg("add a feature flag for X")).await;
        emit(
            &bus,
            thread_id,
            cc_text("Sure, let me look at the flag system."),
        )
        .await;
        emit(&bus, thread_id, cc_tool_called("Read", "Read src/flags.rs")).await;
        emit(
            &bus,
            thread_id,
            cc_tool_result("pub fn enabled(name) -> bool"),
        )
        .await;
        emit(&bus, thread_id, user_msg("now write the migration")).await;

        let summary = reconstruct_summary(&pool, thread_id, 50_000).await;

        assert!(summary.contains(HEADER));
        assert!(summary.contains(FOOTER));
        assert!(summary.contains("User: add a feature flag for X"));
        assert!(summary.contains("You (assistant): Sure, let me look at the flag system."));
        assert!(summary.contains("You called tool: Read — Read src/flags.rs"));
        assert!(summary.contains("Tool result: pub fn enabled(name) -> bool"));
        assert!(summary.contains("User: now write the migration"));

        let positions: Vec<usize> = [
            "User: add a feature flag for X",
            "You (assistant): Sure",
            "You called tool: Read",
            "Tool result: pub fn enabled",
            "User: now write the migration",
        ]
        .iter()
        .map(|needle| summary.find(needle).expect(needle))
        .collect();
        for w in positions.windows(2) {
            assert!(w[0] < w[1], "events must appear in chronological order");
        }

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn skips_irrelevant_events() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();

        emit(&bus, thread_id, user_msg("hi")).await;
        emit(
            &bus,
            thread_id,
            ThreadEvent::SessionStarted {
                sandbox: None,
                coding_agent: crate::runtime::CodingAgent::ClaudeCode,
                session_id: "sess-1".into(),
                branch: "claude-code/foo".into(),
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
        )
        .await;
        emit(&bus, thread_id, cc_text("hello back")).await;
        emit(
            &bus,
            thread_id,
            ThreadEvent::CodingAgentIdled {
                has_changes: false,
                is_external_repo: false,
                requires_restart: false,
                cc_session_id: Some("sess-1".into()),
                coding_agent: crate::runtime::CodingAgent::ClaudeCode,
                reason: None,
                worktree_path: None,
                worktree_head_sha: None,
                bg_bash_pending: false,
                turn_end: None,
            },
        )
        .await;
        emit(
            &bus,
            thread_id,
            ThreadEvent::ThreadTitleGenerated {
                title: "Greeting".into(),
            },
        )
        .await;

        let summary = reconstruct_summary(&pool, thread_id, 50_000).await;
        assert!(summary.contains("User: hi"));
        assert!(summary.contains("You (assistant): hello back"));
        assert!(!summary.contains("Greeting"));
        assert!(!summary.contains("SessionStarted"));
        assert!(!summary.contains("CodingAgentIdled"));

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn truncates_per_event_to_per_event_max() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();

        emit(
            &bus,
            thread_id,
            ThreadEvent::SessionStarted {
                sandbox: None,
                coding_agent: crate::runtime::CodingAgent::ClaudeCode,
                session_id: "sess-1".into(),
                branch: "claude-code/trunc".into(),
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
        )
        .await;
        let huge = "X".repeat(PER_EVENT_MAX * 4);
        emit(&bus, thread_id, cc_tool_result(&huge)).await;

        let summary = reconstruct_summary(&pool, thread_id, 50_000).await;
        assert!(summary.contains("Tool result:"));
        assert!(summary.contains('…'));
        assert!(summary.len() < PER_EVENT_MAX * 2);

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn budget_drops_oldest_lines_first() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();

        for i in 0..30 {
            emit(&bus, thread_id, user_msg(&format!("ask number {}", i))).await;
            emit(&bus, thread_id, cc_text(&format!("answer number {}", i))).await;
        }

        let summary = reconstruct_summary(&pool, thread_id, 1_000).await;
        assert!(summary.contains(HEADER));
        assert!(summary.contains(FOOTER));
        assert!(
            summary.contains("ask number 29"),
            "most recent user turn missing; summary was:\n{}",
            summary
        );
        assert!(
            summary.contains("answer number 29"),
            "most recent assistant turn missing; summary was:\n{}",
            summary
        );
        assert!(
            !summary.contains("ask number 0\n"),
            "oldest user turn should have been elided"
        );
        assert!(
            summary.contains("earlier turn(s) elided"),
            "elision notice missing"
        );
        assert!(
            summary.len() <= 1_000,
            "summary len {} exceeds 1000 budget",
            summary.len()
        );

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn stale_resume_retry_input_combines_reconstruction_then_user_message() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();

        emit(&bus, thread_id, user_msg("set up the project")).await;
        emit(&bus, thread_id, cc_text("Done — created scaffolding.")).await;

        let actual_user_message = "now add a CHANGELOG file";

        let reconstruction = reconstruct_summary(&pool, thread_id, 50_000).await;
        assert!(
            !reconstruction.is_empty(),
            "thread had prior turns — reconstruction must be non-empty"
        );
        let retry_text = format!("{}\n\n{}", reconstruction, actual_user_message);

        let recon_pos = retry_text.find(HEADER).expect("header present");
        let user_pos = retry_text
            .find(actual_user_message)
            .expect("actual user message present");
        assert!(
            recon_pos < user_pos,
            "reconstruction must precede the user's actual message"
        );
        assert!(
            retry_text.contains("User: set up the project"),
            "prior user turn missing from retry input"
        );
        assert!(
            retry_text.contains("You (assistant): Done — created scaffolding."),
            "prior assistant turn missing from retry input"
        );

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn stale_resume_retry_with_no_prior_events_uses_raw_user_message() {
        let (pool, db_name) = setup_test_db().await;
        let thread_id = Uuid::new_v4();

        let reconstruction = reconstruct_summary(&pool, thread_id, 50_000).await;
        assert!(
            reconstruction.is_empty(),
            "thread with no events must yield empty reconstruction"
        );

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn skips_empty_text_events() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();

        emit(&bus, thread_id, user_msg("hi")).await;
        emit(&bus, thread_id, cc_text("   ")).await;
        emit(&bus, thread_id, cc_text("real reply")).await;

        let summary = reconstruct_summary(&pool, thread_id, 50_000).await;
        assert!(summary.contains("You (assistant): real reply"));
        assert!(
            !summary.contains("You (assistant): \n"),
            "empty assistant deltas leaked into summary"
        );

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}
