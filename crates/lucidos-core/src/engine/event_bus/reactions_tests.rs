use super::*;
use crate::test_support::{setup_test_db, teardown_test_db};
use lucidos_events::engine::thread_events::{agent_thread_actor, device_actor};

#[test]
fn reaction_targets_consumed_messages_not_pending_prompts() {
    let agent = Reactor::Agent {
        thread_id: Uuid::new_v4(),
    };
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let wake = Uuid::new_v4();
    let row = |event_id, kind: &str, payload| lucidos_store::core::store::ThreadEventRow {
        event_id,
        event_type: kind.to_owned(),
        payload,
        created: Utc::now(),
        sequence: 0,
    };
    let mut rows = vec![
        row(a, "MessageReceived", json!({})),
        row(Uuid::new_v4(), "ResponseGenerated", json!({"text":"first"})),
        row(b, "MessageReceived", json!({})),
        row(Uuid::new_v4(), "ResponseGenerated", json!({"text":""})),
    ];
    let history = Transcript::replay(&rows);
    assert_eq!(history.latest, Some(a));
    assert!(history
        .resolve(
            &agent,
            Some(ReactionTarget {
                turn_event_id: b,
                side: ReactionSide::Reply
            })
        )
        .is_err());
    rows.truncate(1);
    rows.push(row(b, "MessageReceived", json!({})));
    rows.push(row(
        Uuid::new_v4(),
        "CodingAgentPromptSent",
        json!({"input_event_id":b}),
    ));
    assert_eq!(
        Transcript::replay(&rows)
            .resolve(&agent, None)
            .unwrap()
            .turn_event_id,
        a
    );
    for (kind, link) in [
        ("CodingAgentInputRead", "input_event_id"),
        ("PromptInjected", "injected_message_id"),
    ] {
        rows.push(row(Uuid::new_v4(), kind, json!({(link):b})));
        assert_eq!(
            Transcript::replay(&rows)
                .resolve(&agent, None)
                .unwrap()
                .turn_event_id,
            b
        );
        rows.pop();
    }
    rows.push(row(
        Uuid::new_v4(),
        "ResponseGenerated",
        json!({"text":"OK"}),
    ));
    rows.push(row(
        wake,
        "MessageReceived",
        json!({"reaction_event_id":Uuid::new_v4()}),
    ));
    assert!(matches!(
        Transcript::replay(&rows).resolve(&agent, None),
        Err(Refusal::Invalid(_))
    ));
}

