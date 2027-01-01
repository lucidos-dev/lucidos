use super::*;
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{
    ActorMode, EventChannel, EventMeta, SessionEndReason, ThreadEvent,
};
use crate::test_support::{setup_test_db, teardown_test_db};
use uuid::Uuid;

fn cc_meta() -> EventMeta {
    EventMeta {
        channel: Some(EventChannel::CodingAgent),
        ..EventMeta::NONE
    }
}

async fn emit(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: cc_meta(),
    })
    .await
    .unwrap();
}

async fn seed_session_started(bus: &EventBus, thread_id: Uuid, session_id: &str, branch: &str) {
    seed_session_started_for_repo(bus, thread_id, session_id, branch, None).await;
}

async fn seed_session_started_for_repo(
    bus: &EventBus,
    thread_id: Uuid,
    session_id: &str,
    branch: &str,
    repo: Option<(Uuid, &std::path::Path)>,
) {
    emit(
        bus,
        thread_id,
        ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: None,
            text: "go".into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: None,
            spawning_event_id: None,
            mode: ActorMode::Human,
            model: None,
            reasoning_effort: None,
            origin: None,
        },
    )
    .await;
    emit(
        bus,
        thread_id,
        ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            session_id: session_id.into(),
            branch: branch.into(),
            repo_id: repo.map(|(id, _)| id.to_string()),
            coding_agent_kind: Default::default(),
            coding_agent_folder: repo
                .map_or_else(String::new, |(_, p)| p.to_str().unwrap().to_owned()),
            app_id: None,
            integrated: false,
            fork_sha: None,
            review: None,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity: None,
        },
    )
    .await;
}

async fn seed_pending_change(bus: &EventBus, thread_id: Uuid, branch: &str) -> Uuid {
    seed_pending_change_at(bus, thread_id, branch, "/tmp/repo").await
}

async fn seed_pending_change_at(
    bus: &EventBus,
    thread_id: Uuid,
    branch: &str,
    repo_root: &str,
) -> Uuid {
    let change_id = Uuid::new_v4();
    emit(
        bus,
        thread_id,
        ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: change_id.to_string(),
            description: Some("work".into()),
            files: vec!["src/x.rs".to_string()],
            requires_restart: false,
            origin: None,
            commit_sha: None,
            branch_name: branch.to_string(),
            repo_root: repo_root.to_owned(),
            hardened: true,
            incomplete: false,
            set_aside: false,
            path: String::new(),
            diff: String::new(),
        },
    )
    .await;
    change_id
}

#[tokio::test]
async fn workspace_relocation_preserves_resume_and_pending_change_paths() {
    use crate::core::repositories::RepositoryStore;
    use crate::core::workspace_relocation;
    use crate::engine::git_ops::{record_hardened, record_planned, HardenTier, PlanMarkerKind};
    use lucidos_home::workspace_relocation::WorkspaceRelocation;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let old = root.join("legacy/notes");
    let new = root.join("workspaces/notes-2");
    let external = root.join("external/repo");
    let repo = old.join("repo");
    let worktree = old.join(".lucidos/worktrees/thread-custom");
    let merge = old.join(".lucidos/worktrees/merge-custom");
    for dir in [
        external.as_path(),
        &repo,
        &worktree,
        &merge,
        new.parent().unwrap(),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let internal = RepositoryStore::register(
        &pool,
        &bus,
        "Inside",
        repo.to_str().unwrap(),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let outside = RepositoryStore::register(
        &pool,
        &bus,
        "Outside",
        external.to_str().unwrap(),
        None,
        Some("abc"),
        None,
    )
    .await
    .unwrap();
    let thread_id = Uuid::new_v4();
    let branch = "agent/relocation";
    seed_session_started_for_repo(
        &bus,
        thread_id,
        "resume-me",
        branch,
        Some((internal.id, &repo)),
    )
    .await;
    record_planned(
        &pool,
        &repo,
        branch,
        PlanMarkerKind::AcknowledgedSimple,
        None,
        Some("fixture"),
        &[],
        "abc",
    )
    .await
    .unwrap();
    record_hardened(&pool, &repo, branch, "abc", HardenTier::Full)
        .await
        .unwrap();
    emit_idled(&bus, thread_id, Some("resume-me"), Some(&worktree)).await;
    let change_id = seed_pending_change_at(&bus, thread_id, branch, &internal.path).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::MergeResolutionStarted {
            change_id: change_id.to_string(),
            worktree_path: merge.to_str().unwrap().to_owned(),
            temp_branch: "merge-branch".into(),
        },
    )
    .await;
    let history = async || {
        sqlx::query_as::<_, (Uuid, serde_json::Value)>(
            "SELECT id, payload FROM events WHERE thread_id = $1 ORDER BY sequence",
        )
        .bind(thread_id)
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let before = history().await;
    let identity = std::fs::metadata(&old).unwrap();
    std::fs::rename(&old, &new).unwrap();
    let record =
        WorkspaceRelocation::for_move(&new, &old, &old, (identity.dev(), identity.ino())).unwrap();
    let record_path = record.record_path();
    std::fs::write(&record_path, record.encode()).unwrap();
    std::fs::set_permissions(record_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&repo).unwrap();

    let relocated_repo = new.join("repo");
    let relocated_merge = new.join(".lucidos/worktrees/merge-custom");
    for rebuild in [false, true] {
        let (bus, _rx) = EventBus::new(pool.clone());
        let relocation = workspace_relocation::at_boot(&bus, &new).await.unwrap();
        let internal_row = RepositoryStore::register(
            &pool,
            &bus,
            "Inside",
            relocated_repo.to_str().unwrap(),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(internal_row.id, internal.id);
        assert_eq!(
            RepositoryStore::get(&pool, outside.id)
                .await
                .unwrap()
                .unwrap()
                .path,
            outside.path
        );
        assert_eq!(
            resolve_worktree_path(&pool, thread_id, &new, &relocated_repo, Some(branch)).await,
            new.join(".lucidos/worktrees/thread-custom"),
        );
        let projection = bus.changes_projection();
        if rebuild {
            sqlx::query("DELETE FROM changes WHERE id = $1")
                .bind(change_id)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(
                projection
                    .rebuild_missing_with_relocation(relocation.as_ref())
                    .await
                    .unwrap(),
                1
            );
        }
        let (pending, _, _) = projection
            .list_for_repo(relocated_repo.to_str().unwrap(), 20, None)
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, change_id);
        assert_eq!(pending[0].repo_root, relocated_repo.to_str().unwrap());
        assert_eq!(
            pending[0].merge_worktree().unwrap().path,
            relocated_merge.to_str().unwrap()
        );
        let (bound, folder): (String, String) = sqlx::query_as(
            "SELECT cc_repo_id, coding_agent_folder FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(bound, internal.id.to_string());
        assert_eq!(folder, relocated_repo.to_str().unwrap());
        let markers: Vec<String> = sqlx::query_scalar(
            "SELECT repo_root FROM planned_branches WHERE branch_name = $1 \
             UNION ALL SELECT repo_root FROM hardened_branches WHERE branch_name = $1",
        )
        .bind(branch)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(markers, vec![relocated_repo.to_str().unwrap(); 2]);
        assert_eq!(history().await, before);
    }
    let announcements: Vec<String> = sqlx::query_scalar(
        "SELECT payload->'data'->>'root_path' FROM events WHERE aggregate_id = $1 AND event_type = 'RepositoryAdded' ORDER BY sequence",
    ).bind(internal.id.to_string()).fetch_all(&pool).await.unwrap();
    assert_eq!(
        announcements,
        vec![internal.path, relocated_repo.to_str().unwrap().to_owned()]
    );
    assert_eq!(
        lookup_latest_cc_session_id(&pool, thread_id)
            .await
            .as_deref(),
        Some("resume-me")
    );

    let reused_repo = RepositoryStore::register(
        &pool,
        &bus,
        "Reused",
        repo.to_str().unwrap(),
        None,
        Some("def"),
        None,
    )
    .await
    .unwrap();
    let new_thread = Uuid::new_v4();
    let new_branch = "agent/after-move";
    seed_session_started_for_repo(
        &bus,
        new_thread,
        "post-move",
        new_branch,
        Some((reused_repo.id, &repo)),
    )
    .await;
    emit_idled(&bus, new_thread, Some("post-move"), Some(&worktree)).await;
    let new_change = seed_pending_change_at(&bus, new_thread, new_branch, &reused_repo.path).await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let relocation = workspace_relocation::at_boot(&bus, &new).await.unwrap();
    assert_eq!(
        RepositoryStore::get(&pool, reused_repo.id)
            .await
            .unwrap()
            .unwrap()
            .path,
        reused_repo.path
    );
    assert_eq!(
        lookup_latest_worktree_path(&pool, new_thread, &new).await,
        Some(worktree)
    );
    sqlx::query("DELETE FROM changes WHERE id = $1")
        .bind(new_change)
        .execute(&pool)
        .await
        .unwrap();
    let projection = bus.changes_projection();
    assert_eq!(
        projection
            .rebuild_missing_with_relocation(relocation.as_ref())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        projection
            .get_by_id(new_change)
            .await
            .unwrap()
            .unwrap()
            .repo_root,
        reused_repo.path
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn pending_change_after_session_ended_resumes_branch() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/pending";

    seed_session_started(&bus, thread_id, "sess-1", branch).await;
    seed_pending_change(&bus, thread_id, branch).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::SessionEnded {
            reason: SessionEndReason::Shutdown,
        },
    )
    .await;

    let (sid, resume_branch) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        None,
        None,
        false,
    )
    .await;
    assert_eq!(sid, None);
    assert_eq!(resume_branch, Some(branch.to_string()));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn pending_change_branch_with_idled_session_recovers_sid() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let canonical_branch = "claude-code/canonical";
    let wrong_branch = "claude-code/wrong";

    seed_session_started(&bus, thread_id, "real-session", canonical_branch).await;
    seed_pending_change(&bus, thread_id, canonical_branch).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::SessionEnded {
            reason: SessionEndReason::Shutdown,
        },
    )
    .await;

    emit(
        &bus,
        thread_id,
        ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            session_id: "wrong-session".into(),
            branch: wrong_branch.into(),
            repo_id: None,
            coding_agent_kind: Default::default(),
            coding_agent_folder: String::new(),
            app_id: None,
            integrated: false,
            fork_sha: None,
            review: None,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity: None,
        },
    )
    .await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: false,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: Some("wrong-session".into()),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;

    let (sid, resume_branch) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        None,
        None,
        false,
    )
    .await;
    assert_eq!(sid, Some("wrong-session".to_string()));
    assert_eq!(resume_branch, Some(canonical_branch.to_string()));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_pending_handoff_resumes_no_session_but_keeps_the_branch() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/handing-off";
    seed_session_started(&bus, thread_id, "sess-1", branch).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: false,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: Some("sess-1".into()),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;
    let resolve = |handoff_pending| {
        resolve_resume_context(
            &pool,
            bus.changes_projection(),
            thread_id,
            None,
            None,
            handoff_pending,
        )
    };
    assert_eq!(resolve(false).await.0, Some("sess-1".to_string()));
    assert_eq!(resolve(true).await, (None, Some(branch.to_string())));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn emit_failed(bus: &EventBus, thread_id: Uuid, code: Option<&str>) {
    emit(
        bus,
        thread_id,
        ThreadEvent::ResponseFailed {
            error: "This request was blocked by our safety systems.".into(),
            spend_cap: None,
            agent_exit: None,
            provider_error: code.map(|code| crate::engine::thread_events::ProviderError {
                code: code.into(),
                detail: None,
                status: None,
            }),
        },
    )
    .await;
}

