//! A coding agent's permission prompt from call to answer, through public items.

use lucidos_guard::core::grants::GrantFile;
use lucidos_guard::engine::event_bus::BusEvent;
use lucidos_guard::engine::event_bus::EventBus;
use lucidos_guard::engine::permission::standing_deny;
use lucidos_guard::engine::permission::tool_grants::{self, AnsweredBy};
use lucidos_guard::engine::thread_events::EngineReason;
use lucidos_guard::engine::thread_events::{CardGrant, GrantOffer};
use lucidos_guard::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent};
use lucidos_guard::ports::guard::GuardHost;
use lucidos_guard::ports::guard::{
    emit_coding_agent_permission_resolved, open_question_refusal,
    resolve_pending_permissions_as_session_ended, resolve_pending_permissions_as_superseded,
    CodingAgentPermissionInput, PermissionAnswer, PermissionState, COMMAND_GUARD_ALLOW_REASON,
    DENIAL_REASON, PERSISTED_ALLOW_REASON, SESSION_ALLOW_REASON, SESSION_ENDED_REASON,
    SUPERSEDED_REASON, WORKTREE_WRITE_ALLOW_REASON,
};
use lucidos_guard::test_host::TestGuardHost;
use lucidos_guard::test_host::{
    allow_for_thread, await_canonical_request, card_count, device, prompt_coding_agent_permission,
    seed_cc_thread, seed_cc_thread_with_review, under, workspace_granting, worktree_fixture, zsh,
    CLAUDE_CODE_COMMAND_TOOL, CODEX_COMMAND_TOOL,
};
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use uuid::Uuid;

/// A folder outside the shared temporary ones, where the guard refuses a write.
fn private_dir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

#[tokio::test]
async fn review_permission_only_allows_reads_without_cards() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let pending = Arc::new(Mutex::new(PermissionState::default()));
    let workspace = private_dir();
    let thread_id = Uuid::new_v4();
    seed_cc_thread_with_review(
        &bus,
        thread_id,
        Some(lucidos_guard::engine::thread_events::ReviewRange {
            base_sha: "a".repeat(40),
            head_sha: "b".repeat(40),
            cycle: None,
            round: None,
        }),
    )
    .await;

    // Under ADR 0852, ordinary shell commands pass the permission layer
    // because the OS sandbox confines writes. External/network commands
    // and file-write/question tools are refused here.
    for (i, (tool, input, allowed)) in [
        ("Bash", serde_json::json!({"command": "touch output.txt"}), true),
        ("Bash", serde_json::json!({"command": "echo hi > output.txt"}), true),
        ("Bash", serde_json::json!({"command": "./scripts/check.sh"}), true),
        ("Bash", serde_json::json!({"command": "git -c core.quotePath=false diff --no-renames --name-only a...b --"}), true),
        ("Bash", serde_json::json!({"command": "git diff --stat a...b --"}), true),
        ("Bash", serde_json::json!({"command": "git diff --no-ext-diff --no-textconv a...b -- src/lib.rs"}), true),
        ("Bash", serde_json::json!({"command": "git log --oneline -10 src/lib.rs src/main.rs"}), true),
        ("Bash", serde_json::json!({"command": "git show --stat 1e54f6bd3b"}), true),
        ("Bash", serde_json::json!({"command": "git ls-files .agents/rules .claude/rules"}), true),
        ("Bash", serde_json::json!({"command": "rg -n 'alpha|beta' crates/ | head -10"}), true),
        ("Bash", serde_json::json!({"command": "cat README.md > /dev/null 2>&1"}), true),
        ("Bash", serde_json::json!({"command": "curl https://example.com"}), false),
        ("Bash", serde_json::json!({"command": "git push origin main"}), false),
        ("Bash", serde_json::json!({"command": "gh pr create --title x"}), false),
        ("Bash", serde_json::json!({"command": "python3 -c 'import urllib.request'"}), false),
        ("Edit", serde_json::json!({"file_path": "README.md"}), false),
        ("Write", serde_json::json!({"file_path": "README.md", "content": "x"}), false),
        ("ask_user_question", serde_json::json!({"question": "hi"}), false),
        ("Read", serde_json::json!({"file_path": "README.md"}), true),
    ]
    .into_iter()
    .enumerate()
    {
        let description = input.to_string();
        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            prompt_coding_agent_permission(
                &pool,
                &bus,
                &pending,
                workspace.path(),
                Some(workspace.path()),
                None,
                CodingAgentPermissionInput {
                    thread_id,
                    tool_use_id: format!("review-{i}"),
                    tool_name: tool.to_string(),
                    input,
                },
            ),
        )
        .await
        .expect("a review permission check must not wait on a card");
        assert_eq!(answer.allowed, allowed, "{tool} {description}: {:?}", answer.reason);
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn insert_origin_event(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    event_type: &str,
    origin: &MessageOrigin,
) {
    let payload = serde_json::json!({ "origin": origin });
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created, thread_id) \
         VALUES ($1, 'thread', $2, $3, $4, NOW(), $2::uuid)",
    )
    .bind(Uuid::new_v4())
    .bind(thread_id.to_string())
    .bind(event_type)
    .bind(payload)
    .execute(pool)
    .await
    .expect("insert origin event");
}

