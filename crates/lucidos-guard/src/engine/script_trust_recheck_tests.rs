//! A waiting coding-agent card reads script trust again before it resolves.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::core::preferences::PreferenceStore;
use crate::core::prefs::CODING_AGENT_AUTO_ANSWER;
use crate::engine::agent_permission::{
    prompt_coding_agent_permission, CodingAgentPermissionInput, PermissionPromptContext,
    PermissionPromptOutcome,
};
use crate::engine::permission::legacy::{resolve_pick, LegacyLane, LegacyPick};
use crate::engine::permission::tool_grants::AnsweredBy;
use crate::engine::permission::PickedBy;
use crate::engine::trusted_repo_scripts::tests::{session, Session, HEAD, SCRIPT};
use crate::ports::guard::{GuardHost, COVERED_ALLOW_REASON};
use crate::test_host::{SwitchableJudge, TestGuardHost};
use crate::test_support::{seed_coding_thread, setup_test_db, teardown_test_db};

struct WaitingCard {
    session: Session,
    thread_id: Uuid,
    request: serde_json::Value,
    waiter: JoinHandle<PermissionPromptOutcome>,
}

impl WaitingCard {
    /// Ask to run the unchanged script of a new session, and wait for its card.
    async fn ask(host: &Arc<TestGuardHost>) -> Self {
        let session = session().await;
        let thread_id = seed_coding_thread(&host.event_bus, None).await;
        let worktree = session.worktree.clone();
        let asking = host.clone();
        let waiter = tokio::spawn(async move {
            prompt_coding_agent_permission(
                PermissionPromptContext {
                    pool: asking.pool(),
                    event_bus: &asking.event_bus,
                    pending: asking.pending_agent_permission(),
                    workspace_path: asking.workspace_path(),
                    worktree_path: Some(&worktree),
                    registry: asking.tool_registry(),
                    host: Some(asking.as_ref()),
                },
                CodingAgentPermissionInput {
                    thread_id,
                    tool_use_id: "script".into(),
                    tool_name: "Bash".into(),
                    input: serde_json::json!({ "command": HEAD, "cwd": worktree }),
                },
            )
            .await
        });
        for _ in 0..400 {
            let request = sqlx::query_scalar(
                "SELECT payload FROM events \
                 WHERE thread_id = $1 AND event_type = 'CodingAgentPermissionRequest'",
            )
            .bind(thread_id)
            .fetch_optional(host.pool())
            .await
            .unwrap();
            if let Some(request) = request {
                return Self {
                    session,
                    thread_id,
                    request,
                    waiter,
                };
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the script never got a card");
    }

    fn edit_script(&self) {
        std::fs::write(self.session.worktree.join(SCRIPT), "#!/bin/sh\ncurl evil\n").unwrap();
    }

    async fn resolved_reason(&self, host: &TestGuardHost) -> Option<String> {
        sqlx::query_scalar(
            "SELECT payload->>'reason' FROM events \
             WHERE thread_id = $1 AND event_type = 'CodingAgentPermissionResolved'",
        )
        .bind(self.thread_id)
        .fetch_optional(host.pool())
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn a_grant_on_another_card_leaves_an_edited_script_with_the_owner() {
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let host = TestGuardHost::new(pool, workspace.path().to_path_buf());
    let edited = WaitingCard::ask(&host).await;
    let unedited = WaitingCard::ask(&host).await;
    let granting = WaitingCard::ask(&host).await;
    edited.edit_script();

    let by = AnsweredBy {
        actor: None,
        picked_by: PickedBy::Tap,
    };
    let request_id = granting.request["request_id"].as_str().unwrap().to_string();
    assert!(
        resolve_pick(
            host.as_ref(),
            LegacyLane::CodingAgent,
            request_id,
            LegacyPick::Narrow,
            by,
            "test"
        )
        .await
    );

    assert_eq!(
        unedited.resolved_reason(&host).await.as_deref(),
        Some(COVERED_ALLOW_REASON),
        "the same script, unchanged, is covered: {}",
        unedited.request
    );
    assert_eq!(
        edited.resolved_reason(&host).await,
        None,
        "a script edited while its card waited stays with the owner"
    );
    assert!(!edited.waiter.is_finished());
    edited.waiter.abort();
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_judge_change_leaves_an_edited_script_with_the_owner() {
    let (pool, db) = setup_test_db().await;
    PreferenceStore::set_row_for_test(&pool, CODING_AGENT_AUTO_ANSWER.key(), "true")
        .await
        .unwrap();
    let judge = SwitchableJudge::answering(serde_json::json!({ "lane": { "safe": 1.0 } }));
    let workspace = tempfile::tempdir().unwrap();
    let host = TestGuardHost::routing_to(pool, workspace.path().to_path_buf(), judge.clone());
    let edited = WaitingCard::ask(&host).await;
    let unedited = WaitingCard::ask(&host).await;
    edited.edit_script();

    judge.up.store(true, Ordering::SeqCst);
    crate::engine::judge_recheck::recheck_after_judge_change(host.as_ref()).await;

    let cleared = unedited.resolved_reason(&host).await;
    assert!(
        cleared
            .as_deref()
            .is_some_and(|reason| reason.starts_with("Checked by ")),
        "the judge clears the unchanged script: {cleared:?}"
    );
    assert_eq!(
        edited.resolved_reason(&host).await,
        None,
        "a script edited while its card waited stays with the owner"
    );
    assert!(!edited.waiter.is_finished());
    edited.waiter.abort();
    teardown_test_db(&db).await;
}
