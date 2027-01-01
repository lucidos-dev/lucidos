use super::*;
use serde_json::json;

#[test]
fn event_meta_defaults() {
    let meta = EventMeta::default();
    assert!(meta.request_event_id.is_none());
    assert!(meta.channel.is_none());
    assert!(meta.event_id.is_none());
}

#[test]
fn event_meta_merges_into_payload() {
    let event = ThreadEvent::ResponseGenerated {
        text: "answer".into(),
        images: vec![],
        model: None,
        reasoning_effort: None,
    };
    let meta = EventMeta {
        request_event_id: Some(
            uuid::Uuid::parse_str("12345678-1234-1234-1234-123456789abc").unwrap(),
        ),
        channel: Some(EventChannel::CodingAgent),
        event_id: Some(uuid::Uuid::parse_str("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap()),
        ..EventMeta::NONE
    };
    let payload = event.to_payload(&meta);
    assert_eq!(payload["text"], "answer");
    assert_eq!(
        payload["request_event_id"],
        "12345678-1234-1234-1234-123456789abc"
    );
    assert_eq!(payload["channel"], "claude_code");
    assert!(payload.get("event_id").is_none());
}

#[test]
fn event_meta_none_adds_nothing() {
    let event = ThreadEvent::TextStreamed {
        text: "chunk".into(),
    };
    let payload = event.to_payload(&EventMeta::NONE);
    assert_eq!(payload["text"], "chunk");
    assert!(payload.get("request_event_id").is_none());
    assert!(payload.get("channel").is_none());
    assert!(payload.get("event_id").is_none());
}

#[test]
fn event_meta_actor_merges_into_payload() {
    let event = ThreadEvent::ThreadSaved;
    let meta = EventMeta {
        actor: Some(MessageOrigin::Device {
            device_id: "dev-1".into(),
        }),
        ..EventMeta::NONE
    };
    let payload = event.to_payload(&meta);
    assert_eq!(payload["actor"]["kind"], "device");
    assert_eq!(payload["actor"]["device_id"], "dev-1");
    assert!(
        payload["actor"].get("label").is_none(),
        "a device actor stores its id, never its name"
    );
}

#[test]
fn event_meta_actor_none_omits_field() {
    let event = ThreadEvent::ThreadSaved;
    let payload = event.to_payload(&EventMeta::NONE);
    assert!(payload.get("actor").is_none());
}

#[test]
fn indexable_text_returns_content_for_chat_events() {
    let msg = ThreadEvent::MessageReceived {
        provider: None,
        reaction_event_id: None,
        voice_session_id: None,
        wake_mode: None,
        text: "hello".into(),
        user_image_hashes: vec![],
        device_id: None,
        image_description: None,
        parent_thread_id: None,
        spawning_event_id: None,
        mode: ActorMode::Human,
        model: None,
        reasoning_effort: None,
        origin: None,
    };
    assert_eq!(msg.indexable_text(), Some("hello"));

    let resp = ThreadEvent::ResponseGenerated {
        text: "answer".into(),
        images: vec![],
        model: None,
        reasoning_effort: None,
    };
    assert_eq!(resp.indexable_text(), Some("answer"));

    let canceled = ThreadEvent::ResponseCanceled {
        text: "partial".into(),
        images: vec![],
        model: None,
        reasoning_effort: None,
        cause: crate::engine::thread_events::CancelCause::UserStop,
    };
    assert_eq!(canceled.indexable_text(), Some("partial"));
}

#[test]
fn a_reply_row_written_before_adr_0201_still_reads() {
    let legacy = serde_json::json!({
        "type": "SpokenReplyGenerated",
        "session_id": "11111111-1111-4111-8111-111111111111",
        "text": "I'm on it, give me a sec.",
        "interrupted": false,
        "spoken_secs_before": 49.7
    });
    let event: ThreadEvent =
        serde_json::from_value(legacy).expect("a legacy reply row deserializes");
    match event {
        ThreadEvent::SpokenReplyGenerated {
            text,
            spoken_secs_before,
            ..
        } => {
            assert_eq!(text, "I'm on it, give me a sec.");
            assert_eq!(spoken_secs_before, Some(49.7));
        }
        other => panic!("wrong variant: {:?}", other),
    }
}

#[test]
fn indexable_text_covers_what_the_caller_said_on_a_call() {
    let spoken = ThreadEvent::SpokenMessageReceived {
        permission_sequence: None,
        session_id: uuid::Uuid::new_v4(),
        text: "what did we decide about the release cadence".into(),
    };
    assert_eq!(
        spoken.indexable_text(),
        Some("what did we decide about the release cadence")
    );
}

#[test]
fn indexable_text_skips_an_injection_that_echoes_a_persisted_message() {
    let echo = ThreadEvent::PromptInjected {
        text: "and the totals too".into(),
        mode: ActorMode::Human,
        origin: None,
        injected_message_id: Some(uuid::Uuid::new_v4()),
        delivered_event_id: None,
    };
    assert_eq!(
        echo.indexable_text(),
        None,
        "an acknowledgement of an already-indexed MessageReceived must not be indexed again"
    );

    let engine_note = ThreadEvent::PromptInjected {
        text: "Reminded the model about 3 prior tool calls".into(),
        mode: ActorMode::Engine,
        origin: None,
        injected_message_id: None,
        delivered_event_id: None,
    };
    assert_eq!(
        engine_note.indexable_text(),
        Some("Reminded the model about 3 prior tool calls"),
        "an engine note is original content with no MessageReceived behind it"
    );
}

#[test]
fn indexable_text_includes_image_description() {
    let described = ThreadEvent::ImageDescribed {
        source_event_id: uuid::Uuid::new_v4(),
        hash: "abc123".into(),
        description: "A movie ticket for Super Mario Galaxy at ODEON".into(),
        model: "gemini-3-flash-preview".into(),
    };
    assert_eq!(
        described.indexable_text(),
        Some("A movie ticket for Super Mario Galaxy at ODEON")
    );
}

#[test]
fn indexable_text_returns_none_for_non_chat_events() {
    assert!(ThreadEvent::TextStreamed {
        text: "chunk".into()
    }
    .indexable_text()
    .is_none());
    assert!(ThreadEvent::ToolCalled {
        name: "x".into(),
        args: json!({}),
        description: String::new()
    }
    .indexable_text()
    .is_none());
    assert!(ThreadEvent::ToolResult {
        outcome: None,
        failure_kind: None,
        summary: None,
        name: "x".into(),
        result: "ok".into(),
        images: vec![],
        success: true,
        tool_called_event_id: None,
        retry_of_tool_called_event_id: None,
    }
    .indexable_text()
    .is_none());
    assert!(ThreadEvent::SessionStarted {
        sandbox: None,
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        session_id: "s".into(),
        branch: String::new(),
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
    }
    .indexable_text()
    .is_none());
    assert!(ThreadEvent::SessionEnded {
        reason: SessionEndReason::Shutdown
    }
    .indexable_text()
    .is_none());
    assert!(ThreadEvent::ThreadTitleGenerated { title: "t".into() }
        .indexable_text()
        .is_none());
}