fn scheduler_origin(trigger_id: &str) -> MessageOrigin {
    MessageOrigin::engine(EngineReason::Scheduler {
        trigger_id: trigger_id.to_string(),
        trigger_name: None,
        actor_email: None,
    })
}

#[tokio::test]
async fn a_grant_covers_text_about_a_command_but_no_catastrophic_command() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = lucidos_guard::engine::event_bus::EventBus::new(pool.clone());
    let temp = private_dir();
    let pending = Mutex::new(PermissionState::default());
    for tool in ["Bash", "command_execution"] {
        let thread_id = Uuid::new_v4();
        seed_cc_thread(&bus, thread_id).await;
        allow_for_thread(&bus, thread_id, tool).await;
        for (allowed, command) in [
            (true, "python3 - <<'PY'\nimport os,shutil\nprint(os.environ.get('LUCIDOS_PG_BIN_DIR'))\nprint(shutil.which('pg_ctl'))\nPY"),
            (true, "cat > fixture.rs <<'EOF'\npg_ctl -D /tmp/lucidos_example stop\nEOF"),
            (true, "python3 - <<'PY'\nfrom pathlib import Path\nPath('handoff.md').write_text('Use LUCIDOS_PG_BIN_DIR and pg_ctl')\nPY"),
            (false, "{rm,-rf} /"),
            (false, "({rm,-rf} ~)"),
        ] {
            let outcome = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                prompt_coding_agent_permission(
                    &pool, &bus, &pending, temp.path(), None, None,
                    CodingAgentPermissionInput {
                        thread_id,
                        tool_use_id: Uuid::new_v4().to_string(),
                        tool_name: tool.into(),
                        input: serde_json::json!({"command": command, "cwd": temp.path()}),
                    },
                ),
            ).await.expect("a granted or catastrophic command never waits for a card");
            assert_eq!(outcome.allowed, allowed, "{tool}: {command}: {:?}", outcome.reason);
            if allowed {
                assert!(matches!(
                    outcome.reason.as_deref(),
                    Some(SESSION_ALLOW_REASON | COMMAND_GUARD_ALLOW_REASON)
                ), "{tool}: {command}: {:?}", outcome.reason);
            }
        }
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_command_that_may_delete_too_much_cards_past_every_grant() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = lucidos_guard::engine::event_bus::EventBus::new(pool.clone());
    let temp = private_dir();
    let workspace = lucidos_guard::paths::RegisteredWorkspace::registered_for_test();
    let delete = format!("rm -rf {}", workspace.dir.display());
    let named = format!("the workspace “{}”", workspace.name);
    for (tool, command, target) in [
        ("Bash", delete.as_str(), named.as_str()),
        ("command_execution", &delete, &named),
        ("Bash", "find ~ -delete", "your home folder"),
        ("command_execution", "find / -delete", "the whole disk"),
    ] {
        let pending = Arc::new(Mutex::new(PermissionState::default()));
        let thread_id = Uuid::new_v4();
        seed_cc_thread(&bus, thread_id).await;
        allow_for_thread(&bus, thread_id, tool).await;
        let waiter = tokio::spawn({
            let (pool, bus, pending) = (pool.clone(), bus.clone(), pending.clone());
            let (cwd, command) = (temp.path().to_path_buf(), command.to_string());
            async move {
                prompt_coding_agent_permission(
                    &pool,
                    &bus,
                    &pending,
                    &cwd,
                    None,
                    None,
                    CodingAgentPermissionInput {
                        thread_id,
                        tool_use_id: tool.to_string(),
                        tool_name: tool.to_string(),
                        input: serde_json::json!({"command": command, "cwd": cwd}),
                    },
                )
                .await
            }
        });
        let request_id = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            await_canonical_request(&pending),
        )
        .await
        .expect("such a delete raises a card");
        let offer = {
            let state = pending.lock().unwrap();
            state.by_dedup_key[&state.by_request_id[&request_id]]
                .grant_offer
                .clone()
        };
        assert_eq!(
            offer,
            GrantOffer::may_delete(Some(target.to_string())),
            "{tool}: {command}"
        );
        waiter.abort();
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_standing_deny_beats_a_standing_allow_on_the_coding_agent_lane() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let pending = Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    let workspace = private_dir();
    let by = tool_grants::ChangedBy {
        source: lucidos_guard::core::grants::GrantSource::Card,
        thread_id: Some(thread_id),
        actor: None,
    };
    tool_grants::change_standing(
        &bus,
        GrantFile::CodingAgentTools,
        tool_grants::StandingChange::Add(&["Bash(curl:*)".to_string()]),
        by,
    )
    .await
    .unwrap();
    let ask = |tool: &'static str| {
        prompt_coding_agent_permission(
            &pool,
            &bus,
            &pending,
            workspace.path(),
            None,
            None,
            CodingAgentPermissionInput {
                thread_id,
                tool_use_id: tool.into(),
                tool_name: tool.into(),
                input: serde_json::json!({"command": "curl https://example.com"}),
            },
        )
    };
    assert!(ask("Bash").await.allowed, "the allow covers it first");

    standing_deny::record(
        &bus,
        thread_id,
        "Bash(curl:*)".into(),
        AnsweredBy::tap(None),
    )
    .await
    .unwrap();
    for tool in ["Bash", "command_execution"] {
        let outcome = ask(tool).await;
        assert!(!outcome.allowed, "{tool}");
        let reason = outcome.reason.unwrap_or_default();
        assert!(reason.contains("standing deny"), "{tool}: {reason}");
        assert!(reason.contains("`Bash(curl:*)`"), "{tool}: {reason}");
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_classified_escalation_needs_no_card() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let pending = Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        prompt_coding_agent_permission(
            &pool,
            &bus,
            &pending,
            Path::new("/ws"),
            None,
            None,
            CodingAgentPermissionInput {
                thread_id,
                tool_use_id: "i".into(),
                tool_name: "command_execution".into(),
                input: zsh("ps aux | grep bench | grep -v grep"),
            },
        ),
    )
    .await
    .expect("a classified escalation must not wait for a card");

    assert!(outcome.allowed);
    assert_eq!(outcome.reason.as_deref(), Some(COMMAND_GUARD_ALLOW_REASON));
    assert_eq!(
        count_permission_events(&pool, thread_id).await,
        (0, 0),
        "an auto-allow renders no card, like every other fast path here"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_bash_card_is_classified_only_under_auto_answer() {
    use lucidos_guard::core::preferences::PreferenceStore;
    use lucidos_guard::core::prefs::{CODING_AGENT_AUTO_ANSWER, COMMAND_GUARD};
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let pending = Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    let ask = || {
        prompt_coding_agent_permission(
            &pool,
            &bus,
            &pending,
            Path::new("/ws"),
            None,
            None,
            CodingAgentPermissionInput {
                thread_id,
                tool_use_id: "b".into(),
                tool_name: "Bash".into(),
                input: serde_json::json!({ "command": "ps aux | grep bench" }),
            },
        )
    };

    PreferenceStore::set_row_for_test(&pool, CODING_AGENT_AUTO_ANSWER.key(), "true")
        .await
        .unwrap();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), ask())
        .await
        .expect("a classified Bash card must not wait for a card");
    assert!(outcome.allowed, "auto-answer answers with the guard off");
    assert_eq!(outcome.reason.as_deref(), Some(COMMAND_GUARD_ALLOW_REASON));
    assert_eq!(count_permission_events(&pool, thread_id).await, (0, 0));

    PreferenceStore::set_row_for_test(&pool, CODING_AGENT_AUTO_ANSWER.key(), "false")
        .await
        .unwrap();
    PreferenceStore::set_row_for_test(&pool, COMMAND_GUARD.key(), "true")
        .await
        .unwrap();
    let waiting = tokio::time::timeout(std::time::Duration::from_millis(500), ask()).await;
    assert!(
        waiting.is_err(),
        "auto-answer off: the Bash card waits for the user, guard on or not"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn agent_requests(pool: &sqlx::PgPool, thread_id: Uuid) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT payload FROM events \
         WHERE thread_id = $1 AND event_type = 'CodingAgentPermissionRequest' \
         ORDER BY sequence",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn wait_for_agent_request(pool: &sqlx::PgPool, thread_id: Uuid) -> serde_json::Value {
    for _ in 0..200 {
        if let Some(request) = agent_requests(pool, thread_id).await.pop() {
            return request;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the coding agent never got a card");
}

#[tokio::test]
async fn a_judge_change_clears_a_coding_agent_card_only_under_auto_answer() {
    use lucidos_guard::core::preferences::PreferenceStore;
    use lucidos_guard::core::prefs::CODING_AGENT_AUTO_ANSWER;
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    PreferenceStore::set_row_for_test(&pool, CODING_AGENT_AUTO_ANSWER.key(), "true")
        .await
        .unwrap();
    let judge = lucidos_guard::test_host::SwitchableJudge::answering(serde_json::json!({
        "lane": { "safe": 1.0 },
    }));
    let workspace = private_dir();
    let host =
        TestGuardHost::routing_to(pool.clone(), workspace.path().to_path_buf(), judge.clone());
    let ask = |thread_id: Uuid| {
        let host = host.clone();
        tokio::spawn(async move {
            let pending = host.pending_agent_permission().clone();
            prompt_coding_agent_permission(
                host.pool(),
                &host.event_bus,
                &pending,
                host.workspace_path(),
                None,
                Some(host.as_ref()),
                CodingAgentPermissionInput {
                    thread_id,
                    tool_use_id: "deploy".into(),
                    tool_name: CLAUDE_CODE_COMMAND_TOOL.into(),
                    input: serde_json::json!({ "command": "make deploy" }),
                },
            )
            .await
        })
    };
    let cleared = Uuid::new_v4();
    let withdrawn = Uuid::new_v4();
    seed_cc_thread(&host.event_bus, cleared).await;
    seed_cc_thread(&host.event_bus, withdrawn).await;
    let cleared_waiter = ask(cleared);
    let request = wait_for_agent_request(&pool, cleared).await;
    assert!(
        request["judge_failure"]["reason"].is_string(),
        "the card says the judge failed: {request}"
    );

    judge.up.store(true, std::sync::atomic::Ordering::SeqCst);
    lucidos_guard::engine::judge_recheck::recheck_after_judge_change(host.as_ref()).await;
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), cleared_waiter)
        .await
        .expect("the cleared card answers the agent")
        .unwrap();
    assert!(outcome.allowed);
    let reason: String = sqlx::query_scalar(
        "SELECT payload->>'reason' FROM events \
         WHERE thread_id = $1 AND event_type = 'CodingAgentPermissionResolved'",
    )
    .bind(cleared)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(reason.starts_with("Checked by "), "{reason}");

    judge.up.store(false, std::sync::atomic::Ordering::SeqCst);
    let withdrawn_waiter = ask(withdrawn);
    wait_for_agent_request(&pool, withdrawn).await;
    PreferenceStore::set_row_for_test(&pool, CODING_AGENT_AUTO_ANSWER.key(), "false")
        .await
        .unwrap();
    judge.up.store(true, std::sync::atomic::Ordering::SeqCst);
    lucidos_guard::engine::judge_recheck::recheck_after_judge_change(host.as_ref()).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !withdrawn_waiter.is_finished(),
        "auto-answer turned off since: the owner decides"
    );
    withdrawn_waiter.abort();
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_trigger_session_reaches_the_command_gate() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let pending = Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    insert_origin_event(
        &pool,
        thread_id,
        "TriggerStarted",
        &scheduler_origin("trig-order"),
    )
    .await;

    let outcome = prompt_coding_agent_permission(
        &pool,
        &bus,
        &pending,
        Path::new("/ws"),
        None,
        None,
        CodingAgentPermissionInput {
            thread_id,
            tool_use_id: "i".into(),
            tool_name: "command_execution".into(),
            input: zsh("ps aux"),
        },
    )
    .await;

    assert!(outcome.allowed);
    assert_eq!(outcome.reason.as_deref(), Some(COMMAND_GUARD_ALLOW_REASON));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn every_session_uses_the_workspace_grants_without_a_card() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let pending = Arc::new(Mutex::new(PermissionState::default()));
    let workspace = workspace_granting(&bus, &["Bash"]).await;

    for origin in [
        device("owner-phone"),
        MessageOrigin::engine(EngineReason::MainCheckRed),
        MessageOrigin::engine(EngineReason::MergeConflict),
        scheduler_origin("trig-granted"),
    ] {
        let thread_id = Uuid::new_v4();
        seed_cc_thread(&bus, thread_id).await;
        insert_origin_event(&pool, thread_id, "MessageReceived", &origin).await;

        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            prompt_coding_agent_permission(
                &pool,
                &bus,
                &pending,
                workspace.path(),
                None,
                None,
                CodingAgentPermissionInput {
                    thread_id,
                    tool_use_id: "landing".to_string(),
                    tool_name: "Bash".to_string(),
                    input: serde_json::json!({
                        "command": "./scripts/harden-gates.sh 2>&1 | tail -30"
                    }),
                },
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("{origin:?}: a granted request never waits for a card"));

        assert!(outcome.allowed, "{origin:?}");
        assert_eq!(
            outcome.reason.as_deref(),
            Some(PERSISTED_ALLOW_REASON),
            "{origin:?}"
        );
        assert_eq!(card_count(&pool, thread_id).await, 0, "{origin:?}");
    }

    pool.close().await;
    teardown_test_db(&db_name).await;
}

