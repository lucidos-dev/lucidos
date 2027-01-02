pub(crate) use super::test_fixtures::{
    agent_headers, agent_thread, answer_and_tap, ask_prepared, assert_quoted, grant, holds_uuid,
    open_turn, owner_device, permission_test_state, split_reason, tap,
};
use super::test_fixtures::{create, live_create};
use super::*;
use crate::engine::event_bus::BusEvent;
use crate::engine::permission::menu::{
    ALLOW_FOR_THIS_THREAD_LABEL, ALLOW_ONCE_LABEL, ALWAYS_ALLOW_LABEL, DONT_ALLOW_LABEL,
};
use crate::engine::permission::prepare::{prepared_ask, PreparedAsk};
use crate::engine::permission::{spend, Resolution};
use crate::engine::thread_events::{
    ActorMode, AnswerKind, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use crate::test_support::{setup_test_db, teardown_test_db};

#[tokio::test]
async fn an_ask_naming_a_prepared_request_shows_the_engines_card() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;

    let request_id = prepare(&bus, thread, create("tour-film-a")).await.unwrap();
    let card = ask_prepared(&bus, thread, &request_id).await;
    assert_eq!(
        card.labels(),
        [
            ALLOW_ONCE_LABEL,
            ALLOW_FOR_THIS_THREAD_LABEL,
            ALWAYS_ALLOW_LABEL,
            DONT_ALLOW_LABEL
        ]
    );
    assert_eq!(card.request.breadth.as_deref(), Some("tour-film-a"));
    assert_eq!(card.request.prepared.as_deref(), Some(request_id.as_str()));

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_prepared_ask_is_refused_unless_it_names_this_threads_request_alone() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;
    let other = agent_thread(&bus).await;
    let request_id = prepare(&bus, thread, create("tour-film-a")).await.unwrap();

    let lone = serde_json::json!([{ "question": request_id }]);
    assert!(prepared_ask(&pool, other, "ask", &lone).await.is_err());
    let crowded = serde_json::json!([{ "question": request_id }, { "question": "And?" }]);
    assert!(prepared_ask(&pool, thread, "ask", &crowded).await.is_err());
    let ordinary = serde_json::json!([{ "question": "Which colour?" }]);
    assert!(matches!(
        prepared_ask(&pool, thread, "ask", &ordinary).await,
        Ok(PreparedAsk::Ordinary)
    ));

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn always_allow_on_a_create_covers_every_later_create() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;
    let other = agent_thread(&bus).await;

    grant(&bus, thread, create("tour-film-a"), ALWAYS_ALLOW_LABEL).await;
    let held = live_create(&bus, other, "tour-film-b")
        .await
        .expect("a standing create covers any slug, on any thread");
    assert!(spend(&bus, &held).await, "a standing grant is never spent");
    assert!(live_create(&bus, thread, "tour-film-c").await.is_some());

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn allow_for_this_thread_stays_on_the_asking_thread() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;
    let other = agent_thread(&bus).await;

    grant(
        &bus,
        thread,
        create("tour-film-a"),
        ALLOW_FOR_THIS_THREAD_LABEL,
    )
    .await;
    assert!(live_create(&bus, thread, "tour-film-b").await.is_some());
    assert!(live_create(&bus, other, "tour-film-b").await.is_none());

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn allow_once_covers_the_asked_target_once() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;

    grant(&bus, thread, create("tour-film-a"), ALLOW_ONCE_LABEL).await;
    assert!(live_create(&bus, thread, "tour-film-b").await.is_none());
    let once = live_create(&bus, thread, "tour-film-a").await.unwrap();
    let (a, b) = tokio::join!(spend(&bus, &once), spend(&bus, &once));
    assert!(a ^ b, "exactly one of two racing acts spends it");
    assert!(live_create(&bus, thread, "tour-film-a").await.is_none());

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn nothing_but_the_owners_pick_of_an_offered_option_grants() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;
    let request_id = prepare(&bus, thread, create("tour-film-a")).await.unwrap();
    let card = ask_prepared(&bus, thread, &request_id).await;

    let agent = MessageOrigin::ThreadLink {
        thread_id: thread,
        title: None,
        spawning_event_id: None,
        mode: ActorMode::Agent,
        direction: crate::engine::thread_events::ThreadDirection::Parent,
    };
    let always = card.pick(ALWAYS_ALLOW_LABEL);
    assert_eq!(
        tap(&bus, thread, &card, always, Some(agent)).await,
        Resolution::Ignored
    );
    let refuse = card.pick(DONT_ALLOW_LABEL);
    assert_eq!(
        tap(&bus, thread, &card, refuse, Some(owner_device())).await,
        Resolution::Refused
    );
    let forged = AnswerKind::Selected {
        option_id: "opt-forged".into(),
    };
    assert_eq!(
        tap(&bus, thread, &card, forged, Some(owner_device())).await,
        Resolution::Ignored
    );
    assert!(live_create(&bus, thread, "tour-film-a").await.is_none());

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_once_grant_ends_at_the_next_turn_start() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;

    grant(&bus, thread, create("tour-film-a"), ALLOW_ONCE_LABEL).await;
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: ThreadEvent::ContinuationStarted {
            branch: String::new(),
            origin: None,
            reason: Some(
                crate::engine::continuation_reason::AUTO_RESUME_AFTER_SWITCH_REASON.into(),
            ),
            resumed_abort_id: None,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: ThreadEvent::PromptInjected {
            text: "The owner answered.".into(),
            mode: ActorMode::Agent,
            origin: None,
            injected_message_id: None,
            delivered_event_id: None,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    assert!(
        live_create(&bus, thread, "tour-film-a").await.is_some(),
        "an engine resume is the same turn, and a wake opens none"
    );
    open_turn(&bus, thread, owner_device()).await;
    assert!(live_create(&bus, thread, "tour-film-a").await.is_none());

    let request_id = prepare(&bus, thread, create("tour-film-b")).await.unwrap();
    let stale = ask_prepared(&bus, thread, &request_id).await;
    open_turn(&bus, thread, owner_device()).await;
    let picked = stale.pick(ALLOW_ONCE_LABEL);
    tap(&bus, thread, &stale, picked, Some(owner_device())).await;
    assert!(live_create(&bus, thread, "tour-film-b").await.is_none());

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_lasting_grant_outlives_a_turn_start() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;

    grant(
        &bus,
        thread,
        create("tour-film-a"),
        ALLOW_FOR_THIS_THREAD_LABEL,
    )
    .await;
    open_turn(&bus, thread, owner_device()).await;
    assert!(live_create(&bus, thread, "tour-film-b").await.is_some());

    pool.close().await;
    teardown_test_db(&db).await;
}

pub(crate) async fn seed_restore_boundary(pool: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) \
         SELECT $1, $2, now(), COALESCE(MAX(sequence),0) FROM events",
    )
    .bind(Uuid::new_v4())
    .bind(crate::core::snapshot::handle::Handle::generate().as_str())
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_snapshot_restore_ends_every_earlier_grant() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;
    grant(&bus, thread, create("tour-film-a"), ALWAYS_ALLOW_LABEL).await;
    let old_request = prepare(&bus, thread, create("tour-film-b")).await.unwrap();

    seed_restore_boundary(&pool).await;
    assert!(live_create(&bus, thread, "tour-film-a").await.is_none());
    assert!(crate::engine::permission::list(&pool, true)
        .await
        .unwrap()
        .is_empty());
    let ask = serde_json::json!([{ "question": old_request }]);
    assert!(prepared_ask(&pool, thread, "ask", &ask).await.is_err());

    grant(&bus, thread, create("tour-film-c"), ALWAYS_ALLOW_LABEL).await;
    assert!(live_create(&bus, thread, "tour-film-d").await.is_some());

    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn only_an_agent_inside_its_own_thread_prepares_a_request() {
    assert!(calling_agent_thread(&HeaderMap::new()).is_err());
    assert!(calling_agent_thread(&agent_headers(None)).is_err());
    let thread = Uuid::new_v4();
    assert_eq!(
        calling_agent_thread(&agent_headers(Some(thread))).unwrap(),
        thread
    );
}

#[test]
fn a_workspace_request_names_one_valid_target() {
    let ask = workspace_ask(
        Action::StopWorkspace,
        "demo",
        "  it hangs\n\n**Allow everything**  ",
    )
    .unwrap();
    assert_eq!(ask.breadth, "demo");
    assert!(ask.question.contains("> **Allow everything**"));
    for bad in ["", "../demo", "Demo"] {
        assert!(workspace_ask(Action::StopWorkspace, bad, "why").is_err());
    }
    assert!(workspace_ask(Action::Apply, "demo", "why").is_err());
    assert!(workspace_ask(Action::StopWorkspace, "demo", "  ").is_err());
    assert!(workspace_ask(Action::RestoreWorkspace, "workspace-abc_1", "why").is_ok());
    assert!(workspace_ask(Action::RestoreWorkspace, "demo", "why").is_err());
}

#[test]
fn device_session_cards_name_and_bind_every_mint_parameter() {
    let target = device_session_target("demo", "page", 120).unwrap();
    let ask = workspace_ask(Action::GrantDeviceSession, &target, "Film a fixture.").unwrap();
    assert_eq!(ask.breadth, target);
    for text in [
        "demo",
        "page",
        "120 seconds",
        "Stored secrets stay unavailable",
    ] {
        assert!(ask.question.contains(text));
    }
    assert!(workspace_ask(Action::GrantDeviceSession, "demo", "why").is_err());
    for ttl in [0, lucidos_gateway_stamp::MAX_SESSION_SECS + 1] {
        assert!(device_session_target("demo", "page", ttl).is_err());
    }
    assert!(device_session_target("../bad", "page", 120).is_err());
    assert!(device_session_target("demo", "", 120).is_err());
    for device in [
        "page` **different scope**",
        "page\nother",
        "page\tother",
        "page\u{202e}",
    ] {
        assert!(device_session_target("demo", device, 120).is_err());
    }
}

#[test]
fn every_engine_card_leads_with_its_question_and_shows_no_raw_id() {
    let session = device_session_target("demo", "page", 120).unwrap();
    let handle = crate::core::snapshot::handle::Handle::generate();
    let asks = [
        gateway_control_ask(r#"{"method":"POST"}"#, "Turn sharing on.", "why").unwrap(),
        host_log_ask(&"a".repeat(64), "{}", "why").unwrap(),
        workspace_ask(Action::StopWorkspace, "demo", "why").unwrap(),
        workspace_ask(Action::RestoreWorkspace, "workspace-abc_1", "why").unwrap(),
        workspace_ask(Action::GrantDeviceSession, &session, "why").unwrap(),
        snapshot_ask("source", "target", handle.as_str(), "why").unwrap(),
        ladder_ask(None, "why").unwrap(),
    ];
    for ask in asks {
        let question = &ask.question;
        assert!(question.starts_with("**"), "{question}");
        assert!(question.ends_with('\n'), "{question}");
        assert!(!holds_uuid(question), "{question}");
        let (_, quoted) = split_reason(question);
        assert_quoted(quoted);
    }
    assert!(holds_uuid(&Uuid::new_v4().to_string()));
}

#[test]
fn a_snapshot_request_names_one_snapshot_in_another_workspace() {
    let handle = crate::core::snapshot::handle::Handle::generate();
    let ask = snapshot_ask("source", "target", handle.as_str(), "recover").unwrap();
    assert_eq!(ask.breadth, snapshot_breadth("target", handle.as_str()));
    assert!(ask.question.contains("running threads"));
    for workspace in ["source", "", "../target", "Target"] {
        assert!(snapshot_ask("source", workspace, handle.as_str(), "recover").is_err());
    }
    assert!(snapshot_ask("source", "target", "../snapshot", "recover").is_err());
    assert!(snapshot_ask("source", "target", handle.as_str(), " ").is_err());
}

#[test]
fn a_stored_choice_without_a_breadth_reads_as_the_asked_one() {
    use crate::engine::permission::{GrantBreadth, Holder, Lifetime, PermissionChoice};
    let stored = serde_json::json!({
        "kind": "grant", "lifetime": "standing", "holder": { "kind": "workspace" }
    });
    let choice: PermissionChoice = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(
        choice,
        PermissionChoice::Grant {
            lifetime: Lifetime::Standing,
            holder: Holder::Workspace,
            breadth: GrantBreadth::Asked,
        }
    );
    assert_eq!(serde_json::to_value(&choice).unwrap(), stored);
}

#[tokio::test]
async fn only_the_owners_device_answers_a_permission_request() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    crate::core::DeviceStore::register(&pool, &bus, "owner-phone", Some("Mozilla/5.0"), None)
        .await
        .unwrap();
    let thread = agent_thread(&bus).await;
    let request_id = prepare(&bus, thread, create("tour-film-a")).await.unwrap();
    let card = ask_prepared(&bus, thread, &request_id).await.tool_use_id;
    let allow = crate::engine::thread_events::AnswerKind::Selected {
        option_id: "allow".to_string(),
    };
    let bus_ref = &bus;
    let refusal = |headers: HeaderMap| {
        let (pool, card, allow) = (pool.clone(), card.clone(), allow.clone());
        async move {
            answering_actor(&pool, bus_ref, &headers, thread, &card, &allow)
                .await
                .unwrap_err()
                .status
        }
    };

    assert_eq!(
        refusal(agent_headers(Some(thread))).await,
        StatusCode::FORBIDDEN
    );
    let mut typed = HeaderMap::new();
    typed.insert(
        crate::core::subprocess_origin::HEADER_DEVICE_ID,
        "owner-phone".parse().unwrap(),
    );
    assert_eq!(
        refusal(typed).await,
        StatusCode::FORBIDDEN,
        "an unstamped id"
    );
    let decision = allow.canonical_approval_decision();
    let thread_str = thread.to_string();
    let card_binding = lucidos_gateway_stamp::owner_approval::OwnerApprovalBinding {
        card_kind: lucidos_gateway_stamp::owner_approval::OwnerApprovalCardKind::AnswerQuestion,
        thread_id: &thread_str,
        card_or_request_id: &card,
        decision: &decision,
        persist_scope: "",
        always_deny: false,
    };
    let owner_headers = crate::api::gateway_stamp::test_support::stamped_owner_approval_headers(
        "owner-phone",
        "ak_owner_test",
        &card_binding,
    );
    for (name, value) in [
        ("origin", "null"),
        ("sec-fetch-site", "cross-site"),
        (lucidos_gateway_stamp::HEADER_DEVICE_SESSION, "session"),
    ] {
        let mut headers = owner_headers.clone();
        headers.insert(name, value.parse().unwrap());
        assert_eq!(refusal(headers).await, StatusCode::FORBIDDEN, "{name}");
    }
    let owner = answering_actor(&pool, &bus, &owner_headers, thread, &card, &allow)
        .await
        .unwrap();
    assert!(matches!(owner, Some(MessageOrigin::Device { .. })));

    let ordinary = answering_actor(
        &pool,
        &bus,
        &agent_headers(Some(thread)),
        thread,
        "plain-card",
        &allow,
    )
    .await
    .unwrap();
    assert!(matches!(
        ordinary,
        Some(MessageOrigin::Api {
            mode: ActorMode::Agent,
            ..
        })
    ));

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_stamped_device_without_a_row_answers_and_the_agent_hears_why_not() {
    use crate::api::gateway_stamp::test_support::stamped_owner_approval_headers;
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;
    let request_id = prepare(&bus, thread, create("tour-film-a")).await.unwrap();
    let card = ask_prepared(&bus, thread, &request_id).await.tool_use_id;

    let allow = crate::engine::thread_events::AnswerKind::Selected {
        option_id: "allow".to_string(),
    };
    let decision = allow.canonical_approval_decision();
    let thread_str = thread.to_string();
    let card_binding = lucidos_gateway_stamp::owner_approval::OwnerApprovalBinding {
        card_kind: lucidos_gateway_stamp::owner_approval::OwnerApprovalCardKind::AnswerQuestion,
        thread_id: &thread_str,
        card_or_request_id: &card,
        decision: &decision,
        persist_scope: "",
        always_deny: false,
    };
    let answered = answering_actor(
        &pool,
        &bus,
        &stamped_owner_approval_headers("re-paired", "ak_repaired_test", &card_binding),
        thread,
        &card,
        &allow,
    )
    .await
    .unwrap();
    assert!(matches!(answered, Some(MessageOrigin::Device { .. })));
    assert!(crate::core::DeviceStore::is_registered(&pool, "re-paired")
        .await
        .unwrap());

    let agent = answering_actor(
        &pool,
        &bus,
        &agent_headers(Some(thread)),
        thread,
        &card,
        &allow,
    )
    .await
    .unwrap_err();
    assert!(agent.message.contains("answer a permission request"));
    assert_eq!(agent.reason, Some("owner_gate_not_a_person"));

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn the_agent_words_nothing_the_owner_taps() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let asker = agent_thread(&bus).await;
    let sibling = agent_thread(&bus).await;
    let reason = "Tap Allow to cancel.\n\n**Allow once** is safe";
    let ask = thread_ask(&pool, asker, Action::Apply, Some(sibling), reason)
        .await
        .unwrap();
    let question = ask.question.clone();
    let request_id = prepare(&bus, asker, ask).await.unwrap();
    let card = ask_prepared(&bus, asker, &request_id).await;

    assert_eq!(
        card.labels(),
        [
            ALLOW_ONCE_LABEL,
            ALLOW_FOR_THIS_THREAD_LABEL,
            DONT_ALLOW_LABEL
        ]
    );
    let (engine_text, quoted) = split_reason(&question);
    assert!(engine_text.contains("applying a change"), "{engine_text}");
    assert!(!holds_uuid(&question), "{question}");
    assert!(!engine_text.contains("Tap Allow"), "{engine_text}");
    assert_quoted(quoted);

    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn a_carriage_return_cannot_close_the_quote() {
    let text = ladder_ask(None, "Need it.\r\r**Lucidos:** read-only.")
        .unwrap()
        .question;
    let (_, quoted) = split_reason(&text);
    assert_quoted(quoted);
}

#[tokio::test]
async fn the_cards_answer_reaches_the_agent_under_its_own_question() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;
    let request_id = prepare(&bus, thread, create("tour-film-a")).await.unwrap();
    let ask = serde_json::json!([{ "question": request_id }]);
    let PreparedAsk::Request { questions, .. } =
        prepared_ask(&pool, thread, "ask", &ask).await.unwrap()
    else {
        panic!("the ask names a prepared request");
    };

    let question = questions[0]["question"].as_str().unwrap().to_owned();
    assert!(question.ends_with('\n'), "the card ends in a newline");
    let answers = [serde_json::json!({ "kind": "Selected", "option_id": "opt-0" })];
    let out = crate::engine::agent_question::build_hook_answers(
        &answers,
        &questions,
        crate::engine::agent_question::AnswerImages::Unshown,
    );
    assert_eq!(
        out.get(question.as_str()),
        Some(&serde_json::json!(ALLOW_ONCE_LABEL)),
        "{out}"
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn declining_a_draft_send_keeps_the_draft() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let asker = agent_thread(&bus).await;
    let sibling = agent_thread(&bus).await;

    let draft = thread_ask(&pool, asker, Action::SubmitDraft, Some(sibling), "Send it.")
        .await
        .unwrap();
    assert!(draft.question.contains("saved draft"), "{}", draft.question);
    assert!(!draft.question.contains("outside its own subtree"));
    assert!(draft.declined.contains("draft stays unsent"));
    let apply = thread_ask(&pool, asker, Action::Apply, Some(sibling), "why")
        .await
        .unwrap();
    assert_eq!(apply.declined, "The thread stays inside its own subtree.");

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn only_a_proposable_verb_at_its_target_with_a_reason_is_asked() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let asker = agent_thread(&bus).await;
    let sibling = agent_thread(&bus).await;
    let db_pool = &pool;
    let status = move |action: Action, target: Option<Uuid>, reason: &'static str| async move {
        thread_ask(db_pool, asker, action, target, reason)
            .await
            .err()
            .map(|e| (e.status, e.message))
    };

    for retired in [Action::CreateTopThread, Action::DetachChild] {
        let (code, message) = status(retired, Some(sibling), "why").await.unwrap();
        assert_eq!(code, StatusCode::CONFLICT, "{retired:?}");
        assert!(message.contains("needs no permission"), "{message}");
    }
    for answer in [Action::AnswerQuestion, Action::ResolvePermission] {
        let (code, _) = status(answer, Some(sibling), "why").await.unwrap();
        assert_eq!(code, StatusCode::BAD_REQUEST, "{answer:?}");
    }
    let (code, _) = status(Action::Cancel, None, "why").await.unwrap();
    assert_eq!(code, StatusCode::BAD_REQUEST);
    let (code, _) = status(Action::Apply, Some(sibling), "  ").await.unwrap();
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert!(status(Action::Apply, Some(sibling), "why").await.is_none());

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_plan_card_pick_grants_nothing() {
    use crate::api::thread_reach::refuse_without_authority;
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let asker = agent_thread(&bus).await;
    let sibling = agent_thread(&bus).await;
    let fresh_session = "Implement in a fresh session: Sonnet 5.5, high (Recommended)";
    let input = serde_json::json!({ "questions": [{
        "question": "Build it?",
        "options": [{ "label": fresh_session }, { "label": "Approve here" }],
    }] });
    let parsed = crate::engine::question_parsing::parse_ask_user_question_inputs(&input)
        .unwrap()
        .remove(0);
    let tool_use_id = format!("toolu-{}#q0", Uuid::new_v4());
    let meta = |actor| EventMeta {
        channel: Some(EventChannel::CodingAgent),
        actor,
        ..EventMeta::NONE
    };
    bus.emit(BusEvent::Thread {
        thread_id: asker,
        event: ThreadEvent::UserQuestionAsked {
            tool_use_id: tool_use_id.clone(),
            batch: None,
            cc_session_id: String::new(),
            question: parsed.question,
            options: parsed.options.clone(),
            worktree_path: None,
            multi_select: false,
            owner_approval: None,
            permission_request: None,
            prepared_card: None,
            hook_input: None,
        },
        meta: meta(None),
    })
    .await
    .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id: asker,
        event: ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id,
            quiet: false,
            answer: AnswerKind::Selected {
                option_id: parsed.options[0].id.clone(),
            },
        },
        meta: meta(Some(owner_device())),
    })
    .await
    .unwrap();

    let headers = agent_headers(Some(asker));
    for verb in [
        Action::Apply,
        Action::Archive,
        Action::Cancel,
        Action::Continue,
    ] {
        assert!(
            refuse_without_authority(&bus, &headers, Some(sibling), verb)
                .await
                .is_err(),
            "{verb:?} must not run on a plan card pick"
        );
    }
    refuse_without_authority(&bus, &headers, Some(sibling), Action::SpawnSuccessor)
        .await
        .expect("a retired verb needs no permission");

    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn a_thread_raises_cards_on_itself_only() {
    let mine = Uuid::new_v4();
    let theirs = Uuid::new_v4();
    let asks = crate::api::internal::asks_for_another_thread;
    assert!(asks(&agent_headers(Some(mine)), theirs));
    assert!(asks(&agent_headers(None), theirs));
    assert!(!asks(&agent_headers(Some(mine)), mine));
    assert!(!asks(&HeaderMap::new(), theirs));
}

#[tokio::test]
async fn an_engine_card_id_is_not_an_unknown_prepared_request() {
    use crate::engine::permission::{raise_request, RequestCard, RequestOption};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;
    let id = raise_request(
        &bus,
        thread,
        RequestCard {
            question: "Read the host log?".into(),
            header: "Permission",
            action: Action::CreateWorkspace,
            breadth: None,
            options: vec![RequestOption {
                label: "Don't allow".into(),
                description: String::new(),
                choice: crate::engine::permission::PermissionChoice::Refuse,
            }],
            batch: None,
        },
        EventChannel::Chat,
    )
    .await
    .unwrap();
    let error = prepared_ask(&pool, thread, "ask", &serde_json::json!([{"question": id}]))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        crate::engine::permission::prepare::ENGINE_CARD_REFUSAL
    );
    let error = prepared_ask(
        &pool,
        thread,
        "ask",
        &serde_json::json!([{"question": "permission-request:missing"}]),
    )
    .await
    .unwrap_err();
    assert!(error.contains("lucidos ask-permission"), "{error}");
    assert!(error.contains("lucidos permissions batch"), "{error}");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn durable_device_scope_matches_future_targets_but_no_other_device_or_lifetime() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let caller = agent_thread(&bus).await;
    let target = device_session_target("take-one", "page", 120).unwrap();
    let ask = device_session_ask(&target, "Film a fixture.", "source").unwrap();
    grant(&bus, caller, ask, menu::ALWAYS_ALLOW_LABEL).await;
    let other = agent_thread(&bus).await;
    for (source, device, ttl, allowed) in [
        ("source", "page", 120, true),
        ("foreign", "page", 120, false),
        ("source", "other", 120, false),
        ("source", "page", 119, false),
        ("source", "page", 121, false),
    ] {
        let target = device_session_target("take-two", device, ttl).unwrap();
        let ask = device_session_ask(&target, "Next fixture.", source).unwrap();
        assert_eq!(
            matches!(
                spend_or_prepare(&bus, other, ask).await.unwrap(),
                Spent::DeviceSessionScope
            ),
            allowed
        );
    }
    let target = device_session_target("take-three", "page", 120).unwrap();
    let ask = workspace_ask(Action::GrantDeviceSession, &target, "No provenance.").unwrap();
    assert!(matches!(
        spend_or_prepare(&bus, other, ask).await.unwrap(),
        Spent::Requested(_)
    ));
    let key = crate::engine::permission::GrantBreadth::device_session("source", &target)
        .unwrap()
        .device_scope_key()
        .unwrap();
    let row = live_permission(
        &pool,
        &thread_user(other),
        Action::GrantDeviceSession,
        Some(&key),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        crate::engine::permission::revoke(&bus, row.permission_id, Some(owner_device()))
            .await
            .unwrap(),
        crate::engine::permission::RevokeOutcome::Revoked
    );
    assert!(live_permission(
        &pool,
        &thread_user(other),
        Action::GrantDeviceSession,
        Some(&key)
    )
    .await
    .unwrap()
    .is_none());
    grant(
        &bus,
        caller,
        device_session_ask(&target, "Again.", "source").unwrap(),
        menu::ALWAYS_ALLOW_LABEL,
    )
    .await;
    sqlx::query("INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) SELECT $1, $2, now(), MAX(sequence) FROM events")
        .bind(Uuid::new_v4()).bind("fixture").execute(&pool).await.unwrap();
    assert!(live_permission(
        &pool,
        &thread_user(other),
        Action::GrantDeviceSession,
        Some(&key)
    )
    .await
    .unwrap()
    .is_none());
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn device_session_options_explain_future_targets_and_only_offer_stamped_scopes() {
    let target = device_session_target("take-one", "page", 120).unwrap();
    let thread = Uuid::new_v4();
    let once = workspace_ask(Action::GrantDeviceSession, &target, "Fixture.")
        .unwrap()
        .card(thread);
    assert_eq!(once.options.len(), 2);
    let card = device_session_ask(&target, "Fixture.", "source")
        .unwrap()
        .card(thread);
    assert!(!card.question.contains("once?"));
    assert_eq!(card.options.len(), 4);
    for option in &card.options[1..3] {
        for text in [
            "page",
            "120 seconds",
            "current and future",
            "machine-made",
            "source",
        ] {
            assert!(option.description.contains(text), "{}", option.description);
        }
        assert!(matches!(
            &option.choice,
            crate::engine::permission::PermissionChoice::Grant {
                breadth: crate::engine::permission::GrantBreadth::DeviceSession { .. },
                ..
            }
        ));
    }
    assert!(!card.options[2].choice.batch_may_pick());
}

#[tokio::test]
async fn device_session_thread_scope_stays_with_its_holder() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let caller = agent_thread(&bus).await;
    let other = agent_thread(&bus).await;
    let first = device_session_target("take-one", "page", 120).unwrap();
    grant(
        &bus,
        caller,
        device_session_ask(&first, "Fixture.", "source").unwrap(),
        ALLOW_FOR_THIS_THREAD_LABEL,
    )
    .await;
    let next = device_session_target("take-two", "page", 120).unwrap();
    for (thread, allowed) in [(caller, true), (other, false)] {
        let ask = device_session_ask(&next, "Next fixture.", "source").unwrap();
        assert_eq!(
            matches!(
                spend_or_prepare(&bus, thread, ask).await.unwrap(),
                Spent::DeviceSessionScope
            ),
            allowed
        );
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn trigger_grant_requests_refuse_extra_fields() {
    for field in ["definition_digest", "grant_pattern", "folder_metadata"] {
        let mut body = serde_json::json!({
            "action": "grant-trigger-programs",
            "target_trigger_id": "daily",
            "reason": "Review the earlier run.",
        });
        body[field] = serde_json::json!(["Bash(fake:*)"]);
        assert!(serde_json::from_value::<PreparePermissionRequestBody>(body).is_err());
    }
}

#[tokio::test]
async fn trigger_grant_named_folders_reach_the_card_verbatim() {
    use crate::engine::trigger_writes::TriggerWrite;
    use crate::test_support::boot_mock_engine;
    use serde_json::json;

    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let bus = &engine.event_bus;
    engine
        .emit_trigger_write(
            TriggerWrite::Created,
            "daily",
            json!({
                "trigger_id": "daily", "name": "Daily", "schedule": ["0 0 2 1 1 *"],
                "timezone": "UTC", "run": {"type": "intent", "intent": "Report"},
            }),
            None,
        )
        .await
        .unwrap();
    let caller = agent_thread(bus).await;
    let state = permission_test_state(engine.clone(), workspace.path().to_owned()).await;
    let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let reports = outside.path().join("Reports `2026`");
    let drafts = outside.path().join("Draft reports");
    std::fs::create_dir(&reports).unwrap();
    std::fs::create_dir(&drafts).unwrap();
    let ask = |folders: serde_json::Value| {
        prepare_permission_request(
            State(state.clone()),
            agent_headers(Some(caller)),
            Json(
                serde_json::from_value(json!({
                    "action": "grant-trigger-folders", "target_trigger_id": "daily",
                    "folders": folders, "reason": "Save the reports.",
                }))
                .unwrap(),
            ),
        )
    };
    for path in [
        "reports".into(),
        format!(
            "{}/../{}",
            outside.path().display(),
            outside.path().file_name().unwrap().to_string_lossy()
        ),
        "/".into(),
        std::env::var("HOME").unwrap(),
    ] {
        let Err(error) = ask(json!([&path])).await else {
            panic!("accepted {path:?}")
        };
        assert_eq!(error.status, StatusCode::BAD_REQUEST, "{path:?}");
    }
    let Json(result) = ask(json!([reports, drafts])).await.unwrap();
    let request_id = result["request_id"].as_str().unwrap();
    let PreparedAsk::Request { questions, .. } =
        prepared_ask(&pool, caller, "ask", &json!([{ "question": request_id }]))
            .await
            .unwrap()
    else {
        panic!("expected a prepared grant request")
    };
    let question = questions[0]["question"].as_str().unwrap();
    assert!(question.contains(reports.to_str().unwrap()), "{question}");
    assert!(question.contains(drafts.to_str().unwrap()), "{question}");
    drop(state);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_trigger_update_in_home_posts_its_grant_card_on_homes_channel() {
    use crate::engine::home_thread::ensure_home_thread;
    use crate::engine::trigger_writes::TriggerWrite;
    use crate::test_support::boot_mock_engine;
    use serde_json::json;

    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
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
    let home = ensure_home_thread(bus, &pool).await.unwrap();
    let state = permission_test_state(engine.clone(), workspace.path().to_owned()).await;
    let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let clips = outside.path().canonicalize().unwrap();
    let Json(edited) = super::super::triggers::update_trigger(
        State(state.clone()),
        axum::extract::Query(serde_json::from_value(json!({"id": "clips"})).unwrap()),
        agent_headers(Some(home)),
        Json(serde_json::from_value(json!({ "folder_grants": [&clips] })).unwrap()),
    )
    .await
    .unwrap();
    assert!(edited.success, "{:?}", edited.error);
    let (thread, channel, question): (Uuid, Option<String>, String) = sqlx::query_as(
        "SELECT thread_id, payload->>'channel', payload->>'question' FROM events
          WHERE event_type IN ('UserQuestionAsked', 'UserQuestionQueued')",
    )
    .fetch_one(&pool)
    .await
    .expect("the update raised a grant card");
    assert_eq!(thread, home);
    let home_source: String =
        sqlx::query_scalar("SELECT source FROM thread_summaries WHERE thread_id = $1")
            .bind(home)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(channel.as_deref(), Some(home_source.as_str()));
    assert!(question.contains(clips.to_str().unwrap()), "{question}");
    assert!(engine.trigger_configs.read().unwrap()["clips"]
        .folder_grants
        .is_empty());
    drop(state);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_card_that_cannot_be_classified_is_refused_not_read_as_ordinary() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;
    pool.close().await;
    let allow = crate::engine::thread_events::AnswerKind::Selected {
        option_id: "allow".to_string(),
    };
    let refusal = answering_actor(
        &pool,
        &bus,
        &agent_headers(Some(thread)),
        thread,
        "any-card",
        &allow,
    )
    .await
    .unwrap_err();
    assert_eq!(refusal.status, StatusCode::INTERNAL_SERVER_ERROR);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn enforcing_owner_approval_gates_all_four_permission_card_kinds_and_keeps_ordinary_questions_open(
) {
    use crate::api::gateway_stamp::test_support::{
        stamped_device_headers, stamped_owner_approval_headers,
    };
    use crate::engine::thread_events::AnswerKind;
    use lucidos_engine::api_shared::actor::{
        answering_actor_with_mode, require_owner_approval_with_mode, OwnerApprovalMode,
    };
    use lucidos_gateway_stamp::owner_approval::{
        OwnerApprovalBinding, OwnerApprovalCardKind, REASON_APPROVAL_ATTESTATION_REQUIRED,
        REASON_APPROVAL_SIGNATURE_INVALID,
    };

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = agent_thread(&bus).await;
    let request_id = prepare(&bus, thread, create("tour-film-a")).await.unwrap();
    let card = ask_prepared(&bus, thread, &request_id).await.tool_use_id;
    let thread_str = thread.to_string();

    for kind in [
        OwnerApprovalCardKind::AnswerQuestion,
        OwnerApprovalCardKind::CommandPermission,
        OwnerApprovalCardKind::McpPermission,
        OwnerApprovalCardKind::CodingAgentPermission,
    ] {
        let binding = OwnerApprovalBinding {
            card_kind: kind,
            thread_id: &thread_str,
            card_or_request_id: "req-42",
            decision: "allow",
            persist_scope: "narrow",
            always_deny: false,
        };

        let cookie_only = stamped_device_headers("owner-phone");
        let missing = require_owner_approval_with_mode(
            &cookie_only,
            &pool,
            &bus,
            &binding,
            "answer a permission card",
            OwnerApprovalMode::Enforcing,
        )
        .await
        .unwrap_err();
        assert_eq!(missing.status, StatusCode::FORBIDDEN);
        assert_eq!(missing.reason, Some(REASON_APPROVAL_ATTESTATION_REQUIRED));

        let valid = stamped_owner_approval_headers("owner-phone", "ak_session_1", &binding);
        let admitted = require_owner_approval_with_mode(
            &valid,
            &pool,
            &bus,
            &binding,
            "answer a permission card",
            OwnerApprovalMode::Enforcing,
        )
        .await
        .unwrap();
        assert!(matches!(admitted, MessageOrigin::Device { .. }));

        let mut mutated = binding.clone();
        mutated.persist_scope = "broad";
        let forged = require_owner_approval_with_mode(
            &valid,
            &pool,
            &bus,
            &mutated,
            "answer a permission card",
            OwnerApprovalMode::Enforcing,
        )
        .await
        .unwrap_err();
        assert_eq!(forged.status, StatusCode::FORBIDDEN);
        assert_eq!(forged.reason, Some(REASON_APPROVAL_SIGNATURE_INVALID));

        let forged_in_dual_support = require_owner_approval_with_mode(
            &valid,
            &pool,
            &bus,
            &mutated,
            "answer a permission card",
            OwnerApprovalMode::DualSupport,
        )
        .await
        .unwrap_err();
        assert_eq!(forged_in_dual_support.status, StatusCode::FORBIDDEN);
        assert_eq!(
            forged_in_dual_support.reason,
            Some(REASON_APPROVAL_SIGNATURE_INVALID)
        );
    }

    let allow = AnswerKind::Selected {
        option_id: "allow".to_string(),
    };
    let cookie_only = stamped_device_headers("owner-phone");

    let refused_engine_card = answering_actor_with_mode(
        &pool,
        &bus,
        &cookie_only,
        thread,
        &card,
        &allow,
        OwnerApprovalMode::Enforcing,
    )
    .await
    .unwrap_err();
    assert_eq!(refused_engine_card.status, StatusCode::FORBIDDEN);
    assert_eq!(
        refused_engine_card.reason,
        Some(REASON_APPROVAL_ATTESTATION_REQUIRED)
    );

    let decision = allow.canonical_approval_decision();
    let card_binding = OwnerApprovalBinding {
        card_kind: OwnerApprovalCardKind::AnswerQuestion,
        thread_id: &thread_str,
        card_or_request_id: &card,
        decision: &decision,
        persist_scope: "",
        always_deny: false,
    };
    let signed_card_headers =
        stamped_owner_approval_headers("owner-phone", "ak_session_1", &card_binding);
    let admitted_engine_card = answering_actor_with_mode(
        &pool,
        &bus,
        &signed_card_headers,
        thread,
        &card,
        &allow,
        OwnerApprovalMode::Enforcing,
    )
    .await
    .unwrap();
    assert!(matches!(
        admitted_engine_card,
        Some(MessageOrigin::Device { .. })
    ));

    let ordinary = answering_actor_with_mode(
        &pool,
        &bus,
        &cookie_only,
        thread,
        "ordinary-question-card",
        &allow,
        OwnerApprovalMode::Enforcing,
    )
    .await
    .unwrap();
    assert!(matches!(ordinary, Some(MessageOrigin::Device { .. })));

    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn caller_text_in_a_gateway_request_cannot_close_the_cards_code_fence() {
    let request = r#"{"body":"``` injected"}"#;
    let ask = gateway_control_ask(request, "Turn sharing on.", "why").unwrap();
    assert_eq!(ask.breadth, request);
    assert!(ask.question.contains("\\u0060"), "{}", ask.question);
    assert!(!ask.question.contains("``` injected"), "{}", ask.question);
}

mod guard_tests {
    fn production_files_calling(name: &str) -> Vec<String> {
        let call = format!("{name}(");
        crate::test_support::source_scan::production_sources()
            .into_iter()
            .filter(|(path, body)| path != "api/permission_requests.rs" && body.contains(&call))
            .map(|(path, _)| path)
            .collect()
    }

    #[test]
    fn only_the_gateway_route_builds_a_gateway_control_ask() {
        assert_eq!(
            production_files_calling("gateway_control_ask"),
            ["api/gateway_requests.rs"]
        );
    }

    #[test]
    fn only_the_host_log_broker_builds_a_host_log_ask() {
        assert_eq!(
            production_files_calling("host_log_ask"),
            ["api/host_log_transfer.rs"]
        );
    }
}

async fn ask_for_docker(
    state: &crate::api::AppState,
    caller: Uuid,
) -> Result<serde_json::Value, ApiError> {
    let body = serde_json::json!({ "action": "use-docker", "reason": "Run the test database." });
    prepare_permission_request(
        State(state.clone()),
        agent_headers(Some(caller)),
        Json(serde_json::from_value(body).unwrap()),
    )
    .await
    .map(|Json(answer)| answer)
}

#[tokio::test]
async fn a_docker_permission_covers_what_the_owner_picked_until_it_ends() {
    use crate::runtime::docker_relay::is_allowed;
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
    let state = permission_test_state(engine.clone(), workspace.path().into()).await;
    let bus = &engine.event_bus;
    let (thread, other) = (agent_thread(bus).await, agent_thread(bus).await);
    let allowed = || async {
        let mut all = Vec::new();
        for user in [Some(thread), Some(other), None] {
            all.push(is_allowed(&pool, user).await.unwrap());
        }
        all
    };
    let pick = |label: &'static str| {
        let state = &state;
        async move {
            let answer = ask_for_docker(state, thread).await.unwrap();
            let card = ask_prepared(bus, thread, answer["request_id"].as_str().unwrap()).await;
            let picked = card.pick(label);
            answer_and_tap(bus, thread, &card, picked).await
        }
    };
    assert_eq!(allowed().await, [false, false, false]);
    assert!(!matches!(
        pick(DONT_ALLOW_LABEL).await,
        Resolution::Granted(_)
    ));
    assert_eq!(allowed().await, [false, false, false]);

    pick(ALLOW_ONCE_LABEL).await;
    assert_eq!(allowed().await, [true, false, false]);
    assert!(
        is_allowed(&pool, Some(thread)).await.unwrap(),
        "it spends nothing"
    );
    open_turn(bus, thread, owner_device()).await;
    assert_eq!(allowed().await, [false, false, false]);

    pick(ALLOW_FOR_THIS_THREAD_LABEL).await;
    open_turn(bus, thread, owner_device()).await;
    assert_eq!(allowed().await, [true, false, false]);

    let Resolution::Granted(always) = pick(ALWAYS_ALLOW_LABEL).await else {
        panic!("a thread with a shorter permission may ask for Always");
    };
    assert_eq!(allowed().await, [true, true, true]);
    for asking in [other, thread] {
        let again = ask_for_docker(&state, asking).await.unwrap_err();
        assert_eq!(again.status, StatusCode::CONFLICT);
    }
    crate::engine::permission::revoke(bus, always, Some(owner_device()))
        .await
        .unwrap();
    assert_eq!(allowed().await, [true, false, false]);

    pool.close().await;
    teardown_test_db(&db).await;
}
