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
async fn the_commands_route_reports_the_claimed_rung_before_the_turn_opens() {
    use crate::engine::coding_agent::control::ControlExt;
    if !crate::test_support::in_engine_child(
        "engine::agent_session::spawn_claim::tests::the_commands_route_reports_the_claimed_rung_before_the_turn_opens",
    )
    .await
    {
        return;
    }
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let thread = Uuid::new_v4();
    let claim = engine
        .claim_thread_for_spawn_at(
            thread,
            Some(CodingAgent::ClaudeCode),
            RequestedRung {
                model: Some("opus"),
                effort: Some("high"),
            },
        )
        .await
        .unwrap()
        .expect("a free thread is claimed");

    let commands = engine
        .cc_categorized_commands(thread, &CodingAgent::ClaudeCode.agent_id())
        .await;
    assert!(commands.has_active_session);
    assert_eq!(commands.current_model.as_deref(), Some("opus"));
    assert_eq!(commands.current_reasoning_effort.as_deref(), Some("high"));

    drop(claim);
    engine.pool().close().await;
    crate::test_support::teardown_test_db(&db).await;
}