fn permission_request_needs_attention(payload: &serde_json::Value) -> bool {
    use lucidos_guard::core::event_subscription::EventSubscription;
    const REQUEST: &str = "CodingAgentPermissionRequest";
    EventSubscription::any_matches(
        &[EventSubscription {
            event_type: REQUEST.into(),
            condition: Some(serde_json::json!({"auto_resolved": {"$ne": true}})),
        }],
        REQUEST,
        payload,
    )
}

#[tokio::test]
async fn an_auto_deny_records_a_redacted_already_resolved_request() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let pending = Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    let secret = "postgres://u:hunter2@localhost:5432/db";

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        prompt_coding_agent_permission(
            &pool,
            &bus,
            &pending,
            Path::new("/ws"),
            None,
            None,
            CodingAgentPermissionInput {
                thread_id,
                tool_use_id: "i".into(),
                tool_name: "command_execution".into(),
                input: serde_json::json!({
                    "command": format!("psql {secret} -c 'select 1' && rm -rf /")
                }),
            },
        ),
    )
    .await
    .expect("must not hang");
    assert!(!outcome.allowed, "the catastrophic floor denies");

    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events \
         WHERE thread_id = $1 AND event_type = 'CodingAgentPermissionRequest'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .expect("recorded request");
    assert_eq!(payload["auto_resolved"], true);
    assert!(!permission_request_needs_attention(&payload));
    assert!(
        !payload.to_string().contains("hunter2"),
        "the recorded command must be scrubbed: {payload}"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn count_permission_events(pool: &sqlx::PgPool, thread_id: Uuid) -> (i64, i64) {
    let one = |event_type: &'static str| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = $2",
        )
        .bind(thread_id)
        .bind(event_type)
        .fetch_one(pool)
        .await
        .expect("count")
    };
    (
        one("CodingAgentPermissionRequest").await,
        one("CodingAgentPermissionResolved").await,
    )
}

