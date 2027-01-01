use crate::engine::context_ceiling::ContextCeiling;
use crate::engine::event_bus::EventBus;
use crate::test_support::context_ceiling_fixture::{insert, past_the_ceiling, set};
use crate::test_support::{seed_coding_thread, setup_test_db, teardown_test_db};

#[tokio::test]
async fn a_checkpoint_past_the_ceiling_hands_off_whatever_pays() {
    use crate::engine::handoff_estimate::{handoff_verdict, CheckpointRun};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let run = CheckpointRun::parse("phase-commit", None).unwrap();
    let verdict = |thread| handoff_verdict(&pool, thread, &run);
    let capture = |thread, tokens: u64| {
        insert(
            &pool,
            thread,
            "ContextCaptured",
            serde_json::json!({
                "usage": {"input_tokens": tokens},
                "context_window": 1_000_000,
            }),
        )
    };

    let thread = seed_coding_thread(&bus, None).await;
    capture(thread, 250_000).await;
    assert!(!verdict(thread).await.unwrap().past_ceiling);
    capture(thread, 350_000).await;
    let mid_turn = verdict(thread).await.unwrap();
    assert!(mid_turn.past_ceiling, "no crossing is recorded yet");
    assert_eq!(
        mid_turn.pays, None,
        "a capture with no model has no estimate"
    );
    set(&bus, thread, ContextCeiling::Tokens(400_000)).await;
    assert!(!verdict(thread).await.unwrap().past_ceiling);

    let reached = past_the_ceiling(&pool, &bus).await;
    assert!(verdict(reached).await.unwrap().past_ceiling);
    sqlx::query("UPDATE thread_summaries SET coding_agent_integrated = true WHERE thread_id = $1")
        .bind(reached)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        verdict(reached).await.unwrap().past_ceiling,
        "an integrated sub-thread hands off like any other"
    );
    sqlx::query("UPDATE thread_summaries SET archive_state = 'archived' WHERE thread_id = $1")
        .bind(reached)
        .execute(&pool)
        .await
        .unwrap();
    assert!(!verdict(reached).await.unwrap().past_ceiling);

    teardown_test_db(&db).await;
}
