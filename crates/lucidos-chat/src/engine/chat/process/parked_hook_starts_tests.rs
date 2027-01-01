use super::*;
use crate::core::event_hooks::{EventHookAsker, HookAsk, HookVerdict, ReturnedEvent};
use crate::engine::chat::process::ChatProcessExt;
use crate::engine::chat::process::StartHookContextExt;
use crate::engine::event_bus::BusEvent;
use crate::engine::thread_events::{ActorMode, EventChannel};
use crate::test_support::{
    arm_hook, boot_mock_engine, run_on_engine_runtime, seed_chat_thread, setup_test_db,
    teardown_test_db,
};

struct TwoQuestions;

#[async_trait::async_trait]
impl EventHookAsker for TwoQuestions {
    async fn ask(&self, ask: HookAsk<'_>) -> HookVerdict {
        let argument = if !ask
            .arguments
            .contains_key(&hook_card_creation_key("gate", "ticket"))
        {
            "ticket"
        } else if !ask.arguments.contains_key(&hook_reply_key("gate", "team")) {
            "team"
        } else {
            return HookVerdict::Allowed {
                events: ["TicketCreated", "TicketLinked"]
                    .into_iter()
                    .map(|event_type| ReturnedEvent {
                        event_type: event_type.into(),
                        payload: Default::default(),
                    })
                    .collect(),
                knowhow: Some("work/items".into()),
                trace: None,
            };
        };
        HookVerdict::NeedsInput {
            argument: argument.into(),
            label: format!("Choose {argument}"),
            create_label: Some("Create".into()),
            choices_timeout_secs: 10,
            choices: vec![],
        }
    }
}

#[test]
fn a_parked_child_reopens_a_second_card_and_boot_recovers_the_answer() {
    run_on_engine_runtime(
        "engine::chat::process::parked_hook_starts::tests::a_parked_child_reopens_a_second_card_and_boot_recovers_the_answer",
        parked_child,
    );
}

async fn active_card(engine: &LucidosEngine, thread_id: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT card_id FROM parked_hook_starts WHERE thread_id=$1")
        .bind(thread_id)
        .fetch_one(engine.pool())
        .await
        .unwrap()
}

