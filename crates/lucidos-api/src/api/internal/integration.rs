use std::path::Path;

use axum::extract::{Path as RoutePath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use super::{ApiError, AppState};
use crate::api::{
    actor::require_user_actor, permission_requests::attested_agent_thread, repositories,
};
use crate::core::store::integrated::{integration_attempt, owes_hand_up};
use crate::engine::git_ops::{
    branch_changed_files_checked, branch_head_sha, current_head_sha, find_worktree_for_branch,
    git_answer_when_ok, is_same_checkout, lookup_session_branch_for_thread,
    worktree_current_branch, WorktreeLookup,
};
use crate::engine::ports::landing::{read_proposal_floor, PlanFloor};
use crate::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent};

const NO_DUTY: &str = "This thread does not owe an integrated hand-up on its tracked branch.";
const STALE_ATTEMPT: &str = "This check attempt no longer owns the hand-up. Start a new check.";

fn conflict(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, message)
}

async fn caller(
    headers: &HeaderMap,
    state: &AppState,
    thread_id: Uuid,
) -> Result<MessageOrigin, ApiError> {
    let caller = attested_agent_thread(
        headers,
        "Only an agent can record its own integration check.",
    )?;
    if caller != thread_id {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Record integration checks on your own thread.",
        ));
    }
    require_user_actor(headers, &state.pool, None).await
}

async fn owed_branch(state: &AppState, thread_id: Uuid) -> Result<String, ApiError> {
    let branch = lookup_session_branch_for_thread(&state.pool, thread_id)
        .await
        .ok_or_else(|| conflict(NO_DUTY))?;
    if !owes_hand_up(&state.pool, thread_id, &branch)
        .await
        .map_err(ApiError::db)?
    {
        return Err(conflict(NO_DUTY));
    }
    Ok(branch)
}