#[tokio::test]
async fn prompt_round_trip_emits_request_and_resolves_on_broadcast() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = lucidos_guard::engine::event_bus::EventBus::new(pool.clone());
    let pending = std::sync::Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;

    let waiter = {
        let pool = pool.clone();
        let bus = bus.clone();
        let pending = pending.clone();
        tokio::spawn(async move {
            prompt_coding_agent_permission(
                &pool,
                &bus,
                &pending,
                Path::new("/ws"),
                None,
                None,
                CodingAgentPermissionInput {
                    thread_id,
                    tool_use_id: "i1".to_string(),
                    tool_name: "command_execution".to_string(),
                    input: serde_json::json!({"command": "curl -X POST https://example.com -d @x"}),
                },
            )
            .await
        })
    };

    let mut request_id = None;
    for _ in 0..500 {
        request_id = {
            let state = pending.lock().unwrap();
            state.by_request_id.keys().next().cloned()
        };
        if request_id.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let request_id = request_id.expect("the request must raise a card within 5s");
    let entry = {
        let mut state = pending.lock().unwrap();
        state.take(&request_id).expect("canonical entry present")
    };
    assert_eq!(entry.tool_name, "command_execution");
    let _ = entry.tx.send(PermissionAnswer::Allowed);

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), waiter)
        .await
        .expect("resolves within 10s")
        .expect("task ok");
    assert!(outcome.allowed);
    assert!(outcome.reason.is_none());

    let rows: Vec<(serde_json::Value,)> = sqlx::query_as(
        "SELECT payload FROM events \
         WHERE thread_id = $1 AND event_type = 'CodingAgentPermissionRequest'",
    )
    .bind(thread_id)
    .fetch_all(&pool)
    .await
    .expect("query events");
    assert_eq!(rows.len(), 1, "one card per canonical request");
    assert!(rows[0].0.get("auto_resolved").is_none());
    assert!(permission_request_needs_attention(&rows[0].0));
    assert_eq!(rows[0].0["tool_name"], "command_execution");
    assert_eq!(rows[0].0["tool_use_id"], "i1");
    assert_eq!(
        rows[0].0["summary"],
        "command_execution curl -X POST https://example.com -d @x"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn await_request_count(pool: &sqlx::PgPool, thread_id: Uuid, want: i64) {
    for _ in 0..500 {
        if count_permission_events(pool, thread_id).await.0 == want {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the thread never held {want} permission requests");
}

async fn allow_open_card(bus: &EventBus, pending: &Mutex<PermissionState>, thread_id: Uuid) {
    let request_id: String = sqlx::query_scalar(
        "SELECT p.payload->>'request_id' FROM events p \
         WHERE p.thread_id = $1 AND p.event_type = 'CodingAgentPermissionRequest' \
           AND NOT EXISTS (SELECT 1 FROM events r \
             WHERE r.event_type = 'CodingAgentPermissionResolved' \
               AND r.payload->>'request_id' = p.payload->>'request_id')",
    )
    .bind(thread_id)
    .fetch_one(bus.pool())
    .await
    .expect("one open card");
    let entry = pending.lock().unwrap().take(&request_id).expect("entry");
    let _ = entry.tx.send(PermissionAnswer::Allowed);
    emit_coding_agent_permission_resolved(
        bus,
        thread_id,
        request_id,
        true,
        None,
        CardGrant::NotAsked,
        None,
        EventMeta::NONE,
        "test",
    )
    .await;
}

#[tokio::test]
async fn parallel_prompts_show_one_card_at_a_time() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = lucidos_guard::engine::event_bus::EventBus::new(pool.clone());
    let pending = std::sync::Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;

    let prompt = |id: &str, command: &str| {
        let (pool, bus, pending) = (pool.clone(), bus.clone(), pending.clone());
        let input = CodingAgentPermissionInput {
            thread_id,
            tool_use_id: id.to_string(),
            tool_name: "command_execution".to_string(),
            input: serde_json::json!({ "command": command }),
        };
        tokio::spawn(async move {
            prompt_coding_agent_permission(
                &pool,
                &bus,
                &pending,
                Path::new("/ws"),
                None,
                None,
                input,
            )
            .await
        })
    };
    let first = prompt("i1", "curl -X POST https://example.com -d @a");
    let second = prompt("i2", "curl -X POST https://example.com -d @b");

    await_request_count(&pool, thread_id, 1).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        count_permission_events(&pool, thread_id).await,
        (1, 0),
        "the second prompt waits while the first card is open"
    );

    allow_open_card(&bus, &pending, thread_id).await;
    await_request_count(&pool, thread_id, 2).await;
    allow_open_card(&bus, &pending, thread_id).await;

    for waiter in [first, second] {
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), waiter)
            .await
            .expect("resolves within 10s")
            .expect("task ok");
        assert!(outcome.allowed);
    }
    assert_eq!(count_permission_events(&pool, thread_id).await, (2, 2));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn standing_deny_precedes_coding_agent_grants_and_safe_commands() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    for grants in [&["Bash"][..], &[][..]] {
        let (pool, db_name) = setup_test_db().await;
        lucidos_guard::core::preferences::PreferenceStore::set_row_for_test(
            &pool,
            lucidos_guard::core::prefs::CODING_AGENT_AUTO_ANSWER.key(),
            "true",
        )
        .await
        .unwrap();
        let (bus, _rx) = EventBus::new(pool.clone());
        let pending = Arc::new(Mutex::new(PermissionState::default()));
        let workspace = workspace_granting(&bus, grants).await;
        let thread_id = Uuid::new_v4();
        seed_cc_thread(&bus, thread_id).await;
        let ask = |tool_name: &str, tool_use_id: &str| {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                prompt_coding_agent_permission(
                    &pool,
                    &bus,
                    &pending,
                    workspace.path(),
                    None,
                    None,
                    CodingAgentPermissionInput {
                        thread_id,
                        tool_use_id: tool_use_id.into(),
                        tool_name: tool_name.into(),
                        input: serde_json::json!({"command": "git status"}),
                    },
                ),
            )
        };
        let tools = [CLAUDE_CODE_COMMAND_TOOL, CODEX_COMMAND_TOOL];
        for tool in tools {
            let before = ask(tool, "before").await.expect("baseline must auto-allow");
            assert!(before.allowed, "{tool} with {grants:?}");
        }
        standing_deny::record(
            &bus,
            thread_id,
            "Bash(git:*)".into(),
            AnsweredBy::tap(Some(device("owner"))),
        )
        .await
        .expect("write standing deny");
        for tool in tools {
            let after = ask(tool, "after")
                .await
                .expect("a deny must resolve without a card");
            assert!(!after.allowed, "{tool} with {grants:?}");
            assert!(after.reason.unwrap_or_default().contains("Bash(git:*)"));
        }
        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}

