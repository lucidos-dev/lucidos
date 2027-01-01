use crate::engine::event_bus::reactions::{ReactionAdd, Refusal};
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{device_actor, EventMeta, MessageOrigin, ThreadEvent};
use crate::test_support::{setup_test_db, teardown_test_db};
use lucidos_events::engine::thread_events::{EventChannel, ReactionSide, ReactionTarget};
use serde_json::json;
use uuid::Uuid;

async fn emit(
    bus: &EventBus,
    thread_id: Uuid,
    id: Uuid,
    kind: &str,
    payload: serde_json::Value,
    request_event_id: Option<Uuid>,
) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::from_stored(kind, payload).unwrap(),
        meta: EventMeta {
            event_id: Some(id),
            request_event_id,
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
}

async fn react(
    bus: &EventBus,
    thread: Uuid,
    actor: &MessageOrigin,
    turn_event_id: Uuid,
) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>> {
    let add = ReactionAdd {
        emoji: "👍".into(),
        request_id: turn_event_id.to_string(),
        target: Some(ReactionTarget {
            turn_event_id,
            side: ReactionSide::Reply,
        }),
        reply_event_id: None,
    };
    bus.add_reaction(thread, actor.clone(), add).await
}

#[tokio::test]
async fn reaction_reaches_a_reply_drawn_under_a_mid_turn_divider() {
    let (pool, db) = setup_test_db().await;
    let (bus, _) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let actor = device_actor("phone");
    let [turn, card, steer, queued] = [(); 4].map(|()| Uuid::new_v4());
    let engine = json!({"kind":"engine", "reason":{"kind":"context_ceiling"}});
    let human = json!({"text":"Go", "mode":"human", "origin":actor});
    let said = |text: &str| json!({"text":text, "channel":"claude_code"});
    let read = |id: Uuid| json!({"input_event_id":id, "channel":"claude_code"});
    for (id, kind, payload, request) in [
        (turn, "MessageReceived", human.clone(), None),
        (
            Uuid::new_v4(),
            "SessionStarted",
            json!({"session_id":"s", "channel":"claude_code"}),
            Some(turn),
        ),
        (
            Uuid::new_v4(),
            "CodingAgentTextStreamed",
            said("Opening."),
            Some(turn),
        ),
        (
            card,
            "UserQuestionAsked",
            json!({"tool_use_id":"q", "cc_session_id":"s", "question":"Which?", "options":[], "multi_select":false}),
            None,
        ),
        (
            Uuid::new_v4(),
            "CodingAgentTextStreamed",
            said(" After the card."),
            Some(turn),
        ),
        (
            steer,
            "PromptInjected",
            json!({"text":"Hand off", "mode":"engine", "origin":engine}),
            None,
        ),
        (queued, "MessageReceived", human, None),
        (
            Uuid::new_v4(),
            "CodingAgentTextStreamed",
            said(" Before the read."),
            Some(turn),
        ),
        (
            Uuid::new_v4(),
            "CodingAgentInputRead",
            read(steer),
            Some(turn),
        ),
        (
            Uuid::new_v4(),
            "CodingAgentTextStreamed",
            said("Handing off"),
            Some(turn),
        ),
        (
            Uuid::new_v4(),
            "ResponseGenerated",
            said("Handing off"),
            Some(turn),
        ),
    ] {
        emit(&bus, thread, id, kind, payload, request).await;
    }
    for id in [turn, card, steer] {
        react(&bus, thread, &actor, id).await.unwrap();
    }
    assert!(react(&bus, thread, &actor, Uuid::new_v4()).await.is_err());
    let input = Uuid::new_v4();
    assert_eq!(
        bus.with_reaction_context(thread, input, "next".into())
            .await
            .unwrap(),
        "The user reacted 👍 to your reply: 'Opening.'\n\
         The user reacted 👍 to your reply: ' After the card.'\n\
         The user reacted 👍 to your reply: 'Handing off'\n\nnext"
    );
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn reaction_quotes_the_reply_of_a_message_queued_behind_another_turn() {
    let (pool, db) = setup_test_db().await;
    let (bus, _) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let actor = device_actor("phone");
    let [first, queued] = [(); 2].map(|()| Uuid::new_v4());
    let human = json!({"text":"Go", "mode":"human", "origin":actor});
    for (id, kind, payload, request) in [
        (first, "MessageReceived", human.clone(), None),
        (queued, "MessageReceived", human, None),
        (
            Uuid::new_v4(),
            "ResponseGenerated",
            json!({"text":"First"}),
            Some(first),
        ),
        (
            Uuid::new_v4(),
            "ChatTurnSettingsResolved",
            json!({"model":"m"}),
            Some(queued),
        ),
        (
            Uuid::new_v4(),
            "ResponseGenerated",
            json!({"text":"Second"}),
            Some(queued),
        ),
    ] {
        emit(&bus, thread, id, kind, payload, request).await;
    }
    react(&bus, thread, &actor, queued).await.unwrap();
    assert_eq!(
        bus.with_reaction_context(thread, Uuid::new_v4(), "next".into())
            .await
            .unwrap(),
        "The user reacted 👍 to your reply: 'Second'\n\nnext"
    );
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn reply_context(
    history: Vec<(Uuid, &str, serde_json::Value, Option<Uuid>)>,
    target: Uuid,
) -> String {
    let (pool, db) = setup_test_db().await;
    let (bus, _) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    for (id, kind, payload, request) in history {
        emit(&bus, thread, id, kind, payload, request).await;
    }
    react(&bus, thread, &device_actor("phone"), target)
        .await
        .unwrap();
    let context = bus
        .with_reaction_context(thread, Uuid::new_v4(), "next".into())
        .await
        .unwrap();
    pool.close().await;
    teardown_test_db(&db).await;
    context
}

#[tokio::test]
async fn reaction_quotes_the_final_answer_over_the_narration_before_it() {
    let turn = Uuid::new_v4();
    let human = json!({"text":"Go", "mode":"human", "origin":device_actor("phone")});
    let text = |words: &str| json!({ "text": words });
    let context = reply_context(
        vec![
            (turn, "MessageReceived", human, None),
            (
                Uuid::new_v4(),
                "TextStreamed",
                text("Let me check. "),
                Some(turn),
            ),
            (
                Uuid::new_v4(),
                "TextStreamed",
                text("It is Tuesday."),
                Some(turn),
            ),
            (
                Uuid::new_v4(),
                "ResponseGenerated",
                text("It is Tuesday."),
                Some(turn),
            ),
        ],
        turn,
    )
    .await;
    assert_eq!(
        context,
        "The user reacted 👍 to your reply: 'It is Tuesday.'\n\nnext"
    );
}

#[tokio::test]
async fn reaction_quotes_text_after_a_card_when_the_final_event_repeats_the_whole_turn() {
    let [turn, card] = [(); 2].map(|()| Uuid::new_v4());
    let human = json!({"text":"Go", "mode":"human", "origin":device_actor("phone")});
    let said = |words: &str| json!({"text":words, "channel":"claude_code"});
    let asked = json!({"tool_use_id":"q", "cc_session_id":"s", "question":"Which?", "options":[], "multi_select":false});
    let context = reply_context(
        vec![
            (turn, "MessageReceived", human, None),
            (
                Uuid::new_v4(),
                "SessionStarted",
                json!({"session_id":"s", "channel":"claude_code"}),
                Some(turn),
            ),
            (
                Uuid::new_v4(),
                "CodingAgentTextStreamed",
                said("Opening."),
                Some(turn),
            ),
            (card, "UserQuestionAsked", asked, None),
            (
                Uuid::new_v4(),
                "CodingAgentTextStreamed",
                said("After."),
                Some(turn),
            ),
            (
                Uuid::new_v4(),
                "CodingAgentTextStreamed",
                said("Done."),
                Some(turn),
            ),
            (
                Uuid::new_v4(),
                "ResponseGenerated",
                said("Opening.\n\nAfter.\n\nDone."),
                Some(turn),
            ),
        ],
        card,
    )
    .await;
    assert_eq!(
        context,
        "The user reacted 👍 to your reply: 'After.Done.'\n\nnext"
    );
}

#[tokio::test]
async fn reaction_to_a_child_report_reply_survives_a_late_read() {
    let [turn, report, follow_up] = [(); 3].map(|()| Uuid::new_v4());
    let human = json!({"text":"Go", "mode":"human", "origin":device_actor("phone"), "channel":"claude_code"});
    let said = |words: &str| json!({"text":words, "channel":"claude_code"});
    let read = |id: Uuid| json!({"input_event_id":id, "channel":"claude_code"});
    let context = reply_context(
        vec![
            (turn, "MessageReceived", human.clone(), None),
            (
                Uuid::new_v4(),
                "SessionStarted",
                json!({"session_id":"s", "channel":"claude_code"}),
                Some(turn),
            ),
            (Uuid::new_v4(), "CodingAgentInputRead", read(turn), None),
            (
                report,
                "ChildThreadCompleted",
                json!({"child_thread_id":Uuid::new_v4(), "status":"success", "summary":"ok", "channel":"claude_code"}),
                None,
            ),
            (
                Uuid::new_v4(),
                "ChildReportTaken",
                json!({ "input_event_id": report }),
                None,
            ),
            (Uuid::new_v4(), "ResponseGenerated", said("The child finished."), None),
            (follow_up, "MessageReceived", human, None),
            (Uuid::new_v4(), "CodingAgentInputRead", read(follow_up), None),
            (Uuid::new_v4(), "CodingAgentInputRead", read(report), None),
            (Uuid::new_v4(), "ResponseGenerated", said("Another topic."), None),
        ],
        report,
    )
    .await;
    assert_eq!(
        context,
        "The user reacted 👍 to your reply: 'The child finished.'\n\nnext"
    );
}

#[tokio::test]
async fn reaction_names_the_reply_in_a_split_turn() {
    let (pool, db) = setup_test_db().await;
    let (bus, _) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let actor = device_actor("phone");
    let emit = |thread_id: Uuid, turn: Option<Uuid>, kind: &'static str, payload| {
        let event = ThreadEvent::from_stored(kind, payload).unwrap();
        let meta = EventMeta {
            request_event_id: turn,
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::with_actor(Some(actor.clone()))
        };
        let event = BusEvent::Thread {
            thread_id,
            event,
            meta,
        };
        async { bus.emit_for_id(event).await.unwrap() }
    };
    let message = |text: &str| json!({"text":text, "mode":"human", "origin":actor});
    let first = emit(thread, None, "MessageReceived", message("Start")).await;
    let say = |payload| emit(thread, Some(first), "CodingAgentTextStreamed", payload);
    let early = say(json!({"text":"Early"})).await;
    let second = emit(thread, Some(first), "MessageReceived", message("Also this")).await;
    say(json!({"text":"# Heading"})).await;
    let answer = say(json!({"text":"The answer"})).await;
    let note = say(json!({"text":"Checking", "progress_note":true})).await;
    let nested = say(json!({"text":"Hidden", "parent_tool_use_id":"tool"})).await;
    let blank = say(json!({"text":" \n\t"})).await;
    let quiet = emit(
        thread,
        Some(first),
        "ResponseGenerated",
        json!({"text":"Quiet"}),
    )
    .await;
    let other = Uuid::new_v4();
    let other_turn = emit(other, None, "MessageReceived", message("Elsewhere")).await;
    let elsewhere = json!({"text":"Other"});
    let foreign = emit(
        other,
        Some(other_turn),
        "CodingAgentTextStreamed",
        elsewhere,
    )
    .await;

    let add = |turn, emoji: &str, key: &str, reply| ReactionAdd {
        emoji: emoji.into(),
        request_id: key.into(),
        target: Some(ReactionTarget {
            turn_event_id: turn,
            side: ReactionSide::Reply,
        }),
        reply_event_id: reply,
    };
    let react = |add| bus.add_reaction(thread, actor.clone(), add);

    let id = react(add(second, "👍", "tap", Some(answer))).await.unwrap();
    for (name, turn, reply) in [
        ("foreign reply", second, foreign),
        ("foreign turn", other_turn, answer),
        ("unknown turn", Uuid::new_v4(), answer),
        ("not text", first, second),
        ("older than its turn", second, early),
        ("nested", second, nested),
        ("blank", second, blank),
    ] {
        let refused = react(add(turn, "👍", name, Some(reply))).await.unwrap_err();
        assert!(
            matches!(refused.downcast_ref(), Some(Refusal::NotFound)),
            "{name}: {refused}"
        );
    }
    let mut on_message = add(second, "👍", "message side", Some(answer));
    on_message.target.as_mut().unwrap().side = ReactionSide::Message;
    assert!(react(on_message).await.is_err());

    for key in ["tap", "again"] {
        let same = add(second, "👍", key, Some(answer));
        assert_eq!(react(same).await.unwrap(), id);
    }
    let moved = react(add(second, "👍", "tap", Some(note))).await;
    let moved = moved.unwrap_err();
    assert!(matches!(moved.downcast_ref(), Some(Refusal::Conflict)));
    let on_note = react(add(second, "👍", "fresh", Some(note))).await.unwrap();
    assert_ne!(on_note, id);
    react(add(second, "🎉", "note", Some(note))).await.unwrap();
    react(add(second, "👀", "quiet", Some(quiet)))
        .await
        .unwrap();

    let named = react(add(first, "🔥", "named", Some(early))).await.unwrap();
    for key in ["named", "legacy"] {
        assert_eq!(react(add(first, "🔥", key, None)).await.unwrap(), named);
    }
    let elsewhere = react(add(second, "🔥", "named", None)).await.unwrap_err();
    assert!(matches!(elsewhere.downcast_ref(), Some(Refusal::Conflict)));
    let groups = bus.reactions(thread, &actor).await.unwrap();
    let thumbs: Vec<_> = groups
        .iter()
        .filter(|g| g.emoji == "👍")
        .map(|g| (g.reply_event_id, g.reaction_event_ids.clone()))
        .collect();
    assert_eq!(groups.len(), 5);
    assert_eq!(
        thumbs,
        [(Some(answer), vec![id]), (Some(note), vec![on_note])]
    );

    assert_eq!(
        bus.with_reaction_context(thread, Uuid::new_v4(), "next".into())
            .await
            .unwrap(),
        "The user reacted 👍 to your reply: 'The answer'\n\
         The user reacted 👍 to your reply: 'Checking'\n\
         The user reacted 🎉 to your reply: 'Checking'\n\
         The user reacted 👀 to your reply: 'Quiet'\n\
         The user reacted 🔥 to your reply: 'Early'\n\nnext"
    );
    bus.remove_reactions(thread, actor.clone(), vec![id])
        .await
        .unwrap();
    let left = bus.reactions(thread, &actor).await.unwrap();
    let left: Vec<_> = left.iter().filter(|g| g.emoji == "👍").collect();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].reaction_event_ids, [on_note]);
    pool.close().await;
    teardown_test_db(&db).await;
}
