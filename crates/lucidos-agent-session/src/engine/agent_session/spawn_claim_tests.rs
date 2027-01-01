use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{Barrier, Mutex};
use uuid::Uuid;

use crate::engine::session_claim::{
    claim_thread_for, claim_thread_for_with_steer, hand_hold_to_run, ClaimFor, ClaimRefused,
    RequestedRung,
};
use crate::engine::types::{AgentSession, SessionPhase};
use crate::runtime::CodingAgent;

type Sessions = Arc<Mutex<HashMap<Uuid, AgentSession>>>;

#[tokio::test]
async fn a_spawn_that_has_not_started_yet_refuses_a_second_spawn() {
    let sessions: Sessions = Arc::default();
    let thread = Uuid::new_v4();
    let a_claimed = Arc::new(Barrier::new(2));
    let b_done = Arc::new(Barrier::new(2));

    let spawn_a = tokio::spawn({
        let (sessions, a_claimed, b_done) = (sessions.clone(), a_claimed.clone(), b_done.clone());
        async move {
            let entry = claim_thread_for(
                &mut *sessions.lock().await,
                thread,
                CodingAgent::ClaudeCode,
                ClaimFor::Run,
            );
            a_claimed.wait().await;
            b_done.wait().await;
            entry.is_ok()
        }
    });
    let spawn_b = tokio::spawn({
        let sessions = sessions.clone();
        async move {
            a_claimed.wait().await;
            let outcome = claim_thread_for(
                &mut *sessions.lock().await,
                thread,
                CodingAgent::ClaudeCode,
                ClaimFor::Run,
            )
            .map(|_| ());
            b_done.wait().await;
            outcome
        }
    });

    assert!(spawn_a.await.unwrap(), "the first spawn claims the thread");
    assert!(
        matches!(spawn_b.await.unwrap(), Err(ClaimRefused::LiveSession)),
        "the second spawn sees the first while it is still starting"
    );
}

#[tokio::test]
async fn a_parked_start_approval_waits_for_the_starting_claim() {
    let mut sessions = HashMap::new();
    let thread = Uuid::new_v4();
    let entry = claim_thread_for(&mut sessions, thread, CodingAgent::Codex, ClaimFor::Run).unwrap();
    let waiting = claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::Codex,
        ClaimFor::ParkedStart,
    );
    let Err(ClaimRefused::Held { holder, .. }) = waiting else {
        panic!("the approval must wait until the parked attempt releases its claim");
    };
    assert!(holder.same_channel(&entry.msg_tx));
    drop(entry);
    holder.closed().await;
    assert!(claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::Codex,
        ClaimFor::ParkedStart
    )
    .is_ok());
}

#[tokio::test]
async fn a_claimed_entry_is_starting_and_owns_the_channel() {
    let mut sessions = HashMap::new();
    let thread = Uuid::new_v4();
    let entry = claim_thread_for(&mut sessions, thread, CodingAgent::Codex, ClaimFor::Run).unwrap();
    let session = &sessions[&thread];
    assert!(session.is_starting());
    assert!(session.is_live(), "a follow-up can queue during startup");
    assert!(session.msg_tx.same_channel(&entry.msg_tx));
    assert_eq!(session.coding_agent, CodingAgent::Codex);
}

#[tokio::test]
async fn a_starting_entry_is_born_with_the_requested_model_and_keeps_the_rest() {
    let mut sessions = HashMap::new();
    let thread = Uuid::new_v4();
    let (mut previous, _rx) = AgentSession::for_test();
    previous.current_reasoning_effort = Some("high".into());
    previous.msg_tx = tokio::sync::mpsc::unbounded_channel().0;
    sessions.insert(thread, previous);

    claim_thread_for_with_steer(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        false,
        ClaimFor::Run,
        RequestedRung {
            model: Some("haiku"),
            effort: None,
        },
    )
    .unwrap();
    let session = &sessions[&thread];
    assert!(session.is_starting());
    assert_eq!(session.current_model.as_deref(), Some("haiku"));
    assert_eq!(session.current_reasoning_effort.as_deref(), Some("high"));
}

#[tokio::test]
async fn a_new_thread_entry_is_born_with_the_requested_effort() {
    let mut sessions = HashMap::new();
    let thread = Uuid::new_v4();
    let _entry = claim_thread_for_with_steer(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        false,
        ClaimFor::Run,
        RequestedRung {
            model: Some("opus"),
            effort: Some("high"),
        },
    )
    .unwrap();
    let session = &sessions[&thread];
    assert!(session.is_live(), "the commands route already reports it");
    assert_eq!(session.current_model.as_deref(), Some("opus"));
    assert_eq!(session.current_reasoning_effort.as_deref(), Some("high"));
}

