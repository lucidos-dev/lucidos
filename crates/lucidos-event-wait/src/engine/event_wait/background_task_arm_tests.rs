use super::stop_tests::Stores;
use super::*;
use crate::engine::bash_background::{CompletionDelivery, TaskSpec};
use crate::engine::bash_background_recovery::completion_event;
use crate::engine::event_wait::catch_up_from_watermark;
use crate::engine::thread_events::{CodingAgent, HandoffOpening, SessionStart, ThreadEvent};
use crate::test_support::{seed_coding_thread_as, seed_thread_event};
use std::path::Path;

async fn task(s: &Stores, thread_id: Uuid, delivery: CompletionDelivery) -> String {
    run(s, thread_id, delivery, "sleep 30").await
}

async fn run(s: &Stores, thread_id: Uuid, delivery: CompletionDelivery, command: &str) -> String {
    let spec = TaskSpec {
        timeout_secs: 60,
        description: Some("the harden gates"),
        delivery,
        inherited: crate::core::InheritedSecrets::Keep,
    };
    let (task_id, _finished) = s
        .registry
        .spawn_task(
            &crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
            command,
            Path::new("/tmp"),
            &[],
            Some(thread_id),
            spec,
        )
        .await
        .expect("spawn");
    task_id
}

async fn finish_and_record(s: &Stores, task_id: &str, owner: Uuid) {
    assert!(
        s.registry
            .wait_for_finish(task_id, std::time::Duration::from_secs(15))
            .await,
        "task {task_id} never finished"
    );
    let record = s.registry.completion_record(task_id).await.expect("record");
    seed_thread_event(&s.bus, owner, completion_event(task_id.to_string(), record)).await;
}

async fn arm(s: &Stores, thread_id: Uuid, turn: OwnerTurn) -> Armed {
    arm_wait_for_running_tasks(&s.registry, &s.bus, &s.live, &s.pool, thread_id, turn).await
}

#[tokio::test]
async fn an_idle_owners_polled_task_wakes_it_when_it_finishes() {
    let s = Stores::new().await;
    let thread = s.thread().await;
    let gates = task(&s, thread, CompletionDelivery::Poll).await;

    let armed = arm(&s, thread, OwnerTurn::Ended).await;
    let wait = armed
        .wait
        .expect("a clean turn end arms for the polled task");
    assert_eq!(armed.covered, vec![gates.clone()]);
    assert_eq!(wait.reason, "the harden gates to finish");
    assert!(is_engine_armed(&wait));

    s.registry.kill_for_thread(thread).await;
    let (event_type, payload) = s.completion(&gates, thread).await;
    assert_eq!(s.woken_by(&event_type, &payload).await, vec![wait.wait_id]);

    s.teardown().await;
}

#[tokio::test]
async fn a_polled_task_after_a_user_stop_wakes_nothing() {
    let s = Stores::new().await;
    let thread = s.thread().await;
    let gates = task(&s, thread, CompletionDelivery::Poll).await;

    let at_spawn = arm(&s, thread, OwnerTurn::Running).await;
    assert!(at_spawn.wait.is_none(), "the route never arms for --poll");
    assert!(at_spawn.covered.is_empty());

    s.registry.kill_for_thread(thread).await;
    let (event_type, payload) = s.completion(&gates, thread).await;
    assert!(
        s.woken_by(&event_type, &payload).await.is_empty(),
        "nothing armed, so nothing may wake the stopped thread"
    );

    s.teardown().await;
}

#[tokio::test]
async fn a_second_turn_end_does_not_arm_twice_for_one_task() {
    let s = Stores::new().await;
    let thread = s.thread().await;
    let gates = task(&s, thread, CompletionDelivery::Poll).await;

    let first = arm(&s, thread, OwnerTurn::Ended).await;
    let wait = first.wait.expect("armed");
    let second = arm(&s, thread, OwnerTurn::Ended).await;
    assert!(second.wait.is_none());
    assert_eq!(second.covered, vec![gates.clone()]);
    assert_eq!(s.live.for_thread(thread).await.len(), 1);

    s.registry.kill_for_thread(thread).await;
    let (event_type, payload) = s.completion(&gates, thread).await;
    assert_eq!(s.woken_by(&event_type, &payload).await, vec![wait.wait_id]);

    s.teardown().await;
}

