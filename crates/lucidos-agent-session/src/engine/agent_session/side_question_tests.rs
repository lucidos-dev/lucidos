use super::*;
use crate::test_support::{setup_test_db, teardown_test_db};

fn row(source: &str, coding_agent: Option<&str>) -> Option<ThreadRow> {
    Some((
        source.to_string(),
        coding_agent.map(str::to_string),
        "active".to_string(),
    ))
}

#[test]
fn all_agents_take_side_questions() {
    let registry = crate::runtime::AgentRegistry::test_builtin();
    let cc = crate::core::coding_agent::AgentId::new("claude-code").unwrap();
    let codex = crate::core::coding_agent::AgentId::new("codex").unwrap();
    assert_eq!(
        agent_for(row("claude_code", Some("claude-code")), &registry),
        Ok(SideQuestionAgent::CodingAgent(cc.clone()))
    );
    assert_eq!(
        agent_for(row("claude_code", None), &registry),
        Ok(SideQuestionAgent::CodingAgent(cc))
    );
    assert_eq!(
        agent_for(row("claude_code", Some("codex")), &registry),
        Ok(SideQuestionAgent::CodingAgent(codex))
    );
    assert_eq!(
        agent_for(row("chat", None), &registry),
        Ok(SideQuestionAgent::Lucidos)
    );
    assert_eq!(agent_for(None, &registry), Err(NO_SUCH_THREAD));
    let draft = Some(("chat".to_string(), None, "composing".to_string()));
    assert_eq!(agent_for(draft, &registry), Err(NO_SUCH_THREAD));
}

#[test]
fn an_unknown_image_is_refused_by_name() {
    let workspace = tempfile::tempdir().unwrap();
    let hash = "d".repeat(64);
    match check_images(workspace.path(), std::slice::from_ref(&hash)) {
        Err(SideQuestionFailure::UnknownImage(message)) => assert!(message.contains(&hash)),
        other => panic!("expected an unknown-image refusal, got {other:?}"),
    }
    assert_eq!(check_images(workspace.path(), &[]), Ok(()));
}

async fn seed_thread(pool: &sqlx::PgPool, thread_id: Uuid, source: &str, coding_agent: &str) {
    sqlx::query(
        "INSERT INTO thread_summaries \
         (thread_id, title, source, coding_agent, message_count, last_activity, has_response, is_saved) \
         VALUES ($1, 't', $2, $3, 1, NOW(), FALSE, FALSE)",
    )
    .bind(thread_id)
    .bind(source)
    .bind(coding_agent)
    .execute(pool)
    .await
    .expect("seed thread");
}