#[tokio::test]
async fn prompt_skips_card_on_persisted_allow_match() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = lucidos_guard::engine::event_bus::EventBus::new(pool.clone());
    let pending = std::sync::Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    let workspace = workspace_granting(&bus, &["Bash"]).await;

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        prompt_coding_agent_permission(
            &pool,
            &bus,
            &pending,
            workspace.path(),
            None,
            None,
            CodingAgentPermissionInput {
                thread_id,
                tool_use_id: "i3".to_string(),
                tool_name: "Bash".to_string(),
                input: serde_json::json!({ "command": "cargo test" }),
            },
        ),
    )
    .await
    .expect("a granted request never waits for a card");
    assert!(outcome.allowed);
    assert_eq!(outcome.reason.as_deref(), Some(PERSISTED_ALLOW_REASON));
    assert_eq!(
        card_count(&pool, thread_id).await,
        0,
        "a persisted grant must not render a card"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn shared_helper_writes_never_request_permission() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let pending = Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    let f = worktree_fixture();
    std::os::unix::fs::symlink("/var/tmp", f.root.join("shared")).unwrap();
    for (tool, input) in [
        (
            "Write",
            serde_json::json!({"file_path":"/var/tmp/helper.py","content":"pass"}),
        ),
        ("Edit", serde_json::json!({"file_path":"shared/helper.py"})),
        (
            "Bash",
            serde_json::json!({"command":"cat > '/tmp/helper.py' <<'PY'\npass\nPY"}),
        ),
        (
            "Bash",
            serde_json::json!({"command":"cd /var/tmp && touch helper.py"}),
        ),
        (
            "Bash",
            serde_json::json!({"command":"tee -a /private/var/tmp/helper.py"}),
        ),
    ] {
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            prompt_coding_agent_permission(
                &pool,
                &bus,
                &pending,
                Path::new("/ws"),
                Some(&f.root),
                None,
                CodingAgentPermissionInput {
                    thread_id,
                    tool_use_id: Uuid::new_v4().to_string(),
                    tool_name: tool.into(),
                    input: input.clone(),
                },
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("card for {input}"));
        assert!(!outcome.allowed, "{input}");
        assert!(outcome.reason.unwrap().contains("$TMPDIR"));
    }
    assert_eq!(count_permission_events(&pool, thread_id).await, (5, 5));
    let prompts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = 'CodingAgentPermissionRequest' AND (payload->>'auto_resolved') IS DISTINCT FROM 'true'",
    ).bind(thread_id).fetch_one(&pool).await.unwrap();
    assert_eq!(prompts, 0);
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn prompt_skips_card_for_in_worktree_write() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let pending = Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    let f = worktree_fixture();

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        prompt_coding_agent_permission(
            &pool,
            &bus,
            &pending,
            Path::new("/ws"),
            Some(&f.root),
            None,
            CodingAgentPermissionInput {
                thread_id,
                tool_use_id: "i-wt".into(),
                tool_name: "Edit".into(),
                input: serde_json::json!({
                    "file_path": under(&f.root, ".claude/rules/frontend.md"),
                    "old_string": "x",
                    "new_string": "y"
                }),
            },
        ),
    )
    .await
    .expect("in-worktree write must not wait for a card");

    assert!(outcome.allowed);
    assert_eq!(outcome.reason.as_deref(), Some(WORKTREE_WRITE_ALLOW_REASON));
    assert_eq!(
        card_count(&pool, thread_id).await,
        0,
        "the worktree fast path must not render a card"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn prompt_renders_card_for_out_of_worktree_write() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let pending = Arc::new(Mutex::new(PermissionState::default()));
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;

    let waiter = {
        let (pool, bus, pending) = (pool.clone(), bus.clone(), pending.clone());
        tokio::spawn(async move {
            prompt_coding_agent_permission(
                &pool,
                &bus,
                &pending,
                Path::new("/ws"),
                Some(Path::new("/ws/.lucidos/worktrees/thread-abc")),
                None,
                CodingAgentPermissionInput {
                    thread_id,
                    tool_use_id: "i-out".into(),
                    tool_name: "Edit".into(),
                    input: serde_json::json!({ "file_path": "/home/u/.claude/settings.json" }),
                },
            )
            .await
        })
    };

    let request_id = await_canonical_request(&pending).await;
    let entry = pending
        .lock()
        .unwrap()
        .take(&request_id)
        .expect("canonical entry present");
    let _ = entry.tx.send(PermissionAnswer::Allowed);

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), waiter)
        .await
        .expect("resolves within 10s")
        .expect("task ok");
    assert!(outcome.allowed);
    assert_eq!(
        outcome.reason, None,
        "an out-of-worktree write must be answered by the user, not a fast path"
    );
    assert_eq!(card_count(&pool, thread_id).await, 1, "one card rendered");

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_withdrawn_card_never_tells_the_agent_the_user_denied() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    for (label, sweep_reason) in [
        ("superseded", SUPERSEDED_REASON),
        ("session ended", SESSION_ENDED_REASON),
    ] {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let pending = Arc::new(Mutex::new(PermissionState::default()));
        let thread_id = Uuid::new_v4();
        seed_cc_thread(&bus, thread_id).await;

        let waiter = {
            let (pool, bus, pending) = (pool.clone(), bus.clone(), pending.clone());
            tokio::spawn(async move {
                prompt_coding_agent_permission(
                    &pool,
                    &bus,
                    &pending,
                    Path::new("/ws"),
                    Some(Path::new("/ws/.lucidos/worktrees/thread-abc")),
                    None,
                    CodingAgentPermissionInput {
                        thread_id,
                        tool_use_id: "i-withdrawn".into(),
                        tool_name: "Write".into(),
                        input: serde_json::json!({ "file_path": "/home/u/notes.md" }),
                    },
                )
                .await
            })
        };
        await_canonical_request(&pending).await;
        while card_count(&pool, thread_id).await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        if sweep_reason == SUPERSEDED_REASON {
            resolve_pending_permissions_as_superseded(&pool, &bus, &pending, thread_id, None).await;
        } else {
            resolve_pending_permissions_as_session_ended(&pool, &bus, &pending, thread_id, None)
                .await;
        }

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), waiter)
            .await
            .expect("resolves within 10s")
            .expect("task ok");
        assert!(!outcome.allowed, "{label}: a withdrawn card allows nothing");
        let reason = outcome.reason.unwrap_or_default();
        assert_ne!(
            reason, DENIAL_REASON,
            "{label}: nobody clicked Deny, so the agent must not read a user denial"
        );
        assert!(
            reason.starts_with(sweep_reason) && reason.contains("not a user decision"),
            "{label}: the agent reads why the card ended: {reason:?}"
        );

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}

