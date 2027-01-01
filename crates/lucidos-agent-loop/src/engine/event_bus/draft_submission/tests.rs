use super::*;
use crate::test_support::{setup_test_db, teardown_test_db};
use serde_json::json;

#[tokio::test]
async fn submission_service_resolves_chat_and_both_app_backends_and_replays_consumed_drafts() {
    use crate::engine::draft_submission::DraftSubmissionService;
    use crate::llm::model_registry::{empty, ModelRouting, ProviderKind};
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    bus.set_coding_selection_validator(std::sync::Arc::new(
        lucidos_engine::test_support::test_coding_agent_registry(),
    ));
    let workspace = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workspace.path().join("data/apps/example")).unwrap();
    let registry = empty();
    registry.write().unwrap().insert(
        "test-model".into(),
        ModelRouting::single(ProviderKind::OpenAi, "gpt-5"),
    );
    let service = DraftSubmissionService {
        bus: &bus,
        pool: &pool,
        trigger_configs: &Default::default(),
        workspace: workspace.path(),
        defaults: crate::core::ModelDefaults {
            registry: &registry,
            fallback_model: "test-model",
        },
        configured: &[ProviderKind::OpenAi],
    };
    for backend in [None, Some("codex"), Some("claude-code")] {
        let mut prepared = fixture(&pool).await;
        let mode = if backend.is_some() {
            "claude_code"
        } else {
            "lucidos"
        };
        let selection = backend
            .map(|backend| json!({"scope":{"kind":"app","appId":"example"},"codingAgent":backend}))
            .unwrap_or(json!({}));
        sqlx::query("UPDATE thread_summaries SET state='composing',compose_mode=$2,compose_selection=$3 WHERE thread_id=$1")
            .bind(prepared.request.thread_id).bind(mode).bind(selection).execute(&pool).await.unwrap();
        refresh_snapshot(&pool, &mut prepared).await;
        let receipt = service
            .submit(
                prepared.request.clone(),
                prepared.actor.clone(),
                prepared.authority.clone(),
            )
            .await
            .unwrap();
        let queued: serde_json::Value =
            sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
                .bind(receipt.queue_entry_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(queued["thread_id"], json!(prepared.request.thread_id));
        assert_eq!(queued["message"], "saved text");
        assert_eq!(queued["mode"], "human");
        assert_eq!(queued["use_coding_agent"], backend.is_some());
        assert_eq!(queued["cc_model"], serde_json::Value::Null);
        if let Some(backend) = backend {
            assert_eq!(queued["app_id"], "example");
            assert_eq!(queued["coding_agent"], backend);
        } else {
            assert_eq!(queued["model"], "test-model");
            assert_eq!(queued["provider"], "openai");
        }
        assert_eq!(
            service
                .submit(prepared.request, prepared.actor, prepared.authority)
                .await
                .unwrap(),
            receipt
        );
    }
    assert_eq!(counts(&pool).await, (3, 3, 3));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn submission_service_refuses_ambiguous_channel_and_missing_destinations_without_mutation() {
    use crate::engine::draft_submission::DraftSubmissionService;
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    let workspace = tempfile::tempdir().unwrap();
    let registry = crate::llm::model_registry::empty();
    let service = DraftSubmissionService {
        bus: &bus,
        pool: &pool,
        trigger_configs: &Default::default(),
        workspace: workspace.path(),
        defaults: crate::core::ModelDefaults {
            registry: &registry,
            fallback_model: "missing-model",
        },
        configured: &[],
    };
    for (mode, selection) in [
        (None, json!({})),
        (Some("claude_code"), json!({})),
        (
            Some("claude_code"),
            json!({"scope":{"kind":"external","repoId":Uuid::new_v4()}}),
        ),
        (
            Some("claude_code"),
            json!({"scope":{"kind":"app","appId":"missing"}}),
        ),
        (
            Some("claude_code"),
            json!({"scope":{"kind":"app","appId":"../outside"}}),
        ),
        (Some("lucidos"), json!({})),
    ] {
        let mut prepared = fixture(&pool).await;
        sqlx::query("UPDATE thread_summaries SET state='composing',compose_mode=$2,compose_selection=$3 WHERE thread_id=$1")
            .bind(prepared.request.thread_id).bind(mode).bind(selection).execute(&pool).await.unwrap();
        refresh_snapshot(&pool, &mut prepared).await;
        let request = prepared.request.clone();
        assert!(service
            .submit(request.clone(), prepared.actor, prepared.authority)
            .await
            .is_err());
        let raw: SavedDraftRow = sqlx::query_as(&format!(
            "SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1"
        ))
        .bind(request.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            SavedDraftSnapshot::try_from(raw).unwrap(),
            prepared.snapshot
        );
        assert_eq!(counts(&pool).await, (0, 0, 0));
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn submission_service_resolves_registered_destinations_and_strict_backend_defaults() {
    use crate::core::preference_catalog as prefs;
    use crate::core::repositories::RepositoryStore;
    use crate::engine::draft_submission::DraftSubmissionService;
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    bus.set_coding_selection_validator(std::sync::Arc::new(
        lucidos_engine::test_support::test_coding_agent_registry(),
    ));
    let workspace = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workspace.path().join("data/apps/example")).unwrap();
    let source_repo = RepositoryStore::register(
        &pool,
        &bus,
        crate::engine::LucidosEngine::DEFAULT_REPO_NAME,
        source.path().to_str().unwrap(),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let repo = RepositoryStore::register(
        &pool,
        &bus,
        "example-repo",
        external.path().to_str().unwrap(),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let registry = crate::llm::model_registry::empty();
    let service = DraftSubmissionService {
        bus: &bus,
        pool: &pool,
        trigger_configs: &Default::default(),
        workspace: workspace.path(),
        defaults: crate::core::ModelDefaults {
            registry: &registry,
            fallback_model: "unused",
        },
        configured: &[],
    };
    for (scope, stored, active, expected) in [
        (json!({"kind":"lucidos"}), "codex", false, "codex"),
        (json!({"kind":"lucidos"}), "pi", false, "pi"),
        (
            json!({"kind":"external","repoId":repo.id}),
            "claude-code",
            false,
            "claude-code",
        ),
        (
            json!({"kind":"app","appId":"example"}),
            "codex",
            true,
            "claude-code",
        ),
        (
            json!({"kind":"app","appId":"example"}),
            "unknown",
            false,
            "",
        ),
    ] {
        crate::test_support::seed_preference(&pool, prefs::CODING_AGENT_DEFAULT.key(), stored)
            .await
            .unwrap();
        let mut prepared = fixture(&pool).await;
        sqlx::query("UPDATE thread_summaries SET state=$2,source='claude_code',compose_mode='claude_code',compose_selection=$3,coding_agent_kind=$4,coding_agent_folder=$5 WHERE thread_id=$1")
            .bind(prepared.request.thread_id).bind(if active {"active"} else {"composing"})
            .bind(json!({"scope":scope})).bind(active.then_some("app"))
            .bind(active.then(|| workspace.path().join("data/apps/example").to_string_lossy().into_owned()))
            .execute(&pool).await.unwrap();
        refresh_snapshot(&pool, &mut prepared).await;
        let result = service
            .submit(prepared.request.clone(), prepared.actor, prepared.authority)
            .await;
        if expected.is_empty() {
            assert_eq!(
                result.unwrap_err().to_string(),
                "draft_coding_backend_unsupported"
            );
            let text: String =
                sqlx::query_scalar("SELECT compose_text FROM thread_summaries WHERE thread_id=$1")
                    .bind(prepared.request.thread_id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(text, "saved text");
        } else {
            let receipt = result.unwrap();
            let queued: serde_json::Value =
                sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
                    .bind(receipt.queue_entry_id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(queued["coding_agent"], expected);
            assert!(queued["cc_model"].is_null());
            assert!(queued["reasoning_effort"].is_null());
            if scope["kind"] == "external" {
                assert_eq!(queued["repo_id"], repo.id.to_string());
            }
        }
    }
    for (kind, bound_repo, scope) in [
        (Some("lucidos"), source_repo.id, json!({"kind":"lucidos"})),
        (None, source_repo.id, json!({"kind":"lucidos"})),
        (None, repo.id, json!({"kind":"external","repoId":repo.id})),
    ] {
        let mut prepared = fixture(&pool).await;
        sqlx::query("UPDATE thread_summaries SET state='active',source='claude_code',compose_mode='claude_code',compose_selection=$2,coding_agent_kind=$3,cc_repo_id=$4 WHERE thread_id=$1")
            .bind(prepared.request.thread_id)
            .bind(json!({"scope":scope}))
            .bind(kind)
            .bind(bound_repo.to_string())
            .execute(&pool).await.unwrap();
        refresh_snapshot(&pool, &mut prepared).await;
        let receipt = service
            .submit(prepared.request, prepared.actor, prepared.authority)
            .await
            .unwrap();
        let queued: serde_json::Value =
            sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
                .bind(receipt.queue_entry_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        if bound_repo == source_repo.id {
            assert!(queued["repo_id"].is_null());
        } else {
            assert_eq!(queued["repo_id"], repo.id.to_string());
        }
    }
    drop(source);
    crate::test_support::seed_preference(&pool, prefs::CODING_AGENT_DEFAULT.key(), "codex")
        .await
        .unwrap();
    for scope in [
        json!({"kind":"app","appId":"example"}),
        json!({"kind":"external","repoId":repo.id}),
    ] {
        let mut prepared = fixture(&pool).await;
        sqlx::query("UPDATE thread_summaries SET state='composing',compose_mode='claude_code',compose_selection=$2 WHERE thread_id=$1")
            .bind(prepared.request.thread_id).bind(json!({"scope":scope})).execute(&pool).await.unwrap();
        refresh_snapshot(&pool, &mut prepared).await;
        service
            .submit(prepared.request, prepared.actor, prepared.authority)
            .await
            .unwrap();
    }
    let mut prepared = fixture(&pool).await;
    sqlx::query("UPDATE thread_summaries SET state='composing',compose_mode='claude_code',compose_selection='{}' WHERE thread_id=$1")
        .bind(prepared.request.thread_id).execute(&pool).await.unwrap();
    refresh_snapshot(&pool, &mut prepared).await;
    let error = service
        .submit(prepared.request.clone(), prepared.actor, prepared.authority)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "draft_lucidos_source_missing");
    let raw: SavedDraftRow = sqlx::query_as(&format!(
        "SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1"
    ))
    .bind(prepared.request.thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        SavedDraftSnapshot::try_from(raw).unwrap(),
        prepared.snapshot
    );
    assert_eq!(counts(&pool).await, (9, 9, 9));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn receipt_lookup_needs_no_current_draft_or_live_queue() {
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    let prepared = fixture(&pool).await;
    let request = prepared.request.clone();
    let actor = prepared.actor.clone();
    assert_eq!(
        bus.saved_draft_receipt(&request, &actor).await.unwrap(),
        None
    );
    let receipt = bus.accept_saved_draft(prepared).await.unwrap();
    bus.emit(BusEvent::System(SystemEvent::ThreadQueueCompleted {
        entry_id: receipt.queue_entry_id,
    }))
    .await
    .unwrap();
    let raw: SavedDraftRow = sqlx::query_as(&format!(
        "SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1"
    ))
    .bind(request.thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(SavedDraftSnapshot::try_from(raw).is_err());
    let restored = EventBus::new(pool.clone()).0;
    assert_eq!(
        restored
            .saved_draft_receipt(&request, &actor)
            .await
            .unwrap(),
        Some(receipt)
    );
    for change in ["thread", "revision", "epoch"] {
        let mut conflict = request.clone();
        match change {
            "thread" => conflict.thread_id = Uuid::new_v4(),
            "revision" => conflict.expected_revision += 1,
            _ => conflict.expected_epoch += 1,
        }
        assert_eq!(
            restored
                .saved_draft_receipt(&conflict, &actor)
                .await
                .unwrap_err()
                .to_string(),
            "draft_retry_key_conflict"
        );
    }
    let other_agent = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: Some(Uuid::new_v4()),
        emitting_trigger_id: None,
    };
    assert!(restored
        .saved_draft_receipt(&request, &other_agent)
        .await
        .is_err());
    let human = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Human,
        source_thread_id: actor.source_thread_id(),
        emitting_trigger_id: None,
    };
    assert!(restored
        .saved_draft_receipt(&request, &human)
        .await
        .is_err());
    assert_eq!(counts(&pool).await, (1, 0, 1));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn active_thread_channel_and_backend_cannot_change_at_acceptance() {
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    for (source, bound_backend, requested_backend) in [
        ("chat", None, "codex"),
        ("claude_code", Some("codex"), "claude-code"),
        ("claude_code", None, "codex"),
        ("claude_code", Some("unknown-backend"), "claude-code"),
    ] {
        let mut prepared = fixture(&pool).await;
        sqlx::query("UPDATE thread_summaries SET state='active',source=$2,coding_agent=$3 WHERE thread_id=$1")
            .bind(prepared.request.thread_id).bind(source).bind(bound_backend)
            .execute(&pool).await.unwrap();
        refresh_snapshot(&pool, &mut prepared).await;
        let target = prepared.request.thread_id;
        let mut queue = serde_json::to_value(&prepared.queue_request).unwrap();
        queue["use_coding_agent"] = json!(true);
        queue["coding_agent"] = json!(requested_backend);
        prepared.queue_request = serde_json::from_value(queue).unwrap();
        assert!(bus.accept_saved_draft(prepared).await.is_err());
        let text: String =
            sqlx::query_scalar("SELECT compose_text FROM thread_summaries WHERE thread_id=$1")
                .bind(target)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(text, "saved text");
        assert_eq!(counts(&pool).await, (0, 0, 0));
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn active_coding_threads_keep_current_and_legacy_backend_bindings() {
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    bus.set_coding_selection_validator(std::sync::Arc::new(
        lucidos_engine::test_support::test_coding_agent_registry(),
    ));
    for (bound, requested) in [
        (Some("codex"), "codex"),
        (Some("claude-code"), "claude-code"),
        (Some("pi"), "pi"),
        (None, "claude-code"),
    ] {
        let mut prepared = fixture(&pool).await;
        sqlx::query("UPDATE thread_summaries SET state='active',source='claude_code',coding_agent=$2 WHERE thread_id=$1")
            .bind(prepared.request.thread_id).bind(bound).execute(&pool).await.unwrap();
        refresh_snapshot(&pool, &mut prepared).await;
        let mut queue = serde_json::to_value(&prepared.queue_request).unwrap();
        queue["use_coding_agent"] = json!(true);
        queue["coding_agent"] = json!(requested);
        prepared.queue_request = serde_json::from_value(queue).unwrap();
        bus.accept_saved_draft(prepared).await.unwrap();
    }
    assert_eq!(counts(&pool).await, (4, 4, 4));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn acceptance_refuses_changed_saved_settings_without_consumption() {
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    for (mode, selection, change) in [
        (
            "lucidos",
            json!({"model":"saved-model"}),
            json!({"model":"different"}),
        ),
        (
            "lucidos",
            json!({"reasoningEffort":"high"}),
            json!({"reasoning_effort":"low"}),
        ),
        (
            "lucidos",
            json!({"provider":"saved-provider"}),
            json!({"provider":"different"}),
        ),
        (
            "claude_code",
            json!({"ccModel":"saved-model"}),
            json!({"cc_model":"different"}),
        ),
        (
            "claude_code",
            json!({"ccReasoningEffort":"high"}),
            json!({"reasoning_effort":"low"}),
        ),
        ("lucidos", json!({}), json!({"use_coding_agent":true})),
        ("claude_code", json!({}), json!({"use_coding_agent":false})),
        (
            "claude_code",
            json!({}),
            json!({"cc_model":"default","coding_agent":"codex"}),
        ),
        (
            "claude_code",
            json!({}),
            json!({"reasoning_effort":"high","coding_agent":"codex"}),
        ),
        (
            "claude_code",
            json!({"codingAgent":"codex"}),
            json!({"coding_agent":"claude-code"}),
        ),
        (
            "lucidos",
            json!({}),
            json!({"spawning_event_id":Uuid::new_v4()}),
        ),
        ("lucidos", json!({}), json!({"integrated":true})),
        (
            "lucidos",
            json!({}),
            json!({"app_context":{"app_id":"injected"}}),
        ),
        ("lucidos", json!({}), json!({"file_context":"injected.rs"})),
        (
            "lucidos",
            json!({}),
            json!({"url_context":{"url":"https://example.com","content":"injected"}}),
        ),
        (
            "lucidos",
            json!({}),
            json!({"conflict_change_id":Uuid::new_v4()}),
        ),
        (
            "lucidos",
            json!({}),
            json!({"spawning_trigger_id":"synthetic-trigger"}),
        ),
        ("lucidos", json!({}), json!({"event_id":Uuid::nil()})),
    ] {
        let mut prepared = fixture(&pool).await;
        let raw: SavedDraftRow = sqlx::query_as(&format!(
            "UPDATE thread_summaries SET compose_mode=$2,compose_selection=$3 WHERE thread_id=$1 RETURNING {SAVED_DRAFT_COLS}"
        )).bind(prepared.request.thread_id).bind(mode).bind(selection).fetch_one(&pool).await.unwrap();
        prepared.snapshot = SavedDraftSnapshot::try_from(raw).unwrap();
        prepared.request.expected_revision = prepared.snapshot.draft_revision();
        let mut queue = serde_json::to_value(&prepared.queue_request).unwrap();
        queue["use_coding_agent"] = json!(mode == "claude_code");
        for (key, value) in change.as_object().unwrap() {
            queue[key] = value.clone();
        }
        prepared.queue_request = serde_json::from_value(queue).unwrap();
        let target = prepared.request.thread_id;
        let before = prepared.snapshot.report().clone();
        let error = bus.accept_saved_draft(prepared).await.unwrap_err();
        assert_eq!(error.to_string(), "draft_queue_payload_mismatch");
        let after: SavedDraftRow = sqlx::query_as(&format!(
            "SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1"
        ))
        .bind(target)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            SavedDraftSnapshot::try_from(after).unwrap().report(),
            &before
        );
        assert_eq!(counts(&pool).await, (0, 0, 0));
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn acceptance_preserves_explicit_picks_and_allows_resolved_defaults() {
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    bus.set_coding_selection_validator(std::sync::Arc::new(
        lucidos_engine::test_support::test_coding_agent_registry(),
    ));
    for (mode, selection, settings) in [
        (
            "lucidos",
            json!({"model":"saved-model","reasoningEffort":"high","provider":"saved-provider"}),
            json!({"model":"saved-model","reasoning_effort":"high","provider":"saved-provider"}),
        ),
        (
            "claude_code",
            json!({"ccModel":"default","codingAgent":"codex"}),
            json!({"cc_model":"default","reasoning_effort":null,"coding_agent":"codex"}),
        ),
        (
            "lucidos",
            json!({"model":null,"reasoningEffort":null,"provider":null}),
            json!({"model":"resolved-model","reasoning_effort":"medium","provider":"resolved-provider"}),
        ),
        (
            "claude_code",
            json!({"ccModel":null,"ccReasoningEffort":null,"codingAgent":null}),
            json!({"cc_model":null,"reasoning_effort":null,"coding_agent":"codex"}),
        ),
    ] {
        let mut prepared = fixture(&pool).await;
        let raw: SavedDraftRow = sqlx::query_as(&format!(
            "UPDATE thread_summaries SET compose_mode=$2,compose_selection=$3 WHERE thread_id=$1 RETURNING {SAVED_DRAFT_COLS}"
        )).bind(prepared.request.thread_id).bind(mode).bind(selection).fetch_one(&pool).await.unwrap();
        prepared.snapshot = SavedDraftSnapshot::try_from(raw).unwrap();
        prepared.request.expected_revision = prepared.snapshot.draft_revision();
        sqlx::query("UPDATE thread_summaries SET state='composing' WHERE thread_id=$1")
            .bind(prepared.request.thread_id)
            .execute(&pool)
            .await
            .unwrap();
        refresh_snapshot(&pool, &mut prepared).await;
        let mut queue = serde_json::to_value(&prepared.queue_request).unwrap();
        queue["use_coding_agent"] = json!(mode == "claude_code");
        for (key, value) in settings.as_object().unwrap() {
            queue[key] = value.clone();
        }
        prepared.queue_request = serde_json::from_value(queue).unwrap();
        let receipt = bus.accept_saved_draft(prepared).await.unwrap();
        let accepted: serde_json::Value =
            sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
                .bind(receipt.queue_entry_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        for (key, value) in settings.as_object().unwrap() {
            assert_eq!(&accepted[key], value);
        }
    }
    assert_eq!(counts(&pool).await, (4, 4, 4));
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn refresh_snapshot(pool: &sqlx::PgPool, prepared: &mut PreparedDraftSubmission) {
    let raw: SavedDraftRow = sqlx::query_as(&format!(
        "SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1"
    ))
    .bind(prepared.request.thread_id)
    .fetch_one(pool)
    .await
    .unwrap();
    prepared.snapshot = SavedDraftSnapshot::try_from(raw).unwrap();
    prepared.request.expected_revision = prepared.snapshot.draft_revision();
    prepared.request.expected_epoch = prepared.snapshot.report().compose_epoch;
}

async fn fixture(pool: &sqlx::PgPool) -> PreparedDraftSubmission {
    let thread = Uuid::new_v4();
    let caller = Uuid::new_v4();
    let instruction_event_id = open_turn(
        pool,
        caller,
        MessageOrigin::Device {
            device_id: "test-owner".into(),
        },
    )
    .await;
    sqlx::query("INSERT INTO thread_summaries (thread_id,title,source,message_count,last_activity,has_response,compose_text) VALUES ($1,'Saved draft','chat',0,now(),false,'saved text')")
        .bind(thread).execute(pool).await.unwrap();
    let sql = format!("SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1");
    let raw: SavedDraftRow = sqlx::query_as(&sql)
        .bind(thread)
        .fetch_one(pool)
        .await
        .unwrap();
    let snapshot = SavedDraftSnapshot::try_from(raw).unwrap();
    let request = SubmitDraftRequest {
        thread_id: thread,
        expected_revision: snapshot.draft_revision(),
        expected_epoch: snapshot.report().compose_epoch,
        retry_key: Uuid::new_v4(),
    };
    let actor = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: Some(caller),
        emitting_trigger_id: None,
    };
    let queue_request = ThreadQueueRequest::AgentChat {
        hook_args: Default::default(),
        user_addressing: None,
        message: "saved text".into(),
        thread_id: thread,
        depth: 0,
        event_id: Some(Uuid::new_v4().to_string()),
        image_hashes: vec![],
        device_id: None,
        app_context: None,
        file_context: None,
        url_context: None,
        conflict_change_id: None,
        model: None,
        reasoning_effort: None,
        provider: None,
        use_coding_agent: Some(false),
        repo_id: None,
        cc_model: None,
        coding_agent: None,
        title: None,
        mode: ActorMode::Human,
        origin: None,
        parent_thread_id: None,
        spawning_event_id: None,
        wake_mode: None,
        app_id: None,
        integrated: false,
        review: None,
        spawning_trigger_id: None,
    };
    PreparedDraftSubmission {
        request,
        snapshot,
        queue_request,
        actor,
        authority: DraftSubmissionAuthority::StandingInstruction {
            instruction_event_id,
        },
    }
}

async fn open_turn(pool: &sqlx::PgPool, caller: Uuid, origin: MessageOrigin) -> Uuid {
    EventBus::new(pool.clone())
        .0
        .emit(BusEvent::Thread {
            thread_id: caller,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "instruction".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: origin.mode(),
                model: None,
                reasoning_effort: None,
                origin: Some(origin),
            },
            meta: EventMeta {
                channel: Some(crate::engine::thread_events::EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .unwrap()
        .event_id
}

fn copy(prepared: &PreparedDraftSubmission) -> PreparedDraftSubmission {
    PreparedDraftSubmission {
        request: prepared.request.clone(),
        snapshot: prepared.snapshot.clone(),
        queue_request: prepared.queue_request.clone(),
        actor: prepared.actor.clone(),
        authority: prepared.authority.clone(),
    }
}

async fn counts(pool: &sqlx::PgPool) -> (i64, i64, i64) {
    sqlx::query_as("SELECT (SELECT count(*) FROM draft_submissions), (SELECT count(*) FROM thread_queue), (SELECT count(*) FROM events WHERE event_type='DraftSubmissionAccepted')")
        .fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn saved_acceptance_retains_its_place_between_ordinary_inputs() {
    use crate::engine::InputAdmission;
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    let prepared = fixture(&pool).await;
    let target = prepared.request.thread_id;
    let retry = copy(&prepared);
    let InputAdmission::Admitted(before) = bus
        .input_order
        .admit(&pool, target, None, None)
        .await
        .unwrap()
    else {
        panic!("unpositioned input refused")
    };
    let receipt = bus.accept_saved_draft(prepared).await.unwrap();
    let InputAdmission::Admitted(mut after) = bus
        .input_order
        .admit(&pool, target, None, None)
        .await
        .unwrap()
    else {
        panic!("unpositioned input refused")
    };
    assert!(bus.accepted_input_has_predecessor(receipt.queue_entry_id));
    let mut saved = bus
        .take_accepted_input_turn(receipt.queue_entry_id)
        .expect("acceptance retains recording order");
    assert!(saved.has_input_ahead());
    assert!(after.has_input_ahead());
    drop(before);
    saved.wait_for_predecessor().await;
    assert!(after.has_input_ahead(), "saved input still owns its place");
    assert_eq!(bus.accept_saved_draft(retry).await.unwrap(), receipt);
    assert!(
        bus.take_accepted_input_turn(receipt.queue_entry_id)
            .is_none(),
        "replay must not create a second turn"
    );
    drop(saved);
    assert!(
        after.has_input_ahead(),
        "unrecorded failure must retain the barrier"
    );
    let raw: serde_json::Value = sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
        .bind(receipt.queue_entry_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id: target,
        event: ThreadEvent::MessageReceived {
            text: raw["message"].as_str().unwrap().into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: None,
            spawning_event_id: None,
            mode: ActorMode::Human,
            model: None,
            reasoning_effort: None,
            provider: None,
            origin: Some(serde_json::from_value(raw["origin"].clone()).unwrap()),
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: None,
        },
        meta: EventMeta {
            event_id: Some(Uuid::parse_str(raw["event_id"].as_str().unwrap()).unwrap()),
            channel: Some(crate::engine::thread_events::EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
    after.wait_for_predecessor().await;
    assert!(!after.has_input_ahead());
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn acceptance_commits_receipt_queue_payload_audit_and_consumption_together() {
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    let prepared = fixture(&pool).await;
    let target = prepared.request.thread_id;
    let old_epoch = prepared.request.expected_epoch;
    let receipt = bus.accept_saved_draft(prepared).await.unwrap();
    assert_eq!(counts(&pool).await, (1, 1, 1));
    let identity: (String, String, Option<Uuid>) =
        sqlx::query_as("SELECT aggregate,aggregate_id,thread_id FROM events WHERE id=$1")
            .bind(receipt.event_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        identity,
        ("thread".into(), target.to_string(), Some(target))
    );
    let compose: (String, i64) = sqlx::query_as(
        "SELECT compose_text,compose_epoch FROM thread_summaries WHERE thread_id=$1",
    )
    .bind(target)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(compose, (String::new(), old_epoch + 1));
    let payload: serde_json::Value = sqlx::query_scalar("SELECT payload FROM events WHERE id=$1")
        .bind(receipt.event_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(payload["data"]["snapshot"]["text"], "saved text");
    assert_eq!(payload["data"]["actor"]["kind"], "api");
    assert_eq!(payload["data"]["actor"]["mode"], "agent");
    assert_eq!(payload["data"]["authority"]["kind"], "standing-instruction");
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
            .bind(receipt.queue_entry_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let restored: ThreadQueueRequest = serde_json::from_value(stored).unwrap();
    assert_eq!(restored.thread_id(), Some(target));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn same_key_retry_survives_new_draft_and_new_bus_without_reconsuming() {
    let (pool, db) = setup_test_db().await;
    let prepared = fixture(&pool).await;
    let first = EventBus::new(pool.clone())
        .0
        .accept_saved_draft(copy(&prepared))
        .await
        .unwrap();
    sqlx::query("UPDATE thread_summaries SET compose_text='later draft' WHERE thread_id=$1")
        .bind(first.thread_id)
        .execute(&pool)
        .await
        .unwrap();
    let replayed = EventBus::new(pool.clone())
        .0
        .accept_saved_draft(prepared)
        .await
        .unwrap();
    assert_eq!(replayed, first);
    assert_eq!(counts(&pool).await, (1, 1, 1));
    let text: String =
        sqlx::query_scalar("SELECT compose_text FROM thread_summaries WHERE thread_id=$1")
            .bind(first.thread_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(text, "later draft");
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn different_keys_racing_one_revision_accept_exactly_once() {
    let (pool, db) = setup_test_db().await;
    let first = fixture(&pool).await;
    let mut second = copy(&first);
    second.request.retry_key = Uuid::new_v4();
    let a = EventBus::new(pool.clone()).0;
    let b = EventBus::new(pool.clone()).0;
    let (a, b) = tokio::join!(a.accept_saved_draft(first), b.accept_saved_draft(second));
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(counts(&pool).await, (1, 1, 1));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn simultaneous_same_key_requests_return_the_same_receipt() {
    let (pool, db) = setup_test_db().await;
    let prepared = fixture(&pool).await;
    let retry = copy(&prepared);
    let a = EventBus::new(pool.clone()).0;
    let b = EventBus::new(pool.clone()).0;
    let (a, b) = tokio::join!(a.accept_saved_draft(prepared), b.accept_saved_draft(retry));
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(counts(&pool).await, (1, 1, 1));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_retry_key_cannot_be_reused_for_another_target_or_submitter() {
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    let prepared = fixture(&pool).await;
    let retry = copy(&prepared);
    let receipt = bus.accept_saved_draft(prepared).await.unwrap();
    let mut another = fixture(&pool).await;
    let target = another.request.thread_id;
    another.request.retry_key = receipt.retry_key;
    assert!(bus.accept_saved_draft(another).await.is_err());
    let mut other_caller = retry;
    other_caller.actor = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: Some(Uuid::new_v4()),
        emitting_trigger_id: None,
    };
    assert!(bus.accept_saved_draft(other_caller).await.is_err());
    assert_eq!(counts(&pool).await, (1, 1, 1));
    let text: String =
        sqlx::query_scalar("SELECT compose_text FROM thread_summaries WHERE thread_id=$1")
            .bind(target)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(text, "saved text");
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn stale_selection_only_edit_refuses_without_mutation() {
    let (pool, db) = setup_test_db().await;
    let prepared = fixture(&pool).await;
    let thread = prepared.request.thread_id;
    sqlx::query("UPDATE thread_summaries SET compose_selection=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(json!({"model":"another-model"}))
        .execute(&pool)
        .await
        .unwrap();
    assert!(EventBus::new(pool.clone())
        .0
        .accept_saved_draft(prepared)
        .await
        .is_err());
    assert_eq!(counts(&pool).await, (0, 0, 0));
    let text: String =
        sqlx::query_scalar("SELECT compose_text FROM thread_summaries WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(text, "saved text");
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn projection_failure_rolls_back_receipt_event_and_compose() {
    let (pool, db) = setup_test_db().await;
    let prepared = fixture(&pool).await;
    let thread = prepared.request.thread_id;
    sqlx::query(
        "ALTER TABLE thread_queue ADD CONSTRAINT refuse_test_entry CHECK (summary <> 'saved text')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let bus = EventBus::new(pool.clone()).0;
    assert!(bus.accept_saved_draft(prepared).await.is_err());
    assert!(
        bus.accepted_input_turns_empty_for_test(),
        "rollback releases provisional ownership"
    );
    let mut next = bus.input_order.join(thread);
    assert!(
        !next.has_input_ahead(),
        "rollback leaves no stuck predecessor"
    );
    assert_eq!(counts(&pool).await, (0, 0, 0));
    let text: String =
        sqlx::query_scalar("SELECT compose_text FROM thread_summaries WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(text, "saved text");
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn completed_queue_entry_stays_completed_on_receipt_retry() {
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    let prepared = fixture(&pool).await;
    let retry = copy(&prepared);
    let first = bus.accept_saved_draft(prepared).await.unwrap();
    bus.emit(BusEvent::System(SystemEvent::ThreadQueueCompleted {
        entry_id: first.queue_entry_id,
    }))
    .await
    .unwrap();
    assert_eq!(counts(&pool).await, (1, 0, 1));
    assert!(bus.take_accepted_input_turn(first.queue_entry_id).is_none());
    let mut next = bus.input_order.join(first.thread_id);
    assert!(
        !next.has_input_ahead(),
        "durable completion releases an undispatched turn"
    );
    assert_eq!(bus.accept_saved_draft(retry).await.unwrap(), first);
    assert_eq!(counts(&pool).await, (1, 0, 1));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn deleting_acceptance_audit_cascades_its_receipt() {
    let (pool, db) = setup_test_db().await;
    let prepared = fixture(&pool).await;
    let receipt = EventBus::new(pool.clone())
        .0
        .accept_saved_draft(prepared)
        .await
        .unwrap();
    sqlx::query(
        "DELETE FROM events WHERE thread_id=$1 OR (aggregate='thread' AND aggregate_id=$2)",
    )
    .bind(receipt.thread_id)
    .bind(receipt.thread_id.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM draft_submissions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, 0);
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn agent_card(pool: &sqlx::PgPool, prepared: &mut PreparedDraftSubmission, legacy: bool) {
    use crate::engine::thread_events::{AnswerKind, OwnerApproval};
    let caller = prepared.actor.source_thread_id().unwrap();
    open_turn(pool, caller, prepared.actor.clone()).await;
    let parsed = crate::engine::question_parsing::parse_ask_user_question_inputs(&json!({
        "questions": [{"question":"Submit the saved draft?", "options":[
            {"label":crate::engine::permission::menu::ALLOW_ONCE_LABEL}, {"label":"Don't allow"}
        ]}]
    }))
    .unwrap()
    .remove(0);
    let option_id = parsed.options[0].id.clone();
    let tool_use_id = format!("toolu-{}#q0", Uuid::new_v4());
    let bus = EventBus::new(pool.clone()).0;
    bus.emit(BusEvent::Thread {
        thread_id: caller,
        event: ThreadEvent::UserQuestionAsked {
            tool_use_id: tool_use_id.clone(),
            batch: None,
            cc_session_id: String::new(),
            question: parsed.question,
            options: parsed.options,
            worktree_path: None,
            multi_select: false,
            owner_approval: legacy.then_some(OwnerApproval {
                verb: crate::engine::permission::Action::SubmitDraft,
                target_thread_id: Some(prepared.request.thread_id),
                target_workspace_id: None,
                snapshot_handle: None,
            }),
            permission_request: None,
            prepared_card: None,
            hook_input: None,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id: caller,
        event: ThreadEvent::UserQuestionAnswered {
            compose: None,
            tool_use_id: tool_use_id.clone(),
            quiet: false,
            answer: AnswerKind::Selected { option_id },
        },
        meta: EventMeta::with_actor(Some(MessageOrigin::Device {
            device_id: "test-owner".into(),
        })),
    })
    .await
    .unwrap();
    prepared.authority = DraftSubmissionAuthority::OwnerApproval { tool_use_id };
}

#[tokio::test]
async fn standing_instruction_must_name_the_callers_current_owner_turn() {
    let (pool, db) = setup_test_db().await;
    let bus = EventBus::new(pool.clone()).0;
    let prepared = fixture(&pool).await;
    let mut forged = copy(&prepared);
    forged.authority = DraftSubmissionAuthority::StandingInstruction {
        instruction_event_id: Uuid::new_v4(),
    };
    assert!(bus.accept_saved_draft(forged).await.is_err());
    let caller = prepared.actor.source_thread_id().unwrap();
    open_turn(&pool, caller, prepared.actor.clone()).await;
    assert!(bus.accept_saved_draft(prepared).await.is_err());
    assert_eq!(counts(&pool).await, (0, 0, 0));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_regular_or_legacy_card_never_authorizes_acceptance() {
    let (pool, db) = setup_test_db().await;
    for legacy in [false, true] {
        let mut prepared = fixture(&pool).await;
        agent_card(&pool, &mut prepared, legacy).await;
        assert_eq!(
            EventBus::new(pool.clone())
                .0
                .accept_saved_draft(prepared)
                .await
                .unwrap_err()
                .to_string(),
            "draft_owner_authority_missing"
        );
    }
    assert_eq!(counts(&pool).await, (0, 0, 0));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn saved_draft_content_does_not_grant_a_fresh_owner_instruction() {
    let (pool, db) = setup_test_db().await;
    let prepared = fixture(&pool).await;
    let caller = prepared.actor.source_thread_id().unwrap();
    open_turn(
        &pool,
        caller,
        MessageOrigin::SavedDraft {
            submission_event_id: Uuid::new_v4(),
            submitted_by_thread_id: Uuid::new_v4(),
        },
    )
    .await;
    assert!(EventBus::new(pool.clone())
        .0
        .accept_saved_draft(prepared)
        .await
        .is_err());
    assert_eq!(counts(&pool).await, (0, 0, 0));
    pool.close().await;
    teardown_test_db(&db).await;
}