async fn emit_resumable_idle(bus: &EventBus, thread_id: Uuid, session_id: &str) {
    emit(
        bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: false,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: Some(session_id.into()),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;
}

#[tokio::test]
async fn a_blocked_session_is_never_resumed() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/blocked";
    seed_session_started(&bus, thread_id, "sess-1", branch).await;
    emit_failed(&bus, thread_id, Some("misalignment_policy_violation")).await;
    emit_resumable_idle(&bus, thread_id, "sess-1").await;

    let policy = blocking_policy(&pool, thread_id).await;
    assert_eq!(policy, Some("potentially unintended activity"));
    let (sid, resume_branch) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        Some("sess-1".to_string()),
        None,
        policy.is_some(),
    )
    .await;
    assert_eq!(
        (sid, resume_branch),
        (None, Some(branch.to_string())),
        "not even a caller-supplied session id resumes a blocked session"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn only_a_policy_block_since_the_last_session_start_blocks_the_resume() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_session_started(&bus, thread_id, "sess-1", "claude-code/b").await;
    assert_eq!(blocking_policy(&pool, thread_id).await, None, "no failure");

    emit_failed(&bus, thread_id, Some("rate_limit_exceeded")).await;
    emit_failed(&bus, thread_id, Some("brand_new_failure")).await;
    emit_failed(&bus, thread_id, None).await;
    assert_eq!(
        blocking_policy(&pool, thread_id).await,
        None,
        "another code, an unknown code and no code all resume as before"
    );

    emit_failed(&bus, thread_id, Some("cyber_policy")).await;
    assert_eq!(
        blocking_policy(&pool, thread_id).await,
        Some("cybersecurity policy")
    );
    emit_failed(&bus, thread_id, Some("rate_limit_exceeded")).await;
    assert_eq!(
        blocking_policy(&pool, thread_id).await,
        None,
        "the newest failure decides"
    );

    emit_failed(&bus, thread_id, Some("bio_policy")).await;
    assert_eq!(
        blocking_policy(&pool, thread_id).await,
        Some("biosecurity policy")
    );
    emit_failed(&bus, thread_id, None).await;
    assert_eq!(
        blocking_policy(&pool, thread_id).await,
        Some("biosecurity policy"),
        "a failure the provider did not name, such as a spawn error, keeps the block"
    );
    seed_session_started(&bus, thread_id, "sess-2", "claude-code/b").await;
    assert_eq!(
        blocking_policy(&pool, thread_id).await,
        None,
        "a later session carries its own id, which resumes"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn pending_change_with_idled_session_recovers_cc_session_id() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/with-idled-sid";
    let session_id = "sess-recovered-abc";

    seed_session_started(&bus, thread_id, session_id, branch).await;
    seed_pending_change(&bus, thread_id, branch).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: true,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: Some(session_id.into()),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::SessionEnded {
            reason: SessionEndReason::Shutdown,
        },
    )
    .await;

    let (sid, resume_branch) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        None,
        None,
        false,
    )
    .await;
    assert_eq!(
        sid,
        Some(session_id.to_string()),
        "cc_session_id must be recovered when pending branch exists"
    );
    assert_eq!(resume_branch, Some(branch.to_string()));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn applied_change_falls_through_to_fresh_start() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/applied";

    seed_session_started(&bus, thread_id, "sess-1", branch).await;
    let change_id = seed_pending_change(&bus, thread_id, branch).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::SessionEnded {
            reason: SessionEndReason::Shutdown,
        },
    )
    .await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::ChangeApplied {
            content: Default::default(),
            change_id: change_id.to_string(),
            requires_restart: false,
            client_update: false,
            commits: vec![],
            thread_title: None,
            actor: None,
            pre_merge_sha: None,
            post_merge_sha: None,
            landing_merge_sha: None,
            path: String::new(),
        },
    )
    .await;

    let (sid, resume_branch) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        None,
        None,
        false,
    )
    .await;
    assert_eq!(sid, None);
    assert_eq!(resume_branch, None);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn cancel_then_idle_resumes_same_session() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/canceled-turn";
    let session_id = "sess-canceled-resume";

    seed_session_started(&bus, thread_id, session_id, branch).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::ResponseCanceled {
            text: "partial work before the user hit Stop".into(),
            images: vec![],
            model: None,
            reasoning_effort: None,
            cause: crate::engine::thread_events::CancelCause::UserStop,
        },
    )
    .await;
    emit_idled(&bus, thread_id, Some(session_id), None).await;

    let (sid, resume_branch) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        None,
        None,
        false,
    )
    .await;
    assert_eq!(
        sid,
        Some(session_id.to_string()),
        "a cancel must resume the same cc_session_id, not spawn fresh"
    );
    assert_eq!(resume_branch, Some(branch.to_string()));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn no_pending_change_with_session_ended_after_idle_recovers_via_caller_sid() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/clean-turn";
    let session_id = "sess-clean-completed";

    seed_session_started(&bus, thread_id, session_id, branch).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: false,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: Some(session_id.into()),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::SessionEnded {
            reason: SessionEndReason::Shutdown,
        },
    )
    .await;

    let (sid_without_caller, branch_without_caller) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        None,
        None,
        false,
    )
    .await;
    assert_eq!(
        sid_without_caller, None,
        "auto-detect must return None when latest is SessionEnded — \
         this is the bug the chat handler must work around"
    );
    assert_eq!(branch_without_caller, None);

    let recovered_sid = lookup_latest_cc_session_id(&pool, thread_id).await;
    assert_eq!(
        recovered_sid,
        Some(session_id.to_string()),
        "lookup_latest_cc_session_id must surface the sid from CodingAgentIdled \
         so the chat handler has something to pass to the resolver"
    );

    let (sid_with_caller, branch_with_caller) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        recovered_sid,
        None,
        false,
    )
    .await;
    assert_eq!(
        sid_with_caller,
        Some(session_id.to_string()),
        "caller-supplied sid must win: this is what preserves CC \
         conversation memory across the in-memory session being torn down"
    );
    assert_eq!(branch_with_caller, Some(branch.to_string()));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn emit_settings_with_sid(bus: &EventBus, thread_id: Uuid, cc_session_id: Option<&str>) {
    emit(
        bus,
        thread_id,
        ThreadEvent::CodingAgentSettingsChanged {
            model: None,
            reasoning_effort: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            cc_session_id: cc_session_id.map(String::from),
            claude_config_dir: None,
            claude_config_dir_explicit: None,
        },
    )
    .await;
}