#[tokio::test]
async fn reaction_concurrent_add_replay_and_observed_remove() {
    let (pool, db) = setup_test_db().await;
    let (bus, _) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let turn = Uuid::new_v4();
    let actor = device_actor("phone");
    for (event, meta) in [
        (
            ThreadEvent::from_stored(
                "MessageReceived",
                json!({"text":"Hello", "mode":"human", "origin":actor}),
            )
            .unwrap(),
            EventMeta {
                event_id: Some(turn),
                ..EventMeta::with_actor(Some(actor.clone()))
            },
        ),
        (
            ThreadEvent::from_stored("ResponseGenerated", json!({"text":"Welcome"})).unwrap(),
            EventMeta {
                request_event_id: Some(turn),
                ..EventMeta::NONE
            },
        ),
    ] {
        bus.emit(BusEvent::Thread {
            thread_id: thread,
            event,
            meta,
        })
        .await
        .unwrap();
    }
    let draft: i64 = sqlx::query_scalar("UPDATE thread_summaries SET compose_text='draft' WHERE thread_id=$1 RETURNING compose_epoch").bind(thread).fetch_one(&pool).await.unwrap();
    let target = ReactionTarget {
        turn_event_id: turn,
        side: ReactionSide::Reply,
    };
    let add = |key: &str| ReactionAdd {
        emoji: "👍".into(),
        request_id: key.into(),
        target: Some(target),
    };
    let (a, b) = tokio::join!(
        bus.add_reaction(thread, actor.clone(), add("a")),
        bus.add_reaction(thread, actor.clone(), add("b"))
    );
    let id = a.unwrap();
    assert_eq!(id, b.unwrap());
    let counts: (i64,i64,i64) = sqlx::query_as("SELECT count(*) FILTER (WHERE event_type='ReactionAdded'), count(*) FILTER (WHERE event_type='ReactionJoined'), count(*) FILTER (WHERE event_type='OrdinarySubmissionAccepted' AND payload->'data'->>'entry_id'=$1) FROM events").bind(id.to_string()).fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (1, 1, 1));
    let saved: (String, i64) = sqlx::query_as(
        "SELECT compose_text,compose_epoch FROM thread_summaries WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(saved, ("draft".into(), draft));
    assert!(bus
        .remove_reactions(thread, device_actor("other"), vec![id])
        .await
        .is_err());
    assert!(bus
        .add_reaction(thread, agent_thread_actor(Uuid::new_v4()), add("cross"))
        .await
        .is_err());
    bus.remove_reactions(thread, actor.clone(), vec![id])
        .await
        .unwrap();
    let (fresh, _) = EventBus::new(pool.clone());
    for key in ["a", "b"] {
        assert_eq!(
            fresh
                .add_reaction(thread, actor.clone(), add(key))
                .await
                .unwrap(),
            id
        );
    }
    let conflict = ReactionAdd {
        emoji: "❤️".into(),
        ..add("b")
    };
    assert!(fresh
        .add_reaction(thread, actor.clone(), conflict)
        .await
        .is_err());
    assert!(fresh.reactions(thread, &actor).await.unwrap().is_empty());
    let second = fresh
        .add_reaction(thread, actor.clone(), add("new"))
        .await
        .unwrap();
    fresh
        .remove_reactions(thread, actor.clone(), vec![id])
        .await
        .unwrap();
    assert_eq!(
        fresh.reactions(thread, &actor).await.unwrap()[0].reaction_event_ids,
        [second]
    );
    let delivered = bus.deliver_reaction_wake(thread, id).await.unwrap();
    assert_eq!(delivered, Some(wake_message_id(id)));
    assert!(fresh.is_reaction_wake(delivered.unwrap()).await.unwrap());
    assert_eq!(fresh.deliver_reaction_wake(thread, id).await.unwrap(), None);
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE id=$1 AND event_type='MessageReceived'",
    )
    .bind(delivered)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(payload["mode"], "human");
    assert_eq!(payload["origin"], json!(actor));
    assert_eq!(payload["reaction_event_id"], json!(id));
    assert_eq!(
        payload["text"],
        "The user reacted 👍 to your reply: 'Welcome'"
    );
    sqlx::query("UPDATE thread_summaries SET open_cards='[{}]' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        fresh.deliver_reaction_wake(thread, second).await.unwrap(),
        None
    );
    let folded: String = sqlx::query_scalar("SELECT event_type FROM events WHERE id=$1")
        .bind(wake_message_id(second))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(folded, "ReactionWakeFolded");
    assert!(!bus.is_reaction_wake(wake_message_id(second)).await.unwrap());
    let input = Uuid::new_v4();
    let attached = fresh
        .with_reaction_context(thread, input, "next".into())
        .await
        .unwrap();
    assert_eq!(
        attached,
        "The user reacted 👍 to your reply: 'Welcome'\n\nnext"
    );
    assert_eq!(
        bus.with_reaction_context(thread, input, "next".into())
            .await
            .unwrap(),
        attached
    );
    assert_eq!(
        bus.with_reaction_context(thread, Uuid::new_v4(), "later".into())
            .await
            .unwrap(),
        "later"
    );
    assert!(!fresh.input_order.join(thread).has_input_ahead());
    assert_eq!(
        bus.deliver_reaction_wake(thread, second).await.unwrap(),
        None
    );
    pool.close().await;
    teardown_test_db(&db).await;
}