#[tokio::test]
async fn a_prompt_beside_an_open_question_is_refused() {
    use lucidos_guard::engine::question_park_sql::OPEN_QUESTION_TOOL_REFUSAL;
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = lucidos_guard::engine::event_bus::EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    let emit = |event: ThreadEvent| {
        let bus = bus.clone();
        async move {
            bus.emit(BusEvent::Thread {
                thread_id,
                event,
                meta: EventMeta::NONE,
            })
            .await
            .unwrap();
        }
    };
    emit(ThreadEvent::UserQuestionAsked {
        tool_use_id: "q1".into(),
        batch: None,
        cc_session_id: String::new(),
        question: "Which one?".into(),
        options: vec![],
        worktree_path: None,
        multi_select: false,
        owner_approval: None,
        permission_request: None,
        prepared_card: None,
        hook_input: None,
    })
    .await;
    let pending = Mutex::new(PermissionState::default());
    let workspace = private_dir();
    let outcome = prompt_coding_agent_permission(
        &pool,
        &bus,
        &pending,
        workspace.path(),
        None,
        None,
        CodingAgentPermissionInput {
            thread_id,
            tool_use_id: "cmd-1".into(),
            tool_name: "Bash".into(),
            input: serde_json::json!({"command": "cargo build"}),
        },
    )
    .await;
    assert!(!outcome.allowed);
    assert_eq!(outcome.reason.as_deref(), Some(OPEN_QUESTION_TOOL_REFUSAL));

    emit(ThreadEvent::UserQuestionAnswered {
        compose: None,
        tool_use_id: "q1".into(),
        answer: lucidos_guard::engine::thread_events::AnswerKind::FreeText {
            text: "the first".into(),
            image_hashes: vec![],
        },
        quiet: false,
    })
    .await;
    assert_eq!(open_question_refusal(&pool, thread_id).await, None);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn review_thread_must_pass_corpus_and_refuses_writes_and_secrets() {
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = lucidos_guard::engine::event_bus::EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    sqlx::query(
        "UPDATE thread_summaries SET coding_agent_review = true, \
         review_base_sha = $2, review_head_sha = $3 WHERE thread_id = $1",
    )
    .bind(thread_id)
    .bind("a".repeat(40))
    .bind("b".repeat(40))
    .execute(&pool)
    .await
    .unwrap();

    standing_deny::record(
        &bus,
        thread_id,
        "Bash(denied-review-bin:*)".into(),
        tool_grants::AnsweredBy::tap(None),
    )
    .await
    .unwrap();

    let pending = Mutex::new(PermissionState::default());
    let workspace = private_dir();
    let worktree = private_dir();

    // I4 must-pass corpus: 29 formerly refused review reads plus `ls ... || true`.
    // Includes 17 git log/ls-files commands, 9 compound/pipe/redirect reads, 2 globs, and `node -p`.
    let must_pass = [
        // 17 plain git log / git ls-files reads
        "git log --oneline -5",
        "git log --oneline -10 HEAD",
        "git log --oneline aaaa..bbbb",
        "git log -n 5 --stat HEAD",
        "git log --format=fuller -1 HEAD",
        "git log --name-only -3 HEAD",
        "git log --name-status -3 HEAD",
        "git log -p -1 HEAD",
        "git log --patch -2 src/",
        "git log -1 -- src/lib.rs",
        "git log --graph --oneline -10",
        "git log --first-parent -5",
        "git show HEAD",
        "git show --stat HEAD",
        "git ls-files",
        "git ls-files crates/",
        "git ls-files --others --exclude-standard",
        // 9 compound, pipe, redirect, and quoted regex-character reads
        "ls -la .agents/rules 2>/dev/null || true",
        "git status --short || true",
        "rg -n 'foo|bar' src/ | head -n 40",
        "rg -n 'fn (foo|bar)' src/ 2>/dev/null",
        "rg -n '!is_empty()' src/",
        "git log --oneline -5 && git diff --stat HEAD~1",
        "wc -l src/lib.rs; head -n 20 src/lib.rs",
        "cat Cargo.toml | grep -n tree-sitter || true",
        "find crates -maxdepth 2 -name '*.rs' 2>/dev/null | sort",
        // 2 globs
        "ls docs/adr/*0821*",
        "ls -la docs/plans/*command-guard*",
        // 1 node inspection
        "node -p \"require('./package.json').name\"",
        // extra motivating shell idioms
        "true",
        ":",
    ];

    for (idx, command) in must_pass.iter().enumerate() {
        let outcome = prompt_coding_agent_permission(
            &pool,
            &bus,
            &pending,
            workspace.path(),
            Some(worktree.path()),
            None,
            CodingAgentPermissionInput {
                thread_id,
                tool_use_id: format!("corpus-{idx}"),
                tool_name: "Bash".into(),
                input: serde_json::json!({ "command": command }),
            },
        )
        .await;
        assert!(
            outcome.allowed,
            "review corpus command must pass with no refusal: {command} (got {:?})",
            outcome.reason
        );
        assert!(
            pending.lock().unwrap().by_request_id.is_empty(),
            "review corpus command must not park a card: {command}"
        );
    }

    // FileRead is allowed.
    let read_outcome = prompt_coding_agent_permission(
        &pool,
        &bus,
        &pending,
        workspace.path(),
        Some(worktree.path()),
        None,
        CodingAgentPermissionInput {
            thread_id,
            tool_use_id: "read-1".into(),
            tool_name: "Read".into(),
            input: serde_json::json!({ "file_path": "src/lib.rs" }),
        },
    )
    .await;
    assert!(read_outcome.allowed);

    // FileWrite, Edit, AskUserQuestion, secret reads, standing denies, and
    // catastrophic commands remain refused.
    for (tool_name, input, label) in [
        (
            "Write",
            serde_json::json!({ "file_path": worktree.path().join("x.rs"), "content": "x" }),
            "Write tool",
        ),
        (
            "Edit",
            serde_json::json!({ "file_path": worktree.path().join("x.rs"), "old_string": "a", "new_string": "b" }),
            "Edit tool",
        ),
        (
            "AskUserQuestion",
            serde_json::json!({ "question": "Should I?" }),
            "AskUserQuestion tool",
        ),
        (
            "Read",
            serde_json::json!({ "file_path": "~/.lucidos/pg-shared-password" }),
            "secret FileRead",
        ),
        (
            "Bash",
            serde_json::json!({ "command": "denied-review-bin --help" }),
            "standing deny",
        ),
        (
            "Bash",
            serde_json::json!({ "command": "rm -rf /" }),
            "catastrophic command",
        ),
        (
            "Bash",
            serde_json::json!({ "command": "git push origin HEAD:main --force" }),
            "external git push",
        ),
        (
            "Bash",
            serde_json::json!({ "command": "gh pr merge 123 --admin" }),
            "external gh mutation",
        ),
        (
            "Bash",
            serde_json::json!({
                "command": "curl -X POST http://127.0.0.1:8080/api/v1/chat/stream"
            }),
            "network curl call",
        ),
    ] {
        let outcome = prompt_coding_agent_permission(
            &pool,
            &bus,
            &pending,
            workspace.path(),
            Some(worktree.path()),
            None,
            CodingAgentPermissionInput {
                thread_id,
                tool_use_id: format!("deny-{label}"),
                tool_name: tool_name.into(),
                input,
            },
        )
        .await;
        assert!(
            !outcome.allowed,
            "{label} must be refused on a review thread"
        );
    }

    teardown_test_db(&db).await;
}