async fn emit_settings_with_config_dir(
    bus: &EventBus,
    thread_id: Uuid,
    cc_session_id: Option<&str>,
    claude_config_dir: Option<&str>,
) {
    emit_init_settings(bus, thread_id, cc_session_id, claude_config_dir, None).await;
}

async fn emit_init_settings(
    bus: &EventBus,
    thread_id: Uuid,
    cc_session_id: Option<&str>,
    claude_config_dir: Option<&str>,
    claude_config_dir_explicit: Option<bool>,
) {
    emit(
        bus,
        thread_id,
        ThreadEvent::CodingAgentSettingsChanged {
            model: None,
            reasoning_effort: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            cc_session_id: cc_session_id.map(String::from),
            claude_config_dir: claude_config_dir.map(String::from),
            claude_config_dir_explicit,
        },
    )
    .await;
}

async fn pinned_dir(pool: &sqlx::PgPool, thread_id: Uuid) -> Option<String> {
    lookup_pinned_cc_config_dir(pool, thread_id)
        .await
        .unwrap()
        .map(|pin| pin.dir)
}

#[tokio::test]
async fn lookup_returns_whether_the_config_dir_was_set() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    seed_session_started(
        &bus,
        thread_id,
        "sess-default",
        "claude-code/default-profile",
    )
    .await;
    emit_init_settings(
        &bus,
        thread_id,
        Some("sess-default"),
        Some("/home/u/.claude"),
        Some(false),
    )
    .await;
    emit_init_settings(
        &bus,
        thread_id,
        Some("sess-later"),
        Some("/home/u/.claude"),
        Some(true),
    )
    .await;

    let recorded = lookup_pinned_cc_config_dir(&pool, thread_id)
        .await
        .unwrap()
        .expect("the Init row records a pin");
    assert_eq!(
        recorded,
        RecordedAccountPin {
            dir: "/home/u/.claude".to_string(),
            explicit: Some(false),
        }
    );
    assert_eq!(
        recorded.resolve(&[(
            "CLAUDE_CONFIG_DIR".to_string(),
            "/home/u/.claude".to_string()
        )]),
        crate::runtime::AccountPin::DefaultConfigDir {
            dir: "/home/u/.claude".to_string()
        },
        "a recorded unset pin stays unset even when the live env now sets the same path"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_finds_config_dir_from_init_settings() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    seed_session_started(&bus, thread_id, "sess-cfg", "claude-code/cfg").await;
    emit_settings_with_config_dir(&bus, thread_id, Some("sess-cfg"), Some("/home/u/.claude")).await;

    assert_eq!(
        pinned_dir(&pool, thread_id).await,
        Some("/home/u/.claude".to_string()),
        "the config dir stamped at Init must be resolvable for a later resume"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_config_dir_is_none_for_legacy_thread() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    seed_session_started(&bus, thread_id, "sess-legacy", "claude-code/legacy").await;
    emit_settings_with_sid(&bus, thread_id, Some("sess-legacy")).await;

    assert_eq!(
        pinned_dir(&pool, thread_id).await,
        None,
        "a thread with no recorded config dir must resolve None, not a phantom value"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_pinned_config_dir_prefers_first() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    seed_session_started(&bus, thread_id, "sess-1", "claude-code/multi-cfg").await;
    emit_settings_with_config_dir(
        &bus,
        thread_id,
        Some("sess-1"),
        Some("/home/u/.claude-personal"),
    )
    .await;
    emit_settings_with_config_dir(&bus, thread_id, None, None).await;

    assert_eq!(
        pinned_dir(&pool, thread_id).await,
        Some("/home/u/.claude-personal".to_string()),
        "a settings-only emit with no config dir must not shadow the pinned dir"
    );

    emit_settings_with_config_dir(&bus, thread_id, Some("sess-2"), Some("/home/u/.claude")).await;
    assert_eq!(
        pinned_dir(&pool, thread_id).await,
        Some("/home/u/.claude-personal".to_string()),
        "the FIRST recorded config dir is the permanent pin; a later account must not override it"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_finds_session_id_from_init_settings_when_never_idled() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let session_id = "sess-init-only";

    seed_session_started(&bus, thread_id, session_id, "claude-code/init-only").await;
    emit_settings_with_sid(&bus, thread_id, Some(session_id)).await;

    let recovered = lookup_latest_cc_session_id(&pool, thread_id).await;
    assert_eq!(
        recovered,
        Some(session_id.to_string()),
        "lookup_latest_cc_session_id must surface the sid pinned at Init by \
         CodingAgentSettingsChanged when the turn never reached an idle boundary"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_prefers_most_recent_session_id_across_event_types() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    seed_session_started(&bus, thread_id, "sess-1", "claude-code/multi").await;
    emit_idled(&bus, thread_id, Some("sess-1"), None).await;
    emit_settings_with_sid(&bus, thread_id, None).await;
    emit_settings_with_sid(&bus, thread_id, Some("sess-2")).await;

    assert_eq!(
        lookup_latest_cc_session_id(&pool, thread_id).await,
        Some("sess-2".to_string()),
        "the newest Init sid must win over an older idle sid and must not be \
         shadowed by an intervening settings-only (no-sid) emit"
    );

    emit_idled(&bus, thread_id, Some("sess-3"), None).await;
    assert_eq!(
        lookup_latest_cc_session_id(&pool, thread_id).await,
        Some("sess-3".to_string()),
        "a later CodingAgentIdled sid must win over an earlier Init sid"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn stale_resume_shadows_the_dead_sid_until_a_new_session_records_one() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/dead-sid";
    let cfg = "/home/u/.claude";

    seed_session_started(&bus, thread_id, "sess-dead", branch).await;
    emit_settings_with_config_dir(&bus, thread_id, Some("sess-dead"), Some(cfg)).await;
    emit_idled(&bus, thread_id, Some("sess-dead"), None).await;
    seed_pending_change(&bus, thread_id, branch).await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::SessionEnded {
            reason: SessionEndReason::StaleResume,
        },
    )
    .await;

    assert_eq!(lookup_latest_cc_session_id(&pool, thread_id).await, None);
    assert_eq!(
        lookup_latest_cc_session_id_for_config_dir(&pool, thread_id, cfg).await,
        None
    );
    let (sid, resume_branch) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        None,
        Some(cfg),
        false,
    )
    .await;
    assert_eq!(sid, None, "the retry must start a fresh session");
    assert_eq!(
        resume_branch,
        Some(branch.to_string()),
        "on the thread's branch"
    );

    emit_settings_with_config_dir(&bus, thread_id, Some("sess-fresh"), Some(cfg)).await;
    assert_eq!(
        lookup_latest_cc_session_id(&pool, thread_id).await,
        Some("sess-fresh".to_string())
    );
    assert_eq!(
        lookup_latest_cc_session_id_for_config_dir(&pool, thread_id, cfg).await,
        Some("sess-fresh".to_string())
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_session_id_for_config_dir_scopes_to_account() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    seed_session_started(&bus, thread_id, "sess-personal", "claude-code/acct").await;
    emit_settings_with_config_dir(
        &bus,
        thread_id,
        Some("sess-personal"),
        Some("/home/u/.claude-personal"),
    )
    .await;
    emit_settings_with_config_dir(&bus, thread_id, Some("sess-work"), Some("/home/u/.claude"))
        .await;

    assert_eq!(
        lookup_latest_cc_session_id_for_config_dir(&pool, thread_id, "/home/u/.claude-personal")
            .await,
        Some("sess-personal".to_string()),
        "must return the session under the requested account, not the globally-newest one"
    );
    assert_eq!(
        lookup_latest_cc_session_id_for_config_dir(&pool, thread_id, "/home/u/.claude").await,
        Some("sess-work".to_string()),
        "the other account resolves its own session"
    );
    assert_eq!(
        lookup_latest_cc_session_id_for_config_dir(&pool, thread_id, "/home/u/.claude-nope").await,
        None,
        "an account with no recorded session resolves None"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn resolve_resume_context_resumes_session_under_pinned_account() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/mis-pinned";

    seed_session_started(&bus, thread_id, "sess-A", branch).await;
    emit_settings_with_config_dir(
        &bus,
        thread_id,
        Some("sess-A"),
        Some("/home/u/.claude-personal"),
    )
    .await;
    emit_idled(&bus, thread_id, Some("sess-A"), None).await;
    emit_settings_with_config_dir(&bus, thread_id, Some("sess-B"), Some("/home/u/.claude")).await;
    emit_idled(&bus, thread_id, Some("sess-B"), None).await;

    let pinned = pinned_dir(&pool, thread_id).await;
    assert_eq!(pinned.as_deref(), Some("/home/u/.claude-personal"));

    let (sid, resume_branch) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        None,
        pinned.as_deref(),
        false,
    )
    .await;
    assert_eq!(
        sid,
        Some("sess-A".to_string()),
        "a mis-pinned thread must resume the session under its FIRST account, not the newest one"
    );
    assert_eq!(resume_branch, Some(branch.to_string()));

    let (legacy_sid, _) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        None,
        None,
        false,
    )
    .await;
    assert_eq!(
        legacy_sid,
        Some("sess-B".to_string()),
        "with no pin, the resolver falls back to the globally-newest session"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn make_test_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    use crate::engine::git_ops::git_cmd;
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().to_path_buf();
    let _ = git_cmd(&["init"], &repo).await;
    let _ = git_cmd(&["checkout", "-b", "main"], &repo).await;
    tokio::fs::write(repo.join("init.txt"), "initial")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "initial commit"], &repo).await;
    (tmp, repo)
}

async fn emit_idled(
    bus: &EventBus,
    thread_id: Uuid,
    cc_session_id: Option<&str>,
    worktree_path: Option<&std::path::Path>,
) {
    emit(
        bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: false,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: cc_session_id.map(String::from),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: worktree_path.map(|p| p.to_string_lossy().into_owned()),
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;
}

#[test]
fn deterministic_path_is_short_thread_prefix_under_workspace_worktrees() {
    let workspace = std::path::PathBuf::from("/tmp/ws");
    let thread_id = Uuid::parse_str("01234567-89ab-cdef-0123-456789abcdef").unwrap();
    let path = deterministic_worktree_path(&workspace, thread_id);
    assert_eq!(
        path,
        std::path::PathBuf::from("/tmp/ws/.lucidos/worktrees/thread-01234567")
    );
}

#[tokio::test]
async fn first_turn_creates_deterministic_worktree_path() {
    let (pool, db_name) = setup_test_db().await;
    let (_repo_tmp, repo_root) = make_test_repo().await;
    let workspace = tempfile::tempdir().unwrap();
    let thread_id = Uuid::new_v4();

    let path = resolve_worktree_path(&pool, thread_id, workspace.path(), &repo_root, None).await;
    let expected_suffix = format!(
        "thread-{}",
        crate::engine::git_ops::short_thread_id(thread_id)
    );
    assert!(
        path.ends_with(&expected_suffix),
        "expected suffix {} not present in {}",
        expected_suffix,
        path.display()
    );
    assert!(path.starts_with(workspace.path()));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn subsequent_turns_reuse_recorded_worktree_path() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_repo_tmp, repo_root) = make_test_repo().await;
    let workspace = tempfile::tempdir().unwrap();
    let thread_id = Uuid::new_v4();

    seed_session_started(&bus, thread_id, "sid-1", "claude-code/test").await;

    let recorded = workspace.path().join(".lucidos/worktrees/thread-deadbeef");
    emit_idled(&bus, thread_id, Some("sid-1"), Some(&recorded)).await;

    let resolved =
        resolve_worktree_path(&pool, thread_id, workspace.path(), &repo_root, None).await;
    assert_eq!(
        resolved, recorded,
        "second turn must reuse the path recorded on the prior CodingAgentIdled"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_recorded_path_outside_the_workspace_is_reused_only_while_it_exists() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_repo_tmp, repo_root) = make_test_repo().await;
    let workspace = tempfile::tempdir().unwrap();
    let thread_id = Uuid::new_v4();
    seed_session_started(&bus, thread_id, "sid-1", "claude-code/foreign").await;

    let foreign = tempfile::tempdir().unwrap();
    let recorded = foreign.path().join("wt");
    std::fs::create_dir(&recorded).unwrap();
    emit_idled(&bus, thread_id, Some("sid-1"), Some(&recorded)).await;

    let resolved =
        resolve_worktree_path(&pool, thread_id, workspace.path(), &repo_root, None).await;
    assert_eq!(resolved, recorded, "a live foreign path must be reused");

    drop(foreign);

    let resolved =
        resolve_worktree_path(&pool, thread_id, workspace.path(), &repo_root, None).await;
    assert_eq!(
        resolved,
        deterministic_worktree_path(workspace.path(), thread_id),
        "a vanished foreign path must not be rebuilt"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stale_git_registration_does_not_revive_a_vanished_foreign_path() {
    use crate::engine::git_ops::git_cmd;

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_repo_tmp, repo_root) = make_test_repo().await;
    let workspace = tempfile::tempdir().unwrap();
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/unmounted";
    seed_session_started(&bus, thread_id, "sid-1", branch).await;

    let foreign = tempfile::tempdir().unwrap();
    let recorded = foreign.path().join("wt");
    let out = git_cmd(
        &["worktree", "add", recorded.to_str().unwrap(), "-b", branch],
        &repo_root,
    )
    .await
    .unwrap();
    assert!(
        out.status.success(),
        "worktree add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    emit_idled(&bus, thread_id, Some("sid-1"), Some(&recorded)).await;
    drop(foreign);

    let resolved =
        resolve_worktree_path(&pool, thread_id, workspace.path(), &repo_root, Some(branch)).await;
    assert_eq!(
        resolved,
        deterministic_worktree_path(workspace.path(), thread_id),
        "git still lists the vanished path until a prune, and it must not win"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn legacy_threads_resolve_via_git_worktree_list_fallback() {
    use crate::engine::git_ops::git_cmd;

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_repo_tmp, repo_root) = make_test_repo().await;
    let workspace = tempfile::tempdir().unwrap();
    let thread_id = Uuid::new_v4();
    let branch = "claude-code/legacy-feature";

    seed_session_started(&bus, thread_id, "sid-legacy", branch).await;

    emit_idled(&bus, thread_id, Some("sid-legacy"), None).await;

    let wt_tmp = tempfile::tempdir().unwrap();
    let wt_path = wt_tmp.path().join("legacy-wt");
    let out = git_cmd(
        &["worktree", "add", wt_path.to_str().unwrap(), "-b", branch],
        &repo_root,
    )
    .await
    .unwrap();
    assert!(
        out.status.success(),
        "worktree add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let resolved =
        resolve_worktree_path(&pool, thread_id, workspace.path(), &repo_root, Some(branch)).await;
    let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    assert_eq!(
        canon(&resolved),
        canon(&wt_path),
        "legacy thread with branch hint must resolve via git worktree list"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn legacy_thread_with_no_on_disk_worktree_falls_through_to_deterministic_path() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_repo_tmp, repo_root) = make_test_repo().await;
    let workspace = tempfile::tempdir().unwrap();
    let thread_id = Uuid::new_v4();

    seed_session_started(&bus, thread_id, "sid-stale", "claude-code/no-worktree").await;
    emit_idled(&bus, thread_id, Some("sid-stale"), None).await;

    let resolved = resolve_worktree_path(
        &pool,
        thread_id,
        workspace.path(),
        &repo_root,
        Some("claude-code/no-worktree"),
    )
    .await;
    let expected = deterministic_worktree_path(workspace.path(), thread_id);
    assert_eq!(
        resolved, expected,
        "must fall through to deterministic path when branch has no worktree on disk"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_latest_worktree_path_returns_none_for_legacy_events() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_session_started(&bus, thread_id, "sid-1", "claude-code/legacy").await;
    emit_idled(&bus, thread_id, Some("sid-1"), None).await;

    let workspace = tempfile::tempdir().unwrap();
    let path = lookup_latest_worktree_path(&pool, thread_id, workspace.path()).await;
    assert!(path.is_none(), "legacy idle must yield None");

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_latest_worktree_path_returns_recorded_value() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_session_started(&bus, thread_id, "sid-1", "claude-code/wt").await;
    let p = std::path::PathBuf::from("/some/wt/path");
    emit_idled(&bus, thread_id, Some("sid-1"), Some(&p)).await;

    let workspace = tempfile::tempdir().unwrap();
    let got = lookup_latest_worktree_path(&pool, thread_id, workspace.path()).await;
    assert_eq!(got, Some(p));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_latest_worktree_path_picks_most_recent_idle() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_session_started(&bus, thread_id, "sid-1", "claude-code/wt2").await;
    let earlier = std::path::PathBuf::from("/old/path");
    let later = std::path::PathBuf::from("/new/path");
    emit_idled(&bus, thread_id, Some("sid-1"), Some(&earlier)).await;
    emit_idled(&bus, thread_id, Some("sid-2"), Some(&later)).await;

    let workspace = tempfile::tempdir().unwrap();
    let got = lookup_latest_worktree_path(&pool, thread_id, workspace.path()).await;
    assert_eq!(got, Some(later));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn emit_idled_with_sha(
    bus: &EventBus,
    thread_id: Uuid,
    cc_session_id: Option<&str>,
    worktree_path: Option<&std::path::Path>,
    head_sha: Option<&str>,
) {
    emit(
        bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: false,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: cc_session_id.map(String::from),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: worktree_path.map(|p| p.to_string_lossy().into_owned()),
            worktree_head_sha: head_sha.map(String::from),
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;
}

#[tokio::test]
async fn idled_event_includes_worktree_head_sha() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let sha = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

    seed_session_started(&bus, thread_id, "sid-1", "claude-code/sha").await;
    emit_idled_with_sha(
        &bus,
        thread_id,
        Some("sid-1"),
        Some(std::path::Path::new("/some/wt")),
        Some(sha),
    )
    .await;

    let got = lookup_latest_worktree_head_sha(&pool, thread_id).await;
    assert_eq!(
        got.found(),
        Some(sha),
        "the SHA written to CodingAgentIdled must round-trip through the projection"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_latest_worktree_head_sha_answers_absent_for_legacy_events() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_session_started(&bus, thread_id, "sid-1", "claude-code/legacy-sha").await;
    emit_idled(&bus, thread_id, Some("sid-1"), None).await;

    let got = lookup_latest_worktree_head_sha(&pool, thread_id).await;
    assert_eq!(
        got,
        IdleAnchor::Absent,
        "a legacy idle carries no sha, and the lookup must say so positively"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn lookup_latest_worktree_head_sha_picks_most_recent_idle() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_session_started(&bus, thread_id, "sid-1", "claude-code/sha2").await;
    let earlier = "1111111111111111111111111111111111111111";
    let later = "2222222222222222222222222222222222222222";
    emit_idled_with_sha(&bus, thread_id, Some("sid-1"), None, Some(earlier)).await;
    emit_idled_with_sha(&bus, thread_id, Some("sid-2"), None, Some(later)).await;

    let got = lookup_latest_worktree_head_sha(&pool, thread_id).await;
    assert_eq!(
        got.found(),
        Some(later),
        "the most recent CodingAgentIdled must win"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn external_edits_produce_injected_note() {
    use crate::engine::git_ops::git_cmd;

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (_repo_tmp, repo_root) = make_test_repo().await;
    let thread_id = Uuid::new_v4();
    seed_session_started(&bus, thread_id, "sid-edits", "claude-code/edits").await;

    let _ = git_cmd(&["config", "user.email", "t@t"], &repo_root).await;
    let _ = git_cmd(&["config", "user.name", "t"], &repo_root).await;
    let head = git_cmd(&["rev-parse", "HEAD"], &repo_root).await.unwrap();
    let last_sha = String::from_utf8_lossy(&head.stdout).trim().to_string();
    emit_idled_with_sha(
        &bus,
        thread_id,
        Some("sid-edits"),
        Some(&repo_root),
        Some(&last_sha),
    )
    .await;

    tokio::fs::write(repo_root.join("user.txt"), "user did this")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo_root).await;
    let _ = git_cmd(&["commit", "-m", "user commit between turns"], &repo_root).await;

    let recorded_sha = lookup_latest_worktree_head_sha(&pool, thread_id).await;
    assert!(
        recorded_sha.found().is_some(),
        "test setup must record a SHA"
    );
    let note = super::super::external_edits::compute_external_edit_note(
        &repo_root,
        recorded_sha.found(),
        false,
    )
    .await
    .expect("non-empty diff against recorded SHA must produce a note");

    assert!(note.contains("user commit between turns"), "note: {}", note);
    assert!(note.starts_with("[Note from engine"));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn spawn_refuses_when_user_checked_out_different_branch() {
    use crate::engine::git_ops::git_cmd;

    let (_pool, _db_name) = setup_test_db().await;
    let (_repo_tmp, repo_root) = make_test_repo().await;

    let expected_branch = "claude-code/feature";
    let _ = git_cmd(&["checkout", "-b", expected_branch], &repo_root).await;

    let _ = git_cmd(&["checkout", "-b", "user-detour"], &repo_root).await;

    let err = super::super::external_edits::verify_branch(&repo_root, expected_branch)
        .await
        .expect_err("branch mismatch must refuse the spawn");
    assert_eq!(
        err,
        super::super::external_edits::BranchMismatch::OnOtherBranch {
            expected: expected_branch.to_string(),
            found: "user-detour".to_string(),
        }
    );
    let msg = format!("{}", err);
    assert!(msg.contains("user-detour"));
    assert!(msg.contains(expected_branch));
    assert!(msg.contains("Resolve manually"));

    _pool.close().await;
    teardown_test_db(&_db_name).await;
}

async fn spend_one_api_error_resume(bus: &EventBus, thread_id: Uuid) {
    emit(
        bus,
        thread_id,
        ThreadEvent::ContinuationRequested {
            reason: crate::engine::continuation_reason::AUTO_RESUME_AFTER_API_ERROR_REASON
                .to_string(),
        },
    )
    .await;
}

#[tokio::test]
async fn api_error_budget_counts_only_its_own_reason_and_thread() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let other_thread = Uuid::new_v4();
    let reason = crate::engine::continuation_reason::AUTO_RESUME_AFTER_API_ERROR_REASON;

    seed_session_started(&bus, thread_id, "sess-budget", "claude-code/budget").await;
    assert_eq!(
        api_error_auto_resumes_spent(&pool, thread_id, reason).await,
        0,
        "a thread that never dropped has its full budget"
    );

    emit(
        &bus,
        thread_id,
        ThreadEvent::ContinuationRequested {
            reason: crate::engine::continuation_reason::AUTO_RECOVERY_AFTER_HANG_REASON.to_string(),
        },
    )
    .await;
    seed_session_started(&bus, other_thread, "sess-other", "claude-code/other").await;
    spend_one_api_error_resume(&bus, other_thread).await;

    assert_eq!(
        api_error_auto_resumes_spent(&pool, thread_id, reason).await,
        0,
        "a hang recovery here and an API-drop resume on another thread spend nothing"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn api_error_budget_accumulates_then_resets_on_a_completed_turn() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let reason = crate::engine::continuation_reason::AUTO_RESUME_AFTER_API_ERROR_REASON;

    seed_session_started(&bus, thread_id, "sess-storm", "claude-code/storm").await;
    for expected in 1..=crate::engine::agent_session::lifecycle::MAX_API_ERROR_AUTO_RESUMES {
        spend_one_api_error_resume(&bus, thread_id).await;
        assert_eq!(
            api_error_auto_resumes_spent(&pool, thread_id, reason).await,
            expected,
            "consecutive drops must accumulate"
        );
    }
    assert!(
        !crate::engine::agent_session::lifecycle::auto_resume_after_api_error(
            &Some(
                crate::engine::agent_session::lifecycle::TerminalKind::Failed {
                    error: "API Error: Connection closed mid-response.".to_string(),
                    provider_error: None
                }
            ),
            api_error_auto_resumes_spent(&pool, thread_id, reason).await,
            false,
            false,
        ),
        "the exhausted budget must stop the next auto-resume"
    );

    emit(
        &bus,
        thread_id,
        ThreadEvent::ResponseGenerated {
            text: "done".into(),
            images: vec![],
            model: None,
            reasoning_effort: None,
        },
    )
    .await;
    assert_eq!(
        api_error_auto_resumes_spent(&pool, thread_id, reason).await,
        0,
        "a completed turn is real progress and restores the full budget"
    );

    spend_one_api_error_resume(&bus, thread_id).await;
    assert_eq!(
        api_error_auto_resumes_spent(&pool, thread_id, reason).await,
        1,
        "counting resumes from the reset point, not from the thread's start"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn api_error_budget_resets_on_a_new_user_message() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let reason = crate::engine::continuation_reason::AUTO_RESUME_AFTER_API_ERROR_REASON;

    seed_session_started(&bus, thread_id, "sess-msg", "claude-code/msg").await;
    spend_one_api_error_resume(&bus, thread_id).await;
    spend_one_api_error_resume(&bus, thread_id).await;
    assert_eq!(
        api_error_auto_resumes_spent(&pool, thread_id, reason).await,
        2
    );

    seed_session_started(&bus, thread_id, "sess-msg-2", "claude-code/msg").await;
    assert_eq!(
        api_error_auto_resumes_spent(&pool, thread_id, reason).await,
        0,
        "a follow-up from the user restores the budget"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn resume_sid_for_account_scopes_to_the_pin_and_falls_back_without_one() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    seed_session_started(&bus, thread_id, "sess-personal", "claude-code/acct").await;
    emit_settings_with_config_dir(
        &bus,
        thread_id,
        Some("sess-personal"),
        Some("/home/u/.claude-personal"),
    )
    .await;
    emit_settings_with_config_dir(&bus, thread_id, Some("sess-work"), Some("/home/u/.claude"))
        .await;

    assert_eq!(
        resume_sid_for_account(&pool, thread_id, Some("/home/u/.claude-personal")).await,
        Some("sess-personal".to_string()),
        "a pinned thread must not resume the globally-newest session"
    );
    assert_eq!(
        resume_sid_for_account(&pool, thread_id, None).await,
        Some("sess-work".to_string()),
        "a legacy thread with no pin takes the globally-newest session"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_failed_idle_anchor_query_answers_unknown_not_absent() {
    let (pool, db_name) = setup_test_db().await;
    let thread_id = Uuid::new_v4();
    let (probe_pool, probe_db) = (pool.clone(), db_name.clone());
    pool.close().await;

    let got = lookup_latest_worktree_head_sha(&probe_pool, thread_id).await;
    assert_eq!(
        got,
        IdleAnchor::Unknown,
        "an unanswered query must never read as a verified absent anchor"
    );

    teardown_test_db(&probe_db).await;
}

#[tokio::test]
async fn a_failed_pin_read_is_an_error_not_no_pin() {
    let (pool, db_name) = setup_test_db().await;
    let thread_id = Uuid::new_v4();
    pool.close().await;

    assert!(
        lookup_pinned_cc_config_dir(&pool, thread_id).await.is_err(),
        "reading a failure as no pin would move the thread to the live account"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_failed_budget_count_reads_as_spent() {
    let (pool, db_name) = setup_test_db().await;
    let thread_id = Uuid::new_v4();
    pool.close().await;

    let spent = api_error_auto_resumes_spent(
        &pool,
        thread_id,
        crate::engine::continuation_reason::AUTO_RESUME_AFTER_API_ERROR_REASON,
    )
    .await;
    assert_eq!(
        spent,
        crate::engine::agent_session::lifecycle::MAX_API_ERROR_AUTO_RESUMES,
        "an unknown count must not authorize another spawn"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn prior_change_flags_read_each_half_from_the_surface_that_owns_it() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();

    seed_session_started(&bus, thread_id, "sess-1", "claude-code/flags").await;
    emit(
        &bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: false,
            is_external_repo: false,
            requires_restart: true,
            cc_session_id: Some("sess-1".into()),
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;
    assert_eq!(
        lookup_prior_change_flags(&pool, thread_id).await,
        (false, true),
        "requires_restart comes from the newest turn-closer payload"
    );

    sqlx::query(&format!(
        "UPDATE thread_summaries SET {} WHERE thread_id = $1",
        crate::engine::event_bus::branch_work_sql("TRUE")
    ))
    .bind(thread_id)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        lookup_prior_change_flags(&pool, thread_id).await,
        (true, true),
        "has_changes comes from the change state, with no idle event saying so"
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_open_change_branch_wins_over_a_caller_supplied_session_branch() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let session_branch = "claude-code/session";
    let change_branch = "claude-code/open-change";

    seed_session_started(&bus, thread_id, "sess-1", session_branch).await;
    seed_pending_change(&bus, thread_id, change_branch).await;

    let (sid, branch) = resolve_resume_context(
        &pool,
        bus.changes_projection(),
        thread_id,
        Some("caller-sid".to_string()),
        None,
        false,
    )
    .await;
    assert_eq!(sid, Some("caller-sid".to_string()));
    assert_eq!(branch, Some(change_branch.to_string()));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

mod run_resume {
    use super::*;
    use crate::engine::agent_session::continuity::resolve_session_continuity;
    use crate::engine::agent_session::spawn::ResumeAttempt;
    use crate::engine::handoff_sql::pending_handoff_threads_sql;
    use crate::engine::pending_handoff::pending_handoff;
    use crate::runtime::CodingAgent;

    fn handed_off(coding_agent: CodingAgent) -> ThreadEvent {
        ThreadEvent::SessionHandedOff {
            plan_path: None,
            cause: None,
            starts: crate::engine::thread_events::SessionStart::AfterThisTurn,
            crossing: None,
            opening: crate::engine::thread_events::HandoffOpening::Narrative,
            message: "A fresh session starts here.".into(),
            checkpoint: Some("pre-harden".into()),
            progress: None,
            coding_agent,
            coding_agent_model: None,
            reasoning_effort: None,
            request: None,
        }
    }

    fn session_started(
        coding_agent: CodingAgent,
        continuity: Option<crate::engine::thread_events::SessionContinuity>,
    ) -> ThreadEvent {
        ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent,
            session_id: String::new(),
            branch: "lane/batch".into(),
            repo_id: None,
            coding_agent_kind: Default::default(),
            coding_agent_folder: String::new(),
            app_id: None,
            integrated: false,
            fork_sha: None,
            review: None,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity,
        }
    }

    async fn resolve(bus: &EventBus, thread_id: Uuid, kind: RunKind) -> RunResume {
        resolve_run_resume(
            bus.pool(),
            bus.changes_projection(),
            thread_id,
            kind,
            Some("old-session".into()),
            None,
            RunStart {
                carried_event_ids: &[],
                coding_agent: CodingAgent::ClaudeCode,
            },
        )
        .await
        .unwrap()
    }

    async fn in_boot_sweep(pool: &sqlx::PgPool, thread_id: Uuid) -> bool {
        let pending: Vec<Uuid> = sqlx::query_scalar(&pending_handoff_threads_sql())
            .fetch_all(pool)
            .await
            .unwrap();
        pending.contains(&thread_id)
    }

    #[tokio::test]
    async fn a_lane_run_starts_the_pending_handoff_fresh_on_either_backend() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        for coding_agent in [
            CodingAgent::ClaudeCode,
            CodingAgent::Codex,
            CodingAgent::Pi,
            CodingAgent::Copilot,
        ] {
            let thread_id = Uuid::new_v4();
            seed_session_started(&bus, thread_id, "old-session", "lane/batch").await;
            emit(&bus, thread_id, handed_off(coding_agent)).await;

            let resume = resolve(&bus, thread_id, RunKind::Lane).await;
            let handoff = resume
                .pending_handoff
                .clone()
                .expect("a lane run reads the pending handoff");
            assert_eq!(handoff.coding_agent, coding_agent);
            assert_eq!(resume.session_id, None, "a successor session never resumes");
            assert!(resume.records_continuity(RunKind::Lane));
            let continuity = resolve_session_continuity(
                &pool,
                thread_id,
                ResumeAttempt::NotAttempted,
                false,
                resume.blocking_policy.is_some(),
                resume.pending_handoff.as_ref(),
            )
            .await;
            assert_eq!(continuity, Some(handoff.continuity()));

            emit(&bus, thread_id, session_started(coding_agent, continuity)).await;
            assert_eq!(pending_handoff(&pool, thread_id).await.unwrap(), None);
            assert!(!in_boot_sweep(&pool, thread_id).await);
        }
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn replaying_a_failed_successor_never_resumes_its_predecessor() {
        replay_a_failed_successor(serde_json::json!({"type":"MessageReceived", "text":"Fresh start", "mode":"engine", "origin":{"kind":"engine","reason":{"kind":"successor_session"}}})).await;
    }

    #[tokio::test]
    async fn replaying_a_successor_a_user_started_keeps_its_handoff() {
        replay_a_failed_successor(serde_json::json!({"type":"MessageReceived", "text":"Fresh start", "mode":"human", "origin":{"kind":"device","device_id":"test-device"}})).await;
    }

    #[tokio::test]
    async fn retrying_a_later_message_never_revives_a_failed_handoff() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        seed_session_started(&bus, thread_id, "old-session", "lane/batch").await;
        emit(&bus, thread_id, handed_off(CodingAgent::ClaudeCode)).await;
        let later = Uuid::new_v4();
        for event in [
            serde_json::json!({"type":"MessageReceived", "text":"Fresh start", "mode":"human", "origin":{"kind":"device","device_id":"test-device"}}),
            serde_json::json!({"type":"ResponseFailed", "error":"no binary", "agent_exit":{"stage":"startup"}}),
            serde_json::json!({"type":"MessageReceived", "text":"Carry on", "mode":"human", "origin":{"kind":"device","device_id":"test-device"}}),
            serde_json::json!({"type":"ResponseGenerated", "text":"Done"}),
        ] {
            emit(&bus, thread_id, serde_json::from_value(event).unwrap()).await;
        }
        bus.emit(BusEvent::Thread {
            thread_id,
            event: serde_json::from_value(serde_json::json!({"type":"MessageReceived", "text":"One more", "mode":"human", "origin":{"kind":"device","device_id":"test-device"}})).unwrap(),
            meta: EventMeta { event_id: Some(later), ..EventMeta::NONE },
        })
        .await
        .unwrap();
        emit(
            &bus,
            thread_id,
            serde_json::from_value(serde_json::json!({"type":"ResponseFailed", "error":"no binary", "agent_exit":{"stage":"startup"}})).unwrap(),
        )
        .await;
        let resume = resolve_run_resume(
            &pool,
            bus.changes_projection(),
            thread_id,
            RunKind::Lane,
            Some("old-session".into()),
            None,
            RunStart {
                carried_event_ids: &[later],
                coding_agent: CodingAgent::ClaudeCode,
            },
        )
        .await
        .unwrap();
        assert!(resume.pending_handoff.is_none());
        assert_eq!(resume.session_id.as_deref(), Some("old-session"));
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_retry_on_another_backend_never_takes_the_failed_handoff() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        seed_session_started(&bus, thread_id, "old-session", "lane/batch").await;
        emit(&bus, thread_id, handed_off(CodingAgent::Codex)).await;
        let opening = Uuid::new_v4();
        bus.emit(BusEvent::Thread {
            thread_id,
            event: serde_json::from_value(serde_json::json!({"type":"MessageReceived", "text":"Fresh start", "mode":"human", "origin":{"kind":"device","device_id":"test-device"}})).unwrap(),
            meta: EventMeta { event_id: Some(opening), ..EventMeta::NONE },
        })
        .await
        .unwrap();
        emit(
            &bus,
            thread_id,
            serde_json::from_value(serde_json::json!({"type":"ResponseFailed", "error":"no binary", "agent_exit":{"stage":"startup"}})).unwrap(),
        )
        .await;
        let carried = [opening];
        let retry = |coding_agent| {
            resolve_run_resume(
                &pool,
                bus.changes_projection(),
                thread_id,
                RunKind::Lane,
                Some("old-session".into()),
                None,
                RunStart {
                    carried_event_ids: &carried,
                    coding_agent,
                },
            )
        };
        assert!(retry(CodingAgent::ClaudeCode)
            .await
            .unwrap()
            .pending_handoff
            .is_none());
        assert!(retry(CodingAgent::Codex)
            .await
            .unwrap()
            .pending_handoff
            .is_some());
        pool.close().await;
        teardown_test_db(&db).await;
    }

    async fn replay_a_failed_successor(opening: serde_json::Value) {
        use lucidos_engine::engine::undelivered_input::resume_input;
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        seed_session_started(&bus, thread_id, "old-session", "lane/batch").await;
        emit(
            &bus,
            thread_id,
            ThreadEvent::CodingAgentTextStreamed {
                text: "Handing off".into(),
                parent_tool_use_id: None,
                progress_note: false,
                coding_agent: CodingAgent::ClaudeCode,
            },
        )
        .await;
        emit(
            &bus,
            thread_id,
            serde_json::from_value(serde_json::json!({"type":"ResponseGenerated", "text":"Done"}))
                .unwrap(),
        )
        .await;
        emit(&bus, thread_id, handed_off(CodingAgent::ClaudeCode)).await;
        for event in [
            opening,
            serde_json::json!({"type":"ResponseFailed", "error":"no binary", "agent_exit":{"stage":"startup"}}),
        ] {
            emit(&bus, thread_id, serde_json::from_value(event).unwrap()).await;
        }
        assert!(pending_handoff(&pool, thread_id).await.unwrap().is_none());
        let input = resume_input(&pool, thread_id, Some("user_clicked_continue"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(input.text, "Fresh start");
        for kind in [RunKind::Lane, RunKind::Ordinary] {
            let resume = resolve_run_resume(
                &pool,
                bus.changes_projection(),
                thread_id,
                kind,
                Some("old-session".into()),
                None,
                RunStart {
                    carried_event_ids: &input.event_ids,
                    coding_agent: CodingAgent::ClaudeCode,
                },
            )
            .await
            .unwrap();
            assert_eq!(resume.session_id, None);
            assert_eq!(
                resume.pending_handoff.map(|h| h.message).as_deref(),
                Some("A fresh session starts here."),
                "the retry opens with the handoff, as the failed start would have"
            );
        }
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_lane_run_without_a_handoff_keeps_the_callers_session() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        seed_session_started(&bus, thread_id, "old-session", "lane/batch").await;

        let resume = resolve(&bus, thread_id, RunKind::Lane).await;
        assert_eq!(resume.pending_handoff, None);
        assert_eq!(resume.session_id.as_deref(), Some("old-session"));
        assert_eq!(resume.branch, None, "the lane owns its worktree");
        assert!(!resume.records_continuity(RunKind::Lane));
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_resolution_run_never_consumes_the_handoff() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        seed_session_started(&bus, thread_id, "old-session", "claude-code/x").await;
        emit(&bus, thread_id, handed_off(CodingAgent::ClaudeCode)).await;

        let resume = resolve(&bus, thread_id, RunKind::Resolution).await;
        assert_eq!(resume.pending_handoff, None);
        assert_eq!(resume.session_id.as_deref(), Some("old-session"));
        assert!(!resume.records_continuity(RunKind::Resolution));
        assert!(pending_handoff(&pool, thread_id).await.unwrap().is_some());
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_copilot_session_preserves_its_deterministic_session_id_across_restart_recovery() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        let deterministic_id = format!("lucidos-copilot-{thread_id}");
        emit(
            &bus,
            thread_id,
            ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "fix the bug".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: ActorMode::Human,
                model: Some("fusion".into()),
                reasoning_effort: Some("high".into()),
                origin: None,
            },
        )
        .await;
        emit(
            &bus,
            thread_id,
            ThreadEvent::SessionStarted {
                sandbox: None,
                coding_agent: CodingAgent::Copilot,
                session_id: deterministic_id.clone(),
                branch: "copilot/fix".into(),
                repo_id: None,
                coding_agent_kind: Default::default(),
                coding_agent_folder: String::new(),
                app_id: None,
                integrated: false,
                fork_sha: None,
                review: None,
                auto_compact_window: None,
                auto_compact_arm: None,
                continuity: None,
            },
        )
        .await;

        emit(
            &bus,
            thread_id,
            ThreadEvent::CodingAgentIdled {
                has_changes: false,
                is_external_repo: false,
                requires_restart: false,
                cc_session_id: Some(deterministic_id.clone()),
                coding_agent: CodingAgent::Copilot,
                reason: None,
                worktree_path: None,
                worktree_head_sha: None,
                bg_bash_pending: false,
                turn_end: None,
            },
        )
        .await;

        let resume = resolve_run_resume(
            bus.pool(),
            bus.changes_projection(),
            thread_id,
            RunKind::Ordinary,
            None,
            None,
            RunStart {
                carried_event_ids: &[],
                coding_agent: CodingAgent::ClaudeCode,
            },
        )
        .await
        .unwrap();
        assert_eq!(resume.pending_handoff, None);
        assert_eq!(
            resume.session_id.as_deref(),
            Some(deterministic_id.as_str())
        );
        assert_eq!(resume.branch.as_deref(), Some("copilot/fix"));
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn the_handoff_read_waits_for_the_handoff_lock() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        seed_session_started(&bus, thread_id, "old-session", "claude-code/x").await;

        let held = crate::engine::handoff_state::lock_handoff(&pool, thread_id)
            .await
            .unwrap();
        let blocked = tokio::time::timeout(
            std::time::Duration::from_millis(300),
            resolve_run_resume(
                &pool,
                bus.changes_projection(),
                thread_id,
                RunKind::Ordinary,
                None,
                None,
                RunStart {
                    carried_event_ids: &[],
                    coding_agent: CodingAgent::ClaudeCode,
                },
            ),
        )
        .await;
        assert!(
            blocked.is_err(),
            "the run must wait while another claim holds the handoff lock"
        );

        held.commit().await.unwrap();
        let resume = resolve(&bus, thread_id, RunKind::Ordinary).await;
        assert_eq!(resume.pending_handoff, None);

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}