pub(super) async fn check_start(
    State(state): State<AppState>,
    RoutePath(thread_id): RoutePath<Uuid>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = caller(&headers, &state, thread_id).await?;
    let branch = owed_branch(&state, thread_id).await?;
    let attempt_id = Uuid::new_v4();
    record(
        &state,
        thread_id,
        branch.clone(),
        ThreadEvent::IntegrationCheckStarted {
            branch_name: branch,
        },
        EventMeta {
            event_id: Some(attempt_id),
            ..EventMeta::with_actor(Some(actor))
        },
    )
    .await?;
    Ok(Json(serde_json::json!({ "attempt_id": attempt_id })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadyRequest {
    attempt_id: Uuid,
    head_sha: String,
}

pub(super) async fn ready(
    State(state): State<AppState>,
    RoutePath(thread_id): RoutePath<Uuid>,
    headers: HeaderMap,
    Json(body): Json<ReadyRequest>,
) -> Result<StatusCode, ApiError> {
    ready_in_repo(&state, thread_id, &headers, body, state.engine.repo_root()).await
}

async fn ready_in_repo(
    state: &AppState,
    thread_id: Uuid,
    headers: &HeaderMap,
    body: ReadyRequest,
    repo: &Path,
) -> Result<StatusCode, ApiError> {
    let actor = caller(headers, state, thread_id).await?;
    let branch = owed_branch(state, thread_id).await?;
    let live = repositories::live_thread_worktree(
        state.engine.agent_sessions.lock().await.get(&thread_id),
    );
    let worktree = repositories::resolve_diff_worktree(
        &state.pool,
        thread_id,
        live,
        state.engine.workspace_path(),
    )
    .await
    .ok_or_else(|| conflict("This thread's worktree is not available."))?;
    match find_worktree_for_branch(repo, &branch).await {
        WorktreeLookup::Found(path) if is_same_checkout(&path, &worktree) => (),
        WorktreeLookup::Unknown => {
            return Err(ApiError::internal(
                "Git could not list the registered worktrees.",
            ))
        }
        _ => {
            return Err(conflict(
                "The tracked branch is not checked out in this thread's worktree.",
            ))
        }
    }
    require_clean_head(repo, &worktree, &branch, &body.head_sha).await?;
    let files = branch_changed_files_checked(repo, &body.head_sha)
        .await
        .map_err(ApiError::internal)?;
    match read_proposal_floor(&state.pool, thread_id, repo, &branch, &files, None).await {
        PlanFloor::Clear(_) => (),
        PlanFloor::Held(hold) => return Err(conflict(hold.apply_refusal())),
        PlanFloor::Exempt => return Err(conflict(NO_DUTY)),
    }
    record(
        state,
        thread_id,
        branch,
        ThreadEvent::IntegrationReadyRecorded {
            attempt_id: body.attempt_id,
            head_sha: body.head_sha,
        },
        EventMeta::with_actor(Some(actor)),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn require_clean_head(
    repo: &Path,
    worktree: &Path,
    branch: &str,
    sha: &str,
) -> Result<(), ApiError> {
    let status = [
        "status",
        "--porcelain",
        "--untracked-files=normal",
        "--ignore-submodules=none",
    ];
    if git_answer_when_ok(&status, worktree, |out| !out.stdout.is_empty())
        .await
        .or_unknown(true)
    {
        return Err(conflict(
            "Commit the worktree and verify it is clean before recording integration readiness.",
        ));
    }
    if sha.is_empty()
        || worktree_current_branch(worktree).await.as_deref() != Some(branch)
        || current_head_sha(worktree).await.as_deref() != Some(sha)
        || branch_head_sha(repo, branch).await.as_deref() != Some(sha)
    {
        return Err(conflict(
            "The checked commit is not the exact HEAD of this thread's checked-out branch.",
        ));
    }
    Ok(())
}

async fn record(
    state: &AppState,
    thread_id: Uuid,
    branch: String,
    event: ThreadEvent,
    meta: EventMeta,
) -> Result<(), ApiError> {
    let attempt = match &event {
        ThreadEvent::IntegrationReadyRecorded { attempt_id, .. } => Some(*attempt_id),
        _ => None,
    };
    let recorded = state
        .engine
        .event_bus
        .emit_with_meta_and_mutation(thread_id, event, meta, move |tx| {
            Box::pin(async move {
                if !owes_hand_up(&mut *tx, thread_id, &branch).await? {
                    return Err(sqlx::Error::InvalidArgument(NO_DUTY.into()));
                }
                if let Some(id) = attempt {
                    let eligible = integration_attempt(&mut *tx, thread_id, None)
                        .await?
                        .is_some_and(|a| a.id == id && a.current && a.branch_name == branch);
                    if !eligible {
                        return Err(sqlx::Error::InvalidArgument(STALE_ATTEMPT.into()));
                    }
                }
                Ok(())
            })
        })
        .await
        .map_err(|error| match error.downcast_ref::<sqlx::Error>() {
            Some(sqlx::Error::InvalidArgument(reason))
                if [NO_DUTY, STALE_ATTEMPT].contains(&reason.as_str()) =>
            {
                conflict(reason)
            }
            _ => ApiError::internal(error.to_string()),
        })?;
    if !recorded {
        return Err(conflict("The integration check event was not recorded."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_ops::git_cmd;

    #[tokio::test]
    async fn integration_ready_requires_approval_and_the_current_attempt() {
        use crate::core::subprocess_origin::{
            init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
        };
        use crate::engine::git_ops::{record_planned, HardenCertificate, PlanMarkerKind};

        if !crate::test_support::in_engine_child(
            "api::internal::integration::tests::integration_ready_requires_approval_and_the_current_attempt",
        ).await {
            return;
        }
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
        let state = crate::api::permission_requests::tests::permission_test_state(
            engine,
            workspace.path().to_path_buf(),
        )
        .await;
        let bus = &state.engine.event_bus;
        let parent = crate::test_support::seed_coding_thread(bus, None).await;
        let child = crate::test_support::seed_coding_thread(bus, Some(parent)).await;
        let branch = "pi/checked-work";
        crate::test_support::start_cc_session(bus, child, branch, None).await;
        sqlx::query("UPDATE thread_summaries SET coding_agent_integrated = TRUE, parent_callback_pending = TRUE WHERE thread_id = $1")
            .bind(child).execute(&pool).await.unwrap();
        let (_tmp, repo) = super::super::tests::repo_on_main().await;
        let checkout =
            crate::engine::session_queries::deterministic_worktree_path(workspace.path(), child);
        std::fs::create_dir_all(checkout.parent().unwrap()).unwrap();
        assert!(git_cmd(
            &["worktree", "add", "-qb", branch, checkout.to_str().unwrap()],
            &repo
        )
        .await
        .unwrap()
        .status
        .success());
        std::fs::write(checkout.join("init.txt"), "changed").unwrap();
        assert!(git_cmd(
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qam",
                "checked work"
            ],
            &checkout
        )
        .await
        .unwrap()
        .status
        .success());
        let head_sha = current_head_sha(&checkout).await.unwrap();
        init_agent_origin_secret("integration-test-origin".into());
        let mut headers = HeaderMap::new();
        headers.insert(
            HEADER_AGENT_ORIGIN_TOKEN,
            mint_agent_origin_token(Some(child), 0, None)
                .unwrap()
                .parse()
                .unwrap(),
        );
        let start = || async {
            let Json(value) = check_start(State(state.clone()), RoutePath(child), headers.clone())
                .await
                .unwrap();
            value["attempt_id"].as_str().unwrap().parse().unwrap()
        };
        let attest = |attempt_id| {
            ready_in_repo(
                &state,
                child,
                &headers,
                ReadyRequest {
                    attempt_id,
                    head_sha: head_sha.clone(),
                },
                &repo,
            )
        };
        let first = start().await;
        assert_eq!(
            attest(first).await.unwrap_err().status,
            StatusCode::CONFLICT
        );
        record_planned(
            &pool,
            &repo,
            branch,
            PlanMarkerKind::AcknowledgedSimple,
            None,
            Some("test fixture"),
            &[],
            "approved",
        )
        .await
        .unwrap();
        let current = start().await;
        assert_eq!(attest(first).await.unwrap_err().message, STALE_ATTEMPT);
        assert_eq!(attest(current).await.unwrap(), StatusCode::NO_CONTENT);
        assert!(HardenCertificate::load(&pool, &repo, branch)
            .await
            .is_none());
        assert!(state
            .engine
            .reviewed_heads(&repo, &format!("claude-code/{parent}"))
            .await
            .unwrap()
            .is_empty());
        let abandoned = start().await;
        bus.emit(crate::engine::event_bus::BusEvent::Thread {
            thread_id: child,
            event: ThreadEvent::CodingAgentUserMessageSent {
                text: "Change the instructions.".into(),
                coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();
        assert_eq!(attest(abandoned).await.unwrap_err().message, STALE_ATTEMPT);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'IntegrationReadyRecorded'")
            .bind(child).fetch_one(&pool).await.unwrap();
        assert_eq!(count, 1, "refused attestations must roll back");
        state.pool.close().await;
        pool.close().await;
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn integration_readiness_rejects_dirty_detached_and_stale_head() {
        let (_tmp, repo) = super::super::tests::repo_on_main().await;
        let head = current_head_sha(&repo).await.unwrap();
        require_clean_head(&repo, &repo, "main", &head)
            .await
            .unwrap();
        git_cmd(&["config", "status.showUntrackedFiles", "no"], &repo)
            .await
            .unwrap();
        std::fs::write(repo.join("untracked.txt"), "untracked").unwrap();
        assert!(require_clean_head(&repo, &repo, "main", &head)
            .await
            .is_err());
        std::fs::remove_file(repo.join("untracked.txt")).unwrap();
        let out = git_cmd(&["checkout", "--detach"], &repo).await.unwrap();
        assert!(out.status.success());
        assert!(require_clean_head(&repo, &repo, "main", &head)
            .await
            .is_err());
        let out = git_cmd(&["checkout", "main"], &repo).await.unwrap();
        assert!(out.status.success());
        let out = git_cmd(&["commit", "--allow-empty", "-m", "move branch"], &repo)
            .await
            .unwrap();
        assert!(out.status.success());
        assert!(require_clean_head(&repo, &repo, "main", &head)
            .await
            .is_err());
    }
}