#[tokio::test]
async fn a_stop_during_startup_cancels_the_spawn_rather_than_queueing_an_interrupt() {
    let mut sessions = HashMap::new();
    let thread = Uuid::new_v4();
    let entry = claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        ClaimFor::Run,
    )
    .unwrap();
    sessions[&thread].interrupt_or_cancel_startup();
    assert!(entry.startup_cancel.is_cancelled());
    let interrupted = tokio::time::timeout(std::time::Duration::ZERO, entry.interrupt.notified());
    assert!(
        interrupted.await.is_err(),
        "no interrupt permit waits for the agent's first turn"
    );
}

#[tokio::test]
async fn a_running_session_takes_the_stop_as_an_interrupt() {
    let (mut session, _rx) = AgentSession::for_test();
    session.is_waiting = false;
    let interrupt = session.interrupt.clone();
    session.interrupt_or_cancel_startup();
    let interrupted = tokio::time::timeout(std::time::Duration::ZERO, interrupt.notified());
    assert!(interrupted.await.is_ok());
}

#[tokio::test]
async fn no_spawn_replaces_a_live_session() {
    let mut sessions = HashMap::new();
    let thread = Uuid::new_v4();
    let (live, _rx) = AgentSession::for_test();
    sessions.insert(thread, live);
    assert!(matches!(
        claim_thread_for(
            &mut sessions,
            thread,
            CodingAgent::ClaudeCode,
            ClaimFor::Run
        ),
        Err(ClaimRefused::LiveSession)
    ));
    assert!(matches!(
        sessions[&thread].phase,
        SessionPhase::Running { .. }
    ));
}

#[tokio::test]
async fn a_live_keep_alive_run_holds_its_thread_against_real_input() {
    let mut sessions = HashMap::new();
    let thread = Uuid::new_v4();
    let entry = claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        ClaimFor::KeepAlive,
    )
    .unwrap();
    assert!(sessions[&thread].keep_alive);
    for purpose in [ClaimFor::Run, ClaimFor::KeepAlive] {
        assert!(matches!(
            claim_thread_for(&mut sessions, thread, CodingAgent::ClaudeCode, purpose),
            Err(ClaimRefused::Held { .. })
        ));
    }
    drop(entry);
    let real = claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        ClaimFor::Run,
    );
    assert!(
        real.is_ok(),
        "once the keep-alive lets go, the real run claims"
    );
    assert!(!sessions[&thread].keep_alive);
}

#[tokio::test]
async fn a_finishing_run_holds_its_thread_until_it_lets_go() {
    let mut sessions = HashMap::new();
    let thread = Uuid::new_v4();
    let (mut finishing, rx) = AgentSession::for_test();
    finishing.process_exited = true;
    finishing.current_model = Some("opus".into());
    sessions.insert(thread, finishing);

    let Err(ClaimRefused::Held { holder: sender, .. }) = claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        ClaimFor::Run,
    ) else {
        panic!("a finishing run still holds the thread");
    };
    drop(rx);
    sender.closed().await;

    claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        ClaimFor::Run,
    )
    .unwrap();
    assert!(sessions[&thread].is_starting());
    assert_eq!(
        sessions[&thread].current_model.as_deref(),
        Some("opus"),
        "the replaced entry's model carries over to the next spawn"
    );
}

#[tokio::test]
async fn a_spawn_waits_while_an_apply_resets_the_worktree() {
    let mut sessions = HashMap::new();
    let thread = Uuid::new_v4();
    let hold = claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        ClaimFor::Apply,
    )
    .unwrap();
    assert!(matches!(sessions[&thread].phase, SessionPhase::Applying));

    let Err(ClaimRefused::Held { holder, .. }) = claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        ClaimFor::Run,
    ) else {
        panic!("a wake must not start a turn while the apply holds the thread");
    };
    let released = holder.closed();
    drop(hold);
    released.await;

    claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        ClaimFor::Run,
    )
    .unwrap();
    assert!(
        sessions[&thread].is_starting(),
        "the wake runs once the apply is done"
    );
}

#[tokio::test]
async fn an_apply_hands_the_thread_to_its_merge_session_without_a_gap() {
    let mut sessions = HashMap::new();
    let thread = Uuid::new_v4();
    let hold = claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        ClaimFor::Apply,
    )
    .unwrap();
    let Err(ClaimRefused::Held { phase_changed, .. }) = claim_thread_for(
        &mut sessions,
        thread,
        CodingAgent::ClaudeCode,
        ClaimFor::Run,
    ) else {
        panic!("the apply holds the thread");
    };
    let handed_off = phase_changed.notified_owned();

    hand_hold_to_run(&mut sessions, thread, &hold);

    let woke = tokio::time::timeout(std::time::Duration::ZERO, handed_off);
    assert!(
        woke.await.is_ok(),
        "the waiting spawn wakes on the hand-off"
    );
    assert!(sessions[&thread].is_starting());
    assert!(matches!(
        claim_thread_for(
            &mut sessions,
            thread,
            CodingAgent::ClaudeCode,
            ClaimFor::Run
        ),
        Err(ClaimRefused::LiveSession)
    ));
}