async fn event_count(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_codex_thread_is_accepted_without_recording_during_admission() {
    let (pool, db_name) = setup_test_db().await;
    let codex = Uuid::new_v4();
    let claude = Uuid::new_v4();
    seed_thread(&pool, codex, "claude_code", "codex").await;
    seed_thread(&pool, claude, "claude_code", "claude-code").await;
    let before = event_count(&pool).await;

    let registry = crate::runtime::AgentRegistry::test_builtin();
    assert_eq!(
        check_thread(&pool, codex, &registry).await,
        Ok(SideQuestionAgent::CodingAgent(
            crate::core::coding_agent::AgentId::new("codex").unwrap()
        ))
    );
    assert_eq!(
        check_thread(&pool, claude, &registry).await,
        Ok(SideQuestionAgent::CodingAgent(
            crate::core::coding_agent::AgentId::new("claude-code").unwrap()
        ))
    );
    assert_eq!(
        check_thread(&pool, Uuid::new_v4(), &registry).await,
        Err(SideQuestionFailure::Refused(NO_SUCH_THREAD))
    );
    assert_eq!(event_count(&pool).await, before);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn recorded_types(pool: &sqlx::PgPool, thread_id: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT event_type FROM events WHERE thread_id = $1 \
         AND event_type LIKE 'SideQuestion%' ORDER BY sequence",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_recorded_ask_is_known_by_its_id_on_its_thread() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let side_question_id = Uuid::new_v4();
    assert_eq!(
        was_asked(&pool, thread_id, side_question_id).await,
        Ok(false)
    );

    let asked = ThreadEvent::SideQuestionAsked {
        side_question_id,
        question: "what does it return?".into(),
        image_hashes: vec![],
    };
    record(&bus, thread_id, asked, EventMeta::NONE)
        .await
        .unwrap();

    assert_eq!(
        was_asked(&pool, thread_id, side_question_id).await,
        Ok(true)
    );
    assert_eq!(
        was_asked(&pool, Uuid::new_v4(), side_question_id).await,
        Ok(false)
    );
    assert_eq!(
        recorded_types(&pool, thread_id).await,
        ["SideQuestionAsked"]
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn an_ask_settles_as_its_answer_or_its_failure() {
    let id = Uuid::new_v4();
    let json = |event: ThreadEvent| serde_json::to_value(event).unwrap();
    assert_eq!(
        json(settled_event(id, &Ok("A string.".into()))),
        json(ThreadEvent::SideQuestionAnswered {
            side_question_id: id,
            answer: "A string.".into()
        })
    );
    assert_eq!(
        json(settled_event(
            id,
            &Err(SideQuestionFailure::Failed("busy".into()))
        )),
        json(ThreadEvent::SideQuestionFailed {
            side_question_id: id,
            error: "busy".into()
        })
    );
    assert_eq!(
        json(settled_event(
            id,
            &Err(SideQuestionFailure::Refused(NO_SESSION_YET))
        )),
        json(ThreadEvent::SideQuestionFailed {
            side_question_id: id,
            error: NO_SESSION_YET.into()
        })
    );
}

#[tokio::test]
async fn recovery_fails_only_the_asks_nothing_settled() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let (open, answered) = (Uuid::new_v4(), Uuid::new_v4());
    for side_question_id in [open, answered] {
        let asked = ThreadEvent::SideQuestionAsked {
            side_question_id,
            question: "q".into(),
            image_hashes: vec![],
        };
        record(&bus, thread_id, asked, EventMeta::NONE)
            .await
            .unwrap();
    }
    let answer = ThreadEvent::SideQuestionAnswered {
        side_question_id: answered,
        answer: "a".into(),
    };
    record(&bus, thread_id, answer, EventMeta::NONE)
        .await
        .unwrap();

    assert_eq!(fail_unsettled_side_questions(&pool, &bus).await.unwrap(), 1);
    assert_eq!(fail_unsettled_side_questions(&pool, &bus).await.unwrap(), 0);

    let failed_id: String = sqlx::query_scalar(
        "SELECT payload->>'side_question_id' FROM events \
         WHERE thread_id = $1 AND event_type = 'SideQuestionFailed'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(failed_id, open.to_string());

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn record_event(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) {
    record(bus, thread_id, event, EventMeta::NONE)
        .await
        .unwrap();
}

fn asked(side_question_id: Uuid) -> ThreadEvent {
    ThreadEvent::SideQuestionAsked {
        side_question_id,
        question: "q".into(),
        image_hashes: vec![],
    }
}

fn failed(side_question_id: Uuid) -> ThreadEvent {
    ThreadEvent::SideQuestionFailed {
        side_question_id,
        error: "busy".into(),
    }
}

#[tokio::test]
async fn an_id_may_be_asked_again_only_after_every_ask_failed() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    assert_eq!(may_ask(&pool, thread_id, id).await, Ok(true));

    record_event(&bus, thread_id, asked(id)).await;
    assert_eq!(may_ask(&pool, thread_id, id).await, Ok(false));

    record_event(&bus, thread_id, failed(id)).await;
    assert_eq!(may_ask(&pool, thread_id, id).await, Ok(true));
    assert_eq!(may_ask(&pool, Uuid::new_v4(), id).await, Ok(true));

    record_event(&bus, thread_id, asked(id)).await;
    assert_eq!(may_ask(&pool, thread_id, id).await, Ok(false));

    record_event(&bus, thread_id, failed(id)).await;
    assert_eq!(may_ask(&pool, thread_id, id).await, Ok(true));

    record_event(&bus, thread_id, asked(id)).await;
    let answer = ThreadEvent::SideQuestionAnswered {
        side_question_id: id,
        answer: "a".into(),
    };
    record_event(&bus, thread_id, answer).await;
    assert_eq!(may_ask(&pool, thread_id, id).await, Ok(false));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn recovery_fails_a_retry_a_restart_interrupted() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    record_event(&bus, thread_id, asked(id)).await;
    record_event(&bus, thread_id, failed(id)).await;
    record_event(&bus, thread_id, asked(id)).await;

    assert_eq!(fail_unsettled_side_questions(&pool, &bus).await.unwrap(), 1);
    assert_eq!(fail_unsettled_side_questions(&pool, &bus).await.unwrap(), 0);
    assert_eq!(
        recorded_types(&pool, thread_id).await,
        [
            "SideQuestionAsked",
            "SideQuestionFailed",
            "SideQuestionAsked",
            "SideQuestionFailed"
        ]
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_ask_waiting_for_admission_rechecks_the_id_once_admitted() {
    if !crate::test_support::in_engine_child(
        "engine::agent_session::side_question::tests::an_ask_waiting_for_admission_rechecks_the_id_once_admitted",
    )
    .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let thread = Uuid::new_v4();
    let id = Uuid::new_v4();
    seed_thread(&pool, thread, "chat", "claude-code").await;

    let admission = ASK_ADMISSION.lock().await;
    let waiting = tokio::spawn({
        let engine = engine.clone();
        async move {
            engine
                .ask_side_question(thread, id, "q", &[], MessageOrigin::system())
                .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    record_event(&engine.event_bus, thread, asked(id)).await;
    drop(admission);

    assert_eq!(
        waiting.await.unwrap(),
        Err(SideQuestionFailure::AlreadyAsked)
    );
    assert_eq!(recorded_types(&pool, thread).await, ["SideQuestionAsked"]);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn finishing_a_routed_side_question_never_duplicates_its_captures() {
    use crate::runtime::agent_runtime::SessionCopyCost;

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = Uuid::new_v4();
    let result = finish_driver_side_question(
        &bus,
        thread,
        "unused-aggregate-model",
        "question",
        &crate::core::coding_agent::CodingAgent::Pi.agent_id(),
        SessionCopyReply {
            answer: Err("test failure".into()),
            model: None,
            cost: SessionCopyCost::CapturedByRoute,
        },
    )
    .await;
    assert_eq!(
        result,
        Err(SideQuestionFailure::Failed("test failure".into()))
    );

    let captures: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'ContextCaptured'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(captures, 0);

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_coding_agent_side_answer_carries_no_turn_markers() {
    use crate::runtime::agent_runtime::SessionCopyCost;

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let answer = finish_driver_side_question(
        &bus,
        Uuid::new_v4(),
        "unused-aggregate-model",
        "question",
        &crate::core::coding_agent::CodingAgent::Pi.agent_id(),
        SessionCopyReply {
            answer: Ok("Here's why.\n\n<!-- commit: fix: example -->\n<!-- read:yes -->".into()),
            model: None,
            cost: SessionCopyCost::CapturedByRoute,
        },
    )
    .await;
    assert_eq!(answer, Ok("Here's why.".into()));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn a_pi_thread_asks_pi_and_an_unknown_backend_is_refused() {
    let registry = crate::runtime::AgentRegistry::test_builtin();
    assert_eq!(
        agent_for(row("claude_code", Some("pi")), &registry),
        Ok(SideQuestionAgent::CodingAgent(
            crate::core::coding_agent::AgentId::new("pi").unwrap()
        ))
    );
    assert!(agent_for(row("claude_code", Some("pi-next")), &registry).is_err());

    // A driver whose capabilities omit supports_side_questions is refused.
    let no_side_q = crate::runtime::AgentRegistry::new(
        vec![std::sync::Arc::new(
            crate::runtime::agent_driver::StubAgentDriver::new("stub-no-sq"),
        )],
        crate::core::coding_agent::AgentId::new("stub-no-sq").unwrap(),
    )
    .unwrap();
    assert_eq!(
        agent_for(row("claude_code", Some("stub-no-sq")), &no_side_q),
        Err(NO_SUCH_THREAD)
    );
}