#[tokio::test]
async fn an_unread_result_reopens_its_idle_owner_once() {
    let s = Stores::new().await;
    let thread = s.thread().await;
    let gates = run(&s, thread, CompletionDelivery::Poll, "true").await;
    finish_and_record(&s, &gates, thread).await;

    let armed = arm(&s, thread, OwnerTurn::Ended).await;
    let wait = armed
        .wait
        .expect("a clean turn end delivers the unread result");
    assert!(armed.covered.is_empty(), "nothing was running to cover");
    let (_, event_type, payload, _) = catch_up_from_watermark(&s.pool, &wait)
        .await
        .expect("scan")
        .expect("the catch-up scan finds the completion below the horizon");
    assert_eq!(event_type, "BackgroundBashCompleted");
    assert_eq!(payload["task_id"], gates.as_str());

    let again = arm(&s, thread, OwnerTurn::Ended).await;
    assert!(
        again.wait.is_none(),
        "the live engine wait already delivers the result"
    );

    s.teardown().await;
}

async fn deliver(s: &Stores, wait: &LiveWait, thread: Uuid, task_id: &str) {
    s.live.take(wait.wait_id).await.expect("the wait is live");
    s.registry.mark_result_read(thread, task_id);
}

#[tokio::test]
async fn each_unread_result_reopens_its_owner() {
    let s = Stores::new().await;
    let thread = s.thread().await;
    let gates = run(&s, thread, CompletionDelivery::Poll, "true").await;
    finish_and_record(&s, &gates, thread).await;
    let review = run(&s, thread, CompletionDelivery::Poll, "true").await;
    finish_and_record(&s, &review, thread).await;

    let first = arm(&s, thread, OwnerTurn::Ended).await.wait.expect("armed");
    deliver(&s, &first, thread, &gates).await;

    let second = arm(&s, thread, OwnerTurn::Ended)
        .await
        .wait
        .expect("the second result is still unread");
    let (_, _, payload, _) = catch_up_from_watermark(&s.pool, &second)
        .await
        .expect("scan")
        .expect("the catch-up scan finds the second completion");
    assert_eq!(payload["task_id"], review.as_str());

    s.teardown().await;
}

#[tokio::test]
async fn a_sibling_of_a_delivered_task_finishes_unread() {
    let s = Stores::new().await;
    let thread = s.thread().await;
    let gates = run(&s, thread, CompletionDelivery::Poll, "sleep 1").await;
    let review = run(&s, thread, CompletionDelivery::Poll, "sleep 1").await;

    let wait = arm(&s, thread, OwnerTurn::Ended).await.wait.expect("armed");
    finish_and_record(&s, &gates, thread).await;
    deliver(&s, &wait, thread, &gates).await;
    finish_and_record(&s, &review, thread).await;

    let ids: Vec<String> = s
        .registry
        .unread_results_for_thread(thread)
        .into_iter()
        .map(|r| r.task_id)
        .collect();
    assert_eq!(ids, vec![review.clone()]);
    assert!(arm(&s, thread, OwnerTurn::Ended).await.wait.is_some());

    s.teardown().await;
}

#[tokio::test]
async fn an_unread_result_is_left_to_its_owner_mid_turn() {
    let s = Stores::new().await;
    let thread = s.thread().await;
    let gates = run(&s, thread, CompletionDelivery::Poll, "true").await;
    finish_and_record(&s, &gates, thread).await;

    assert!(arm(&s, thread, OwnerTurn::Running).await.wait.is_none());
    assert_eq!(s.registry.unread_results_for_thread(thread).len(), 1);

    s.teardown().await;
}

#[tokio::test]
async fn a_task_the_turn_end_armed_for_is_delivered_once() {
    let s = Stores::new().await;
    let thread = s.thread().await;
    let gates = run(&s, thread, CompletionDelivery::Poll, "sleep 1").await;

    let wait = arm(&s, thread, OwnerTurn::Ended).await.wait.expect("armed");
    finish_and_record(&s, &gates, thread).await;
    assert!(arm(&s, thread, OwnerTurn::Ended).await.wait.is_none());

    deliver(&s, &wait, thread, &gates).await;
    assert!(s.registry.unread_results_for_thread(thread).is_empty());
    assert!(arm(&s, thread, OwnerTurn::Ended).await.wait.is_none());

    s.teardown().await;
}