#[test]
fn only_a_run_claim_settles_an_owed_ceiling_handoff() {
    assert!(ClaimFor::Run.settles_owed_handoff());
    assert!(!ClaimFor::KeepAlive.settles_owed_handoff());
    assert!(!ClaimFor::Apply.settles_owed_handoff());
}

#[test]
fn the_claim_settles_the_owed_handoff_before_it_reads_the_backend() {
    let src = include_str!("../../../../lucidos-engine/src/engine/session_claim.rs");
    let settle = src
        .find("self.settle_owed_ceiling_handoff(thread_id).await;")
        .expect("the claim settles an owed handoff");
    let backend = src
        .find("resolve_thread_coding_agent(self.pool(), thread_id, requested_coding_agent)")
        .expect("the claim reads the backend");
    assert!(settle < backend);
    assert!(src[..settle].contains("if purpose.settles_owed_handoff() {"));
}

#[tokio::test]
async fn a_stop_cancelled_startup_ends_the_turn_except_at_shutdown() {
    use super::SpawnClaimExt;
    if !crate::test_support::in_engine_child(
        "engine::agent_session::spawn_claim::tests::a_stop_cancelled_startup_ends_the_turn_except_at_shutdown",
    )
    .await
    {
        return;
    }
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let thread = Uuid::new_v4();
    let claim = engine
        .claim_thread_for_spawn(thread, None)
        .await
        .unwrap()
        .expect("a free thread is claimed");
    let canceled = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = 'ResponseCanceled'",
        )
        .bind(thread)
        .fetch_one(engine.pool())
        .await
        .unwrap()
    };

    engine
        .settle_canceled_startup(
            &claim,
            Uuid::new_v4(),
            &crate::engine::thread_events::EventMeta::NONE,
        )
        .await;
    assert_eq!(canceled().await, 1, "a user Stop ends the turn");

    engine.mark_shutting_down();
    engine
        .settle_canceled_startup(
            &claim,
            Uuid::new_v4(),
            &crate::engine::thread_events::EventMeta::NONE,
        )
        .await;
    assert_eq!(canceled().await, 1, "a shutdown adds no second terminal");

    drop(claim);
    engine.pool().close().await;
    crate::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_agent_cancel_during_startup_stamps_the_actor_and_does_not_mark_stopped_child() {
    use super::SpawnClaimExt;
    use crate::engine::thread_events::{ActorMode, EventMeta, MessageOrigin, ThreadEvent};
    if !crate::test_support::in_engine_child(
        "engine::agent_session::spawn_claim::tests::an_agent_cancel_during_startup_stamps_the_actor_and_does_not_mark_stopped_child",
    )
    .await
    {
        return;
    }
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let parent = Uuid::new_v4();
    let child = Uuid::new_v4();
    let agent_origin = MessageOrigin::Api {
        user_agent: Some("lucidos-cli".into()),
        mode: ActorMode::Agent,
        source_thread_id: Some(parent),
        emitting_trigger_id: None,
    };

    engine
        .event_bus
        .emit(crate::engine::event_bus::BusEvent::Thread {
            thread_id: parent,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "parent".into(),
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
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();
    engine
        .event_bus
        .emit(crate::engine::event_bus::BusEvent::Thread {
            thread_id: child,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "child".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: Some(parent),
                spawning_event_id: None,
                mode: ActorMode::Agent,
                model: None,
                reasoning_effort: None,
                origin: Some(agent_origin.clone()),
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();

    let _reg = engine
        .try_register_thread(child)
        .expect("child thread registration");
    let claim = engine
        .claim_thread_for_spawn(child, None)
        .await
        .unwrap()
        .expect("child spawn claim");
    assert!(
        engine.cancel_thread(child, Some(agent_origin.clone())),
        "cancel_thread must cancel the registered child"
    );

    engine
        .settle_canceled_startup(&claim, Uuid::new_v4(), &EventMeta::NONE)
        .await;

    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ResponseCanceled' \
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(child)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    assert_eq!(
        payload["actor"]["kind"], "api",
        "ResponseCanceled must carry the agent actor from cancel_thread"
    );
    assert_eq!(payload["actor"]["mode"], "agent");
    assert_eq!(payload["actor"]["source_thread_id"], parent.to_string());

    let is_stopped_child: bool =
        sqlx::query_scalar("SELECT is_stopped_child FROM thread_summaries WHERE thread_id = $1")
            .bind(child)
            .fetch_one(engine.pool())
            .await
            .unwrap();
    assert!(
        !is_stopped_child,
        "an agent-canceled child must NOT be marked is_stopped_child under ADR 0252"
    );

    drop(claim);
    engine.pool().close().await;
    crate::test_support::teardown_test_db(&db).await;
}
