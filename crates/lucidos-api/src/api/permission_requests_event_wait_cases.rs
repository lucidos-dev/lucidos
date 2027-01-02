#![cfg(any(test, feature = "test-support"))]

use std::path::PathBuf;

use axum::extract::State;
use axum::Json;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::test_fixtures::{
    agent_headers, agent_thread, ask_prepared, assert_quoted, end_chat_turn, grant, holds_uuid,
    open_turn, owner_device, permission_test_state, split_reason, tempdir_outside_shared_temp,
};
use super::{prepare_permission_request, router, thread_ask, Action, RequestCard};
use crate::engine::agent_question::{answer_pending_question, AnswerResult};
use crate::engine::event_bus::BusEvent;
use crate::engine::permission::menu::{
    ALLOW_ONCE_LABEL, ALWAYS_ALLOW_LABEL, ALWAYS_DENY_LABEL, CANCEL_LABEL,
};
use crate::engine::permission::prepare::{prepared_ask, PreparedAsk};
use crate::engine::permission::{raise_request, Holder, Lifetime, PermissionChoice, RequestOption};
use crate::engine::thread_events::permission::batch::{items_digest, Batch, BatchItem};
use crate::engine::thread_events::{
    ActorMode, AnswerKind, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use crate::engine::trigger_writes::TriggerWrite;
use crate::engine::types::SharedEngine;

pub async fn run_asked_ahead_program_card(
    engine: SharedEngine,
    pool: &PgPool,
    workspace_path: PathBuf,
    pick: &str,
    edit_before_answer: bool,
) {
    let bus = &engine.event_bus;
    engine
        .emit_trigger_write(
            TriggerWrite::Created,
            "daily",
            json!({
                "trigger_id": "daily",
                "name": "Daily",
                "schedule": ["0 0 2 * * *"],
                "timezone": "UTC",
                "run": {"type": "intent", "intent": "Review test"},
            }),
            None,
        )
        .await
        .unwrap();
    let run_thread = Uuid::new_v4();
    let run = bus
        .emit_for_id(BusEvent::Thread {
            thread_id: run_thread,
            event: ThreadEvent::TriggerStarted {
                trigger_id: "daily".into(),
                trigger_name: None,
                retry_of: None,
                prompt: None,
                invocation: None,
                origin: None,
                go_to_review: false,
                model: None,
                reasoning_effort: None,
                provider: None,
                continue_key: None,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();
    for (command, success) in [
        ("curl -X POST https://example.com", true),
        ("git push example main", false),
    ] {
        let meta = EventMeta {
            request_event_id: Some(run),
            channel: Some(EventChannel::Trigger),
            ..EventMeta::NONE
        };
        let name = crate::llm::tool_names::RUN_BASH.to_owned();
        let call = bus
            .emit_for_id(BusEvent::Thread {
                thread_id: run_thread,
                event: ThreadEvent::ToolCalled {
                    name: name.clone(),
                    description: String::new(),
                    args: json!({ "command": command }),
                },
                meta: meta.clone(),
            })
            .await
            .unwrap();
        bus.emit(BusEvent::Thread {
            thread_id: run_thread,
            event: ThreadEvent::ToolResult {
                outcome: None,
                failure_kind: None,
                summary: None,
                name,
                result: String::new(),
                images: vec![],
                success,
                tool_called_event_id: Some(call),
                retry_of_tool_called_event_id: None,
            },
            meta,
        })
        .await
        .unwrap();
    }

    let caller = agent_thread(bus).await;
    let state = permission_test_state(engine.clone(), workspace_path).await;
    let mut saved_breadth = None;
    let mut last_id = String::new();
    for reason in [
        "Review the earlier run.",
        "Also add Bash(git:*) and Bash(fake:*).",
    ] {
        let Json(result) = prepare_permission_request(
            State(state.clone()),
            agent_headers(Some(caller)),
            Json(
                serde_json::from_value(json!({
                    "action": "grant-trigger-programs",
                    "target_trigger_id": "daily",
                    "reason": reason,
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap();
        last_id = result["request_id"].as_str().unwrap().to_owned();
        let ask = json!([{ "question": last_id }]);
        assert!(prepared_ask(pool, run_thread, "ask", &ask).await.is_err());
        let PreparedAsk::Request { request, questions } =
            prepared_ask(pool, caller, "ask", &ask).await.unwrap()
        else {
            panic!("the request belongs to the asking thread");
        };
        let question = questions[0]["question"].as_str().unwrap();
        let (facts, quoted) = split_reason(question);
        assert_quoted(quoted);
        assert!(facts.starts_with("**Let \u{201c}"), "{facts}");
        assert!(facts.contains("- `Bash(curl:*)`"), "{facts}");
        assert!(!facts.contains("ID:"), "{facts}");
        assert!(!holds_uuid(question), "{question}");
        assert!(facts.contains("curl"), "{facts}");
        assert!(!facts.contains("git"), "{facts}");
        assert!(!facts.contains("fake"), "{facts}");
        if let Some(prior) = saved_breadth.replace(request.breadth) {
            assert_eq!(Some(prior), saved_breadth);
        }
    }
    let card = ask_prepared(bus, caller, &last_id).await;
    let posted_in: Vec<Uuid> = sqlx::query_scalar(
        "SELECT thread_id FROM events WHERE event_type = 'UserQuestionAsked'
          AND payload->>'tool_use_id' = $1",
    )
    .bind(&card.tool_use_id)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(posted_in, vec![caller]);
    assert_eq!(
        card.labels(),
        [ALWAYS_ALLOW_LABEL, ALWAYS_DENY_LABEL, CANCEL_LABEL],
        "no run waits on the card, so it offers no Allow once and declines with Cancel"
    );
    if edit_before_answer {
        engine
            .emit_trigger_write(
                TriggerWrite::Updated,
                "daily",
                json!({
                    "trigger_id": "daily",
                    "run": {"type": "intent", "intent": "Review the test again"},
                }),
                None,
            )
            .await
            .unwrap();
    }
    let result = answer_pending_question(
        &engine,
        caller,
        card.tool_use_id.clone(),
        card.pick(pick),
        Some(owner_device()),
    )
    .await;
    assert!(matches!(result, AnswerResult::Resumed), "{result:?}");
    let config = engine.trigger_configs.read().unwrap()["daily"].clone();
    let grants: Vec<&str> = config
        .program_grants
        .iter()
        .map(|grant| grant.pattern.as_str())
        .collect();
    let (granted, denied): (&[&str], &[&str]) = if pick == ALWAYS_DENY_LABEL {
        (&[], &["Bash(curl:*)"])
    } else {
        (&["Bash(curl:*)"], &[])
    };
    assert_eq!(grants, granted);
    assert_eq!(config.program_denies, denied);
    assert!(config.folder_denies.is_empty());
    let standing: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'PermissionGranted'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        standing, 0,
        "the answer writes the trigger, not a permission"
    );
}

pub async fn run_asked_ahead_folder_card(
    engine: SharedEngine,
    workspace_path: PathBuf,
    pick: &str,
) {
    use lucidos_engine::core::trigger_folder_grant::TriggerFolderGrant;

    let bus = &engine.event_bus;
    engine
        .emit_trigger_write(
            TriggerWrite::Created,
            "daily",
            json!({
                "trigger_id": "daily",
                "name": "Daily",
                "schedule": ["0 0 2 * * *"],
                "timezone": "UTC",
                "run": {"type": "intent", "intent": "Review test"},
            }),
            None,
        )
        .await
        .unwrap();
    let refused = tempdir_outside_shared_temp();
    let grant = TriggerFolderGrant::inspect(refused.path(), &workspace_path).unwrap();
    let run_thread = agent_thread(bus).await;
    let definition_digest = engine.trigger_configs.read().unwrap()["daily"].definition_digest();
    let items = vec![BatchItem::TriggerFolderGrant {
        trigger_id: "daily".into(),
        definition_digest,
        grant: serde_json::to_value(&grant).unwrap(),
        queue_entry_id: Some(Uuid::new_v4()),
        run_thread_id: run_thread,
    }];
    let batch = Batch {
        digest: items_digest(&items).unwrap(),
        items,
    };
    raise_request(
        bus,
        run_thread,
        RequestCard {
            question: "Grant this folder and run again?".into(),
            header: "Folder grant",
            action: Action::RunBatch,
            breadth: None,
            options: vec![RequestOption {
                label: "Grant and run again".into(),
                description: "Grant this folder and run again.".into(),
                choice: PermissionChoice::grant(
                    Lifetime::Once,
                    Holder::Thread {
                        thread_id: run_thread,
                    },
                ),
            }],
            batch: Some(batch),
        },
        EventChannel::Trigger,
    )
    .await
    .unwrap();

    let caller = agent_thread(bus).await;
    let state = permission_test_state(engine.clone(), workspace_path).await;
    let Json(result) = prepare_permission_request(
        State(state),
        agent_headers(Some(caller)),
        Json(
            serde_json::from_value(json!({
                "action": "grant-trigger-folders",
                "target_trigger_id": "daily",
                "reason": "Consider a different folder too.",
            }))
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    let card = ask_prepared(bus, caller, result["request_id"].as_str().unwrap()).await;
    let result = answer_pending_question(
        &engine,
        caller,
        card.tool_use_id.clone(),
        card.pick(pick),
        Some(owner_device()),
    )
    .await;
    assert!(matches!(result, AnswerResult::Resumed), "{result:?}");
    let config = engine.trigger_configs.read().unwrap()["daily"].clone();
    if pick == ALWAYS_DENY_LABEL {
        assert!(config.folder_grants.is_empty(), "a deny grants nothing");
        assert_eq!(config.folder_denies, vec![grant.folder]);
    } else {
        assert_eq!(config.folder_grants, vec![grant]);
        assert!(config.folder_denies.is_empty());
    }
    assert!(config.program_denies.is_empty());
}

pub async fn run_home_asks_for_named_folders_and_only_the_owners_tap_saves_them(
    engine: SharedEngine,
    pool: &PgPool,
    workspace_path: PathBuf,
) {
    use crate::engine::home_thread::ensure_home_thread;

    let bus = &engine.event_bus;
    engine
        .emit_trigger_write(
            TriggerWrite::Created,
            "clips",
            json!({
                "trigger_id": "clips", "name": "Clips", "schedule": ["0 0 2 1 1 *"],
                "timezone": "UTC", "run": {"type": "intent", "intent": "Speak the cues"},
            }),
            None,
        )
        .await
        .unwrap();
    let home = ensure_home_thread(bus, pool).await.unwrap();
    open_turn(bus, home, owner_device()).await;
    let state = permission_test_state(engine.clone(), workspace_path).await;
    let outside = tempdir_outside_shared_temp();
    let clips = outside.path().canonicalize().unwrap().join("static clips");
    std::fs::create_dir(&clips).unwrap();
    let Json(result) = prepare_permission_request(
        State(state.clone()),
        agent_headers(Some(home)),
        Json(
            serde_json::from_value(json!({
                "action": "grant-trigger-folders", "target_trigger_id": "clips",
                "folders": [&clips], "reason": "Write the spoken cues.",
            }))
            .unwrap(),
        ),
    )
    .await
    .expect("Home may ask for a trigger grant");
    let card = ask_prepared(bus, home, result["request_id"].as_str().unwrap()).await;
    let answer = |actor: MessageOrigin| {
        answer_pending_question(
            &engine,
            home,
            card.tool_use_id.clone(),
            card.pick(ALWAYS_ALLOW_LABEL),
            Some(actor),
        )
    };
    let agent = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: Some(home),
        emitting_trigger_id: None,
    };
    assert!(!matches!(answer(agent).await, AnswerResult::Resumed));
    assert!(engine.trigger_configs.read().unwrap()["clips"]
        .folder_grants
        .is_empty());
    assert!(matches!(
        answer(owner_device()).await,
        AnswerResult::Resumed
    ));
    let saved: Vec<_> = engine.trigger_configs.read().unwrap()["clips"]
        .folder_grants
        .iter()
        .map(|grant| grant.folder.clone())
        .collect();
    assert_eq!(saved, vec![clips]);
}

pub async fn run_trigger_grant_requested_at_creation_commits_with_its_answer(
    engine: SharedEngine,
    pool: &PgPool,
    workspace_path: PathBuf,
) {
    let caller = agent_thread(&engine.event_bus).await;
    let state = permission_test_state(engine.clone(), workspace_path).await;
    let outside = tempdir_outside_shared_temp();
    let folder = outside
        .path()
        .canonicalize()
        .unwrap()
        .join("Reports `2026`");
    std::fs::create_dir(&folder).unwrap();
    let Json(created) = super::super::triggers::create_trigger(
        State(state.clone()),
        agent_headers(Some(caller)),
        Json(
            serde_json::from_value(json!({
                "name": "Daily reports",
                "cron_expressions": ["0 0 2 1 1 *"],
                "run": {"type": "intent", "intent": "Prepare the report"},
                "folder_grants": [&folder],
                "program_grants": ["curl"],
            }))
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    assert!(created.success, "{:?}", created.error);
    assert!(created
        .warnings
        .unwrap()
        .iter()
        .any(|warning| warning.contains("without starting a new turn")));
    let (queued_in, asked_seq): (Uuid, i64) = sqlx::query_as(
        "SELECT thread_id, sequence FROM events WHERE event_type = 'UserQuestionQueued'",
    )
    .fetch_one(pool)
    .await
    .expect("the create queued a grant card");
    assert_eq!(queued_in, caller);
    end_chat_turn(&engine.event_bus, caller).await;
    crate::engine::card_queue::release(&engine, caller)
        .await
        .unwrap();
    let (posted_in, payload): (Uuid, serde_json::Value) = sqlx::query_as(
        "SELECT thread_id, payload FROM events WHERE event_type = 'UserQuestionAsked'",
    )
    .fetch_one(pool)
    .await
    .expect("the turn's end posted the grant card");
    assert_eq!(posted_in, caller);
    let created_seq: i64 = sqlx::query_scalar(
        "SELECT sequence FROM events WHERE event_type = 'TriggerCreated' AND payload->>'name' = 'Daily reports'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(
        asked_seq < created_seq,
        "the grant card is recorded before the trigger becomes runnable"
    );
    assert!(payload["question"]
        .as_str()
        .unwrap()
        .contains(folder.to_str().unwrap()));
    assert!(payload["question"].as_str().unwrap().contains("curl"));
    let tool_use_id = payload["tool_use_id"].as_str().unwrap();
    let option_id = payload["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["label"] == ALWAYS_ALLOW_LABEL)
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let allow = || {
        answer_pending_question(
            &engine,
            caller,
            tool_use_id.into(),
            AnswerKind::Selected {
                option_id: option_id.into(),
            },
            Some(owner_device()),
        )
    };
    assert!(engine
        .trigger_configs
        .read()
        .unwrap()
        .values()
        .all(|config| { config.folder_grants.is_empty() && config.program_grants.is_empty() }));

    sqlx::query(
        "ALTER TABLE events ADD CONSTRAINT test_grant_append_fails
                 CHECK (event_type <> 'TriggerUpdated')",
    )
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(allow().await, AnswerResult::Conflict(_)));
    let answered: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM events WHERE event_type = 'UserQuestionAnswered'
         AND payload->>'tool_use_id' = $1)",
    )
    .bind(tool_use_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!answered, "a failed grant write must leave the card open");
    sqlx::query("ALTER TABLE events DROP CONSTRAINT test_grant_append_fails")
        .execute(pool)
        .await
        .unwrap();
    assert!(matches!(allow().await, AnswerResult::Resumed));

    let config = engine
        .trigger_configs
        .read()
        .unwrap()
        .values()
        .find(|config| config.name == "Daily reports")
        .unwrap()
        .clone();
    assert_eq!(config.folder_grants.len(), 1);
    assert_eq!(config.folder_grants[0].folder, folder);
    assert_eq!(config.program_grants.len(), 1);
    assert_eq!(config.program_grants[0].pattern, "Bash(curl:*)");
    let quiet: bool = sqlx::query_scalar(
        "SELECT (payload->>'quiet')::bool FROM events WHERE event_type = 'UserQuestionAnswered'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(quiet);
    let edit = |folder: &std::path::Path| {
        super::super::triggers::update_trigger(
            State(state.clone()),
            axum::extract::Query(serde_json::from_value(json!({"id": config.id})).unwrap()),
            agent_headers(Some(caller)),
            Json(
                serde_json::from_value(json!({
                    "folder_grants": [folder],
                    "program_grants": ["curl"],
                    "wake_on_grant_answer": true,
                }))
                .unwrap(),
            ),
        )
    };
    let Json(edited) = edit(&folder).await.unwrap();
    assert!(
        edited.success && edited.warnings.is_none(),
        "{:?}",
        edited.error
    );
    let drafts = outside.path().canonicalize().unwrap().join("Draft reports");
    std::fs::create_dir(&drafts).unwrap();
    let Json(edited) = edit(&drafts).await.unwrap();
    assert!(
        edited.success
            && edited.warnings.as_ref().is_some_and(|warnings| {
                warnings
                    .iter()
                    .any(|warning| warning.contains("starts a new turn"))
            }),
        "{:?}",
        edited.error
    );
    let questions: Vec<String> = sqlx::query_scalar(
        "SELECT payload->>'question' FROM events WHERE event_type = 'UserQuestionAsked'
           AND thread_id = $1 ORDER BY sequence",
    )
    .bind(caller)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(questions.len(), 2);
    assert!(questions[1].contains(drafts.to_str().unwrap()));
    assert!(!questions[1].contains(folder.to_str().unwrap()));
    assert!(!questions[1].contains("curl"));
    let card: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE event_type = 'UserQuestionAsked'
           AND thread_id = $1 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(caller)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(card["permission_request"]["wakes_thread"], true);
    let id = card["tool_use_id"].as_str().unwrap();
    let option_id = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["label"] == ALWAYS_ALLOW_LABEL)
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let pick = |actor, picked_by| {
        crate::engine::agent_question::answer_pending_question_picked_by(
            &engine,
            caller,
            id.into(),
            AnswerKind::Selected {
                option_id: option_id.into(),
            },
            actor,
            None,
            picked_by,
        )
    };
    use crate::engine::permission::PickedBy;
    assert!(matches!(
        pick(None, PickedBy::Tap).await,
        AnswerResult::Conflict(_)
    ));
    assert!(matches!(
        pick(
            Some(owner_device()),
            PickedBy::Typed {
                message_event_id: Uuid::new_v4()
            }
        )
        .await,
        AnswerResult::Conflict(_)
    ));
    assert!(matches!(
        pick(Some(owner_device()), PickedBy::Tap).await,
        AnswerResult::Resumed
    ));
    let quiet: bool = sqlx::query_scalar(
        "SELECT COALESCE((payload->>'quiet')::bool, false) FROM events
         WHERE event_type = 'UserQuestionAnswered' AND payload->>'tool_use_id' = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!quiet);
    let note: String = sqlx::query_scalar(
        "SELECT payload->>'text' FROM events WHERE thread_id = $1 AND event_type = 'PromptInjected'
         AND payload->>'text' LIKE '[Engine note: permission card answered]%'",
    )
    .bind(caller)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(note.contains(ALWAYS_ALLOW_LABEL));
    assert!(note.contains("saved for future runs"));
    assert!(engine.trigger_configs.read().unwrap()[&config.id]
        .folder_grants
        .iter()
        .any(|grant| grant.folder == drafts));
}

pub async fn run_a_grant_only_trigger_update_asks_the_owner(engine: SharedEngine, pool: &PgPool) {
    use crate::engine::ports::tools::ToolExecutionOutcome;

    let outside = tempdir_outside_shared_temp();
    let folder = outside.path().canonicalize().unwrap();
    let update = |thread, args: serde_json::Value| {
        let engine = engine.clone();
        async move {
            let tools = engine.tool_registry_port().unwrap();
            let name = crate::llm::tool_names::UPDATE_TRIGGER;
            match tools
                .execute_tool(&engine, name, &args, "", Uuid::new_v4(), None, thread)
                .await
            {
                ToolExecutionOutcome::Success(text) => Ok(text),
                ToolExecutionOutcome::Error { text, .. } => Err(text),
                other => panic!("unexpected trigger tool outcome: {other:?}"),
            }
        }
    };
    let config = |id: &str| engine.trigger_configs.read().unwrap()[id].clone();

    for (id, key, value) in [
        ("by-program", "program_grants", json!(["curl"])),
        ("by-folder", "folder_grants", json!([&folder])),
    ] {
        engine
            .emit_trigger_write(
                TriggerWrite::Created,
                id,
                json!({
                    "trigger_id": id, "name": id, "schedule": ["0 0 2 1 1 *"],
                    "timezone": "UTC", "run": {"type": "intent", "intent": "Review test"},
                }),
                None,
            )
            .await
            .unwrap();
        let caller = agent_thread(&engine.event_bus).await;
        end_chat_turn(&engine.event_bus, caller).await;

        for empty in [
            json!({"trigger_id": id}),
            json!({"trigger_id": id, "wake_on_grant_answer": true}),
            json!({"trigger_id": id, key: []}),
        ] {
            let refusal = update(caller, empty).await.unwrap_err();
            assert!(refusal.contains("At least one field"), "{refusal}");
        }

        let ask = json!({"trigger_id": id, key: value});
        let reply = update(caller, ask.clone()).await.unwrap();
        assert!(!reply.contains("Changed:"), "{reply}");
        assert!(reply.contains("await the owner's answer"), "{reply}");
        let cards: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM events
              WHERE event_type = 'UserQuestionAsked' AND thread_id = $1",
        )
        .bind(caller)
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(cards.len(), 1, "one card asks for the grant");
        let before = config(id);
        assert!(before.program_grants.is_empty() && before.folder_grants.is_empty());

        let option_id = cards[0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["label"] == ALWAYS_ALLOW_LABEL)
            .unwrap()["id"]
            .as_str()
            .unwrap();
        let answered = answer_pending_question(
            &engine,
            caller,
            cards[0]["tool_use_id"].as_str().unwrap().into(),
            AnswerKind::Selected {
                option_id: option_id.into(),
            },
            Some(owner_device()),
        )
        .await;
        assert!(matches!(answered, AnswerResult::Resumed), "{answered:?}");
        let after = config(id);
        assert_eq!(after.program_grants.len() + after.folder_grants.len(), 1);

        let reply = update(caller, ask).await.unwrap();
        assert!(!reply.contains("Changed:"), "{reply}");
        assert!(reply.contains("already has"), "{reply}");
    }
}

pub async fn run_allow_once_on_an_older_trigger_grant_card_saves_nothing(
    engine: SharedEngine,
    pool: &PgPool,
    workspace_path: PathBuf,
) {
    let caller = agent_thread(&engine.event_bus).await;
    end_chat_turn(&engine.event_bus, caller).await;
    let state = permission_test_state(engine.clone(), workspace_path).await;
    let Json(created) = super::super::triggers::create_trigger(
        State(state.clone()),
        agent_headers(Some(caller)),
        Json(
            serde_json::from_value(json!({
                "name": "Daily reports",
                "cron_expressions": ["0 0 2 1 1 *"],
                "run": {"type": "intent", "intent": "Prepare the report"},
                "program_grants": ["curl"],
            }))
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    assert!(created.success, "{:?}", created.error);
    let card_options = |tool_use_id: String| {
        let pool = pool.clone();
        async move {
            let options: serde_json::Value = sqlx::query_scalar(
                "SELECT payload->'options' FROM events WHERE event_type = 'UserQuestionAsked'
                   AND payload->>'tool_use_id' = $1",
            )
            .bind(tool_use_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            options.as_array().unwrap().clone()
        }
    };
    let (current_id, breadth): (String, String) = sqlx::query_as(
        "SELECT payload->>'tool_use_id', payload->'permission_request'->>'breadth'
           FROM events WHERE event_type = 'UserQuestionAsked'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let pick = |options: &[serde_json::Value], label: &str| AnswerKind::Selected {
        option_id: options
            .iter()
            .find(|option| option["label"] == label)
            .unwrap_or_else(|| panic!("the card offers {label}"))["id"]
            .as_str()
            .unwrap()
            .into(),
    };
    let current = card_options(current_id.clone()).await;
    assert!(matches!(
        answer_pending_question(
            &engine,
            caller,
            current_id,
            pick(&current, CANCEL_LABEL),
            Some(owner_device()),
        )
        .await,
        AnswerResult::Resumed
    ));

    let older_id = raise_request(
        &engine.event_bus,
        caller,
        RequestCard {
            question: "**Grant this access to the trigger?**".into(),
            header: "Permission",
            action: Action::GrantTriggerPrograms,
            breadth: Some(breadth),
            options: vec![RequestOption {
                label: ALLOW_ONCE_LABEL.into(),
                description: "Just this one time.".into(),
                choice: PermissionChoice::grant(
                    Lifetime::Once,
                    Holder::Thread { thread_id: caller },
                ),
            }],
            batch: None,
        },
        EventChannel::Chat,
    )
    .await
    .unwrap();
    let older = card_options(older_id.clone()).await;
    let result = answer_pending_question(
        &engine,
        caller,
        older_id,
        pick(&older, ALLOW_ONCE_LABEL),
        Some(owner_device()),
    )
    .await;
    assert!(matches!(result, AnswerResult::Conflict(_)), "{result:?}");
    assert!(engine
        .trigger_configs
        .read()
        .unwrap()
        .values()
        .all(|config| config.program_grants.is_empty()));
}

pub async fn run_thread_archive_honors_permission_requests(
    engine: SharedEngine,
    pool: &PgPool,
    workspace_path: PathBuf,
) {
    use axum::body::{to_bytes, Body};
    use axum::http::{HeaderMap, Request, StatusCode};
    use tower::ServiceExt;

    use crate::core::subprocess_origin::{mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN};

    let bus = &engine.event_bus;
    let caller = agent_thread(bus).await;
    let sibling = agent_thread(bus).await;
    let ancestor = agent_thread(bus).await;
    let granted_target = agent_thread(bus).await;
    let trigger_target = agent_thread(bus).await;
    let child = agent_thread(bus).await;
    let grandchild = agent_thread(bus).await;
    for (id, parent) in [(child, ancestor), (grandchild, child)] {
        sqlx::query("UPDATE thread_summaries SET parent_thread_id = $1 WHERE thread_id = $2")
            .bind(parent)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }
    for target in [sibling, grandchild, granted_target, trigger_target] {
        end_chat_turn(bus, target).await;
    }

    let state = permission_test_state(engine.clone(), workspace_path).await;
    let app = router()
        .merge(crate::api::threads::router())
        .with_state(state);
    let send = |headers, path: String, body: Body| {
        let mut request = Request::post(path)
            .header("content-type", "application/json")
            .body(body)
            .unwrap();
        request.headers_mut().extend(headers);
        app.clone().oneshot(request)
    };
    let ask = |caller, target| {
        send(
            agent_headers(Some(caller)),
            "/permission-requests".into(),
            Body::from(
                json!({
                    "action": Action::Archive,
                    "target_thread_id": target,
                    "reason": "Archive a settled thread.",
                })
                .to_string(),
            ),
        )
    };
    let archive_with =
        |headers, target| send(headers, format!("/threads/{target}/archive"), Body::empty());
    let archive = |caller, target| archive_with(agent_headers(Some(caller)), target);

    let denied = archive(caller, sibling).await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    open_turn(bus, caller, owner_device()).await;
    for (caller, target) in [(caller, sibling), (ancestor, grandchild)] {
        let response = ask(caller, target).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("already hold the authority"));

        let response = archive(caller, target).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let source: String = sqlx::query_scalar(
            "SELECT payload->'actor'->>'source_thread_id'
             FROM events WHERE thread_id = $1 AND event_type = 'ThreadArchived'",
        )
        .bind(target)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(source, caller.to_string());
    }

    let grant_ask = thread_ask(
        pool,
        ancestor,
        Action::Archive,
        Some(granted_target),
        "Archive it.",
    )
    .await
    .unwrap();
    grant(bus, ancestor, grant_ask, ALLOW_ONCE_LABEL).await;
    assert_eq!(
        archive(ancestor, sibling).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let response = archive(ancestor, granted_target).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        archive(ancestor, granted_target).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let response = archive_with(agent_headers(None), trigger_target)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let trigger_id = "archive-example";
    bus.emit(BusEvent::System(
        crate::engine::event_bus::SystemEvent::TriggerCreated {
            trigger_id: trigger_id.into(),
            payload: json!({ "trigger_id": trigger_id }),
            actor: Some(owner_device()),
        },
    ))
    .await
    .unwrap();
    let token = mint_agent_origin_token(None, 0, Some(trigger_id)).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
    let response = archive_with(headers, trigger_target).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let source: String = sqlx::query_scalar(
        "SELECT payload->'actor'->>'emitting_trigger_id'
         FROM events WHERE thread_id = $1 AND event_type = 'ThreadArchived'",
    )
    .bind(trigger_target)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(source, trigger_id);

    drop(app);
}