#[tokio::test]
async fn a_polled_task_arms_no_competing_wait_while_waking_children_run() {
    let s = Stores::new().await;
    let parent = s.thread().await;
    let early_suites = task(&s, parent, CompletionDelivery::Poll).await;

    // A queued wake-when-all-done review sub-thread defers the polled task wait.
    let queued_child = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_queue (id, kind, thread_id, request) VALUES ($1, 'coding-agent', $2, $3)",
    )
    .bind(Uuid::new_v4())
    .bind(queued_child)
    .bind(serde_json::json!({
        "parent_thread_id": parent,
        "wake_mode": WakeMode::WakeWhenAllDone.as_str(),
    }))
    .execute(&s.pool)
    .await
    .expect("queue waking child");

    assert!(
        arm(&s, parent, OwnerTurn::Ended).await.wait.is_none(),
        "queued wake-when-all-done child suppresses competing wait for polled task"
    );

    // Moving the child from queue to active projected thread keeps it suppressed.
    sqlx::query("DELETE FROM thread_queue WHERE thread_id = $1")
        .bind(queued_child)
        .execute(&s.pool)
        .await
        .expect("clear queue");
    let projected_child = queued_child;
    seed_coding_thread_as(&s.bus, projected_child, Some(parent)).await;
    sqlx::query("UPDATE thread_summaries SET wake_mode = $2 WHERE thread_id = $1")
        .bind(projected_child)
        .bind(WakeMode::WakeWhenAllDone.as_str())
        .execute(&s.pool)
        .await
        .expect("project waking child");

    assert!(
        arm(&s, parent, OwnerTurn::Ended).await.wait.is_none(),
        "active wake-when-all-done child suppresses competing wait for polled task"
    );

    // An idle child holding a live event wait is still working for the batch,
    // so it must continue suppressing the competing polled-task wait.
    sqlx::query(
        "UPDATE thread_summaries \
            SET status = 'idle', live_event_wait_count = 1 \
          WHERE thread_id = $1",
    )
    .bind(projected_child)
    .execute(&s.pool)
    .await
    .expect("mark child idle with live event wait");

    assert!(
        arm(&s, parent, OwnerTurn::Ended).await.wait.is_none(),
        "idle wake-when-all-done child holding an active event wait still suppresses competing wait"
    );

    sqlx::query("UPDATE thread_summaries SET live_event_wait_count = 0 WHERE thread_id = $1")
        .bind(projected_child)
        .execute(&s.pool)
        .await
        .expect("clear child live event wait count");

    assert!(
        !has_active_waking_children(&s.pool, parent).await,
        "idle child with no live event wait no longer suppresses waits"
    );

    for starts in [SessionStart::OnNextInput, SessionStart::AfterThisTurn] {
        seed_thread_event(
            &s.bus,
            projected_child,
            ThreadEvent::SessionHandedOff {
                plan_path: None,
                cause: None,
                starts,
                crossing: None,
                opening: HandoffOpening::Narrative,
                message: "Continue the child thread.".into(),
                checkpoint: None,
                progress: None,
                coding_agent: CodingAgent::ClaudeCode,
                coding_agent_model: None,
                reasoning_effort: None,
                request: None,
            },
        )
        .await;
        sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
            .bind(projected_child)
            .execute(&s.pool)
            .await
            .expect("mark child idle between sessions");
        assert_eq!(
            has_active_waking_children(&s.pool, parent).await,
            starts.is_unprompted(),
            "{starts:?}: only an unprompted handoff suppresses the task wait"
        );
        seed_thread_event(
            &s.bus,
            projected_child,
            ThreadEvent::SessionHandoffWithdrawn,
        )
        .await;
    }

    // Switching a running child to no-wake also restores the safety-net wait
    // so the parent is never stranded.
    sqlx::query(
        "UPDATE thread_summaries SET status = 'running', wake_mode = $2 WHERE thread_id = $1",
    )
    .bind(projected_child)
    .bind(WakeMode::NoWake.as_str())
    .execute(&s.pool)
    .await
    .expect("set no-wake");

    let armed = arm(&s, parent, OwnerTurn::Ended).await;
    assert_eq!(armed.covered, vec![early_suites]);
    assert!(armed.wait.is_some());

    s.registry.kill_for_thread(parent).await;
    s.teardown().await;
}