async fn record_answer(engine: &LucidosEngine, thread_id: Uuid, card_id: Uuid, answer: AnswerKind) {
    engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::UserQuestionAnswered {
                compose: None,
                tool_use_id: card_id.to_string(),
                quiet: true,
                answer,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .unwrap();
}

async fn parked_child() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let parent = seed_chat_thread(&engine.event_bus, "Parent").await;
    engine
        .event_bus
        .install_event_hook_asker(Arc::new(TwoQuestions))
        .await
        .unwrap();
    arm_hook(&engine.event_bus, "gate", "MessageReceived").await;

    let thread = Uuid::new_v4();
    let message_id = Uuid::new_v4();
    let outcome = engine
        .process_message_with_steps(
            "Fix the search",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(false),
            Some(&message_id.to_string()),
            Some(thread),
            None,
            None,
            None,
            Some(parent),
            None,
            None,
            ActorMode::Agent,
            None,
            None,
            None,
            Some("Search"),
            None,
            None,
            crate::engine::FollowUpUrgency::Normal,
            None,
            None,
        )
        .await;
    assert!(outcome.is_err_and(|error| crate::engine::start_failure::awaits_owner(error.as_ref())));
    let status: (String, Option<Uuid>, i32) = sqlx::query_as(
        "SELECT status, parent_thread_id, message_count FROM thread_summaries WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, ("waiting_for_user_answer".into(), Some(parent), 0));

    let first = active_card(&engine, thread).await;
    let relay: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM events WHERE event_type='SubThreadCardOpened'
         AND payload #>> '{data,source_event_id}' = $1)",
    )
    .bind(first.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(relay);
    engine.pool().close().await;
    drop(engine);

    let (engine, _reopened_workspace) = boot_mock_engine(&db).await;
    engine
        .event_bus
        .install_event_hook_asker(Arc::new(TwoQuestions))
        .await
        .unwrap();
    resume_answered_hook_starts_on_startup(&engine).await;
    assert_eq!(active_card(&engine, thread).await, first);
    let starter_text: String = sqlx::query_scalar(
        "SELECT payload #>> '{starter,text}' FROM events
         WHERE thread_id=$1 AND event_type='HookStartParked'",
    )
    .bind(thread)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    assert_eq!(starter_text, "Fix the search");

    record_answer(
        &engine,
        thread,
        first,
        AnswerKind::Selected {
            option_id: crate::core::event_hooks::HOOK_CREATE_OPTION.into(),
        },
    )
    .await;
    resume(&engine, thread).await.unwrap();

    let second = active_card(&engine, thread).await;
    assert_ne!(first, second);
    record_answer(
        &engine,
        thread,
        second,
        AnswerKind::FreeText {
            text: "Platform".into(),
            image_hashes: vec![],
        },
    )
    .await;
    resume_answered_hook_starts_on_startup(&engine).await;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let committed: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM events WHERE id=$1 OR event_type IN ('TicketCreated','TicketLinked')",
            ).bind(message_id).fetch_one(&pool).await.unwrap();
            if committed == 3 { break; }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }).await.unwrap();

    let dirs = engine.knowhow_dirs();
    std::fs::create_dir_all(dirs.local.join("work")).unwrap();
    crate::core::knowhow::write_knowhow_file(
        &dirs.local.join("work/items.md"),
        "Filing workflow",
        "Confirm the item's workstream.",
    );
    assert!(engine
        .start_hook_knowhow(thread, message_id)
        .await
        .contains("Confirm the item's workstream."));
    assert!(engine
        .start_hook_knowhow(parent, message_id)
        .await
        .is_empty());

    resume(&engine, thread).await.unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id=$1 AND event_type='MessageReceived'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
    engine.pool().close().await;
    teardown_test_db(&db).await;
}

#[test]
fn canceling_a_parked_trigger_records_a_refusal_and_no_start() {
    run_on_engine_runtime(
        "engine::chat::process::parked_hook_starts::tests::canceling_a_parked_trigger_records_a_refusal_and_no_start",
        canceled_trigger,
    );
}

async fn canceled_trigger() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    engine
        .event_bus
        .install_event_hook_asker(Arc::new(TwoQuestions))
        .await
        .unwrap();
    arm_hook(&engine.event_bus, "gate", "TriggerStarted").await;
    let outcome = engine
        .process_trigger(
            "daily-report",
            "Daily report",
            "daily-report",
            "Prepare the report",
            crate::engine::thread_events::TriggerInvocation::Schedule,
            false,
            vec![],
            None,
            None,
            None,
            Uuid::new_v4(),
            None,
            crate::triggers::continue_key::FireTarget::NewThread(None),
            None,
        )
        .await;
    assert!(
        outcome.is_err_and(|error| crate::scheduler::user_tasks::run_awaits_owner(error.as_ref()))
    );
    let (thread, card): (Uuid, Uuid) =
        sqlx::query_as("SELECT thread_id, card_id FROM parked_hook_starts")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        crate::triggers::load_trigger_run_history(&pool, "daily-report")
            .await
            .unwrap()
            .last_run
            .is_some()
    );

    record_answer(&engine, thread, card, AnswerKind::Canceled).await;
    resume(&engine, thread).await.unwrap();
    let (parked, started, refused, visible): (bool, bool, bool, bool) = sqlx::query_as(
        "SELECT EXISTS (SELECT FROM parked_hook_starts WHERE thread_id=$1),
                EXISTS (SELECT FROM events WHERE event_type='TriggerStarted' AND thread_id=$1),
                EXISTS (SELECT FROM events WHERE event_type='EventHookRefused'
                   AND payload #>> '{data,cause}' = 'missing-input'),
                EXISTS (SELECT FROM events WHERE event_type='HookStartParked' AND thread_id=$1)",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (parked, started, refused, visible),
        (false, false, true, true)
    );
    engine.pool().close().await;
    teardown_test_db(&db).await;
}
