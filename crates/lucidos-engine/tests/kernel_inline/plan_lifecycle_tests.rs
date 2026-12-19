pub use super::*;

mod tests {
    use super::*;
    use crate::test_support::{seed_coding_thread, setup_test_db, teardown_test_db};

    async fn git(repo: &std::path::Path, args: &[&str]) {
        let out = super::super::git_ops::git_cmd(args, repo).await.unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    async fn repository() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-b", "work"]).await;
        git(repo.path(), &["config", "user.name", "Test User"]).await;
        git(repo.path(), &["config", "user.email", "test@example.com"]).await;
        tokio::fs::create_dir_all(repo.path().join("docs/plans"))
            .await
            .unwrap();
        tokio::fs::write(repo.path().join("docs/plans/plan.md"), "The plan")
            .await
            .unwrap();
        git(repo.path(), &["add", "."]).await;
        git(repo.path(), &["commit", "-m", "docs: add plan"]).await;
        repo
    }

    async fn propose_test_plan(
        bus: &EventBus,
        thread: Uuid,
        repo: &std::path::Path,
        kind: PlanKind,
    ) {
        propose(
            bus,
            thread,
            repo,
            "work",
            "docs/plans/plan.md",
            "head",
            None,
            kind,
        )
        .await
        .unwrap();
    }

    async fn say(bus: &EventBus, thread: Uuid, text: &str) {
        bus.emit(BusEvent::Thread {
            thread_id: thread,
            event: crate::test_support::message_received(text),
            meta: EventMeta::with_actor(Some(super::super::thread_events::MessageOrigin::Device {
                device_id: "test-device".into(),
            })),
        })
        .await
        .unwrap()
        .expect("user message");
    }

    #[tokio::test]
    async fn implementation_approval_is_reused_only_for_its_tree_repo_and_version() {
        use super::super::git_ops::{
            consume_plan_marker, plan_marker_state, PlanMarkerKind, PlanMarkerState,
        };
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let owner = seed_coding_thread(&bus, None).await;
        let child = seed_coding_thread(&bus, Some(owner)).await;
        let sibling = seed_coding_thread(&bus, Some(owner)).await;
        let unrelated = seed_coding_thread(&bus, None).await;
        let repo = repository().await;
        let other_repo = repository().await;
        let path = "docs/plans/plan.md";
        tokio::fs::write(
            repo.path().join(path),
            "- **Status**: Proposed  \r\nPlan text\n- **Status**: Proposed\n",
        )
        .await
        .unwrap();
        git(repo.path(), &["commit", "-am", "docs: add plan status"]).await;
        propose_test_plan(&bus, owner, repo.path(), PlanKind::Implementation).await;
        say(&bus, owner, "approve").await;
        approve(&bus, owner, repo.path(), "work", false)
            .await
            .unwrap()
            .unwrap();
        git(repo.path(), &["branch", "-m", "work", "moved"]).await;
        assert_eq!(
            plan_marker_state(&pool, repo.path(), "work").await,
            PlanMarkerState::Unreadable
        );
        git(repo.path(), &["branch", "-m", "moved", "work"]).await;
        let origin: Uuid = sqlx::query_scalar(
            "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'PlanApproved'",
        )
        .bind(owner)
        .fetch_one(&pool)
        .await
        .unwrap();

        tokio::fs::write(
            repo.path().join(path),
            "- **Status**: Approved  \r\nPlan text\n- **Status**: Proposed\n",
        )
        .await
        .unwrap();
        git(repo.path(), &["commit", "-am", "docs: flip plan status"]).await;
        assert_eq!(
            plan_marker_state(&pool, repo.path(), "work").await,
            PlanMarkerState::Present(PlanMarkerKind::Planned)
        );
        git(repo.path(), &["branch", "child"]).await;
        consume_plan_marker(&pool, repo.path(), "work").await;
        assert_eq!(
            plan_marker_state(&pool, repo.path(), "work").await,
            PlanMarkerState::Missing
        );
        for (thread, branch) in [(child, "child"), (sibling, "work")] {
            assert!(propose(
                &bus,
                thread,
                repo.path(),
                branch,
                path,
                "head",
                None,
                PlanKind::Implementation
            )
            .await
            .unwrap());
            assert_eq!(
                plan_marker_state(&pool, repo.path(), branch).await,
                PlanMarkerState::Present(PlanMarkerKind::Planned)
            );
            let inherited: String = sqlx::query_scalar(
                "SELECT payload->>'inherited_from_event_id' FROM events WHERE thread_id = $1 AND event_type = 'PlanApproved'",
            ).bind(thread).fetch_one(&pool).await.unwrap();
            assert_eq!(inherited, origin.to_string());
        }

        tokio::fs::copy(repo.path().join(path), other_repo.path().join(path))
            .await
            .unwrap();
        git(other_repo.path(), &["commit", "-am", "docs: copy plan"]).await;
        assert!(!propose(
            &bus,
            child,
            other_repo.path(),
            "work",
            path,
            "head",
            None,
            PlanKind::Implementation
        )
        .await
        .unwrap());
        tokio::fs::write(
            repo.path().join(path),
            "- **Status**: Approved\nChanged text\n",
        )
        .await
        .unwrap();
        git(repo.path(), &["commit", "-am", "docs: change plan body"]).await;
        assert_eq!(
            plan_marker_state(&pool, repo.path(), "work").await,
            PlanMarkerState::Changed
        );
        git(repo.path(), &["restore", "--source", "HEAD^", "--", path]).await;
        git(
            repo.path(),
            &["commit", "-am", "docs: restore approved plan"],
        )
        .await;
        assert_eq!(
            plan_marker_state(&pool, repo.path(), "work").await,
            PlanMarkerState::Present(PlanMarkerKind::Planned)
        );
        assert!(!propose(
            &bus,
            unrelated,
            repo.path(),
            "work",
            path,
            "head",
            None,
            PlanKind::Implementation
        )
        .await
        .unwrap());
        git(repo.path(), &["revert", "--no-edit", "HEAD"]).await;
        assert!(!propose(
            &bus,
            child,
            repo.path(),
            "work",
            path,
            "head",
            None,
            PlanKind::Implementation
        )
        .await
        .unwrap());
        say(&bus, child, "for later").await;
        approve(&bus, child, repo.path(), "work", true)
            .await
            .unwrap()
            .unwrap();
        assert!(!propose(
            &bus,
            sibling,
            repo.path(),
            "work",
            path,
            "head",
            None,
            PlanKind::Implementation
        )
        .await
        .unwrap());
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_child_inherits_an_approved_marker_before_its_first_session() {
        use super::super::git_ops::{
            carry_child_planned, plan_marker_state, PlanMarkerKind, PlanMarkerState,
        };
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let parent = seed_coding_thread(&bus, None).await;
        let child = seed_coding_thread(&bus, Some(parent)).await;
        let repo = repository().await;
        let path = "docs/plans/plan.md";
        git(repo.path(), &["switch", "-c", "child"]).await;
        git(repo.path(), &["rm", path]).await;
        git(
            repo.path(),
            &["commit", "-m", "chore: start from base without plan"],
        )
        .await;
        git(repo.path(), &["switch", "work"]).await;
        let start_parent = |folder: &std::path::Path| BusEvent::Thread {
            thread_id: parent,
            event: ThreadEvent::SessionStarted {
                sandbox: None,
                coding_agent: crate::runtime::CodingAgent::ClaudeCode,
                session_id: Uuid::new_v4().to_string(),
                branch: "work".into(),
                repo_id: None,
                coding_agent_kind: Default::default(),
                coding_agent_folder: folder.to_string_lossy().into_owned(),
                app_id: None,
                integrated: false,
                fork_sha: None,
                review: None,
                auto_compact_window: None,
                auto_compact_arm: None,
                continuity: None,
            },
            meta: EventMeta {
                channel: Some(super::super::thread_events::EventChannel::CodingAgent),
                ..EventMeta::NONE
            },
        };
        bus.emit(start_parent(repo.path())).await.unwrap();
        propose_test_plan(&bus, parent, repo.path(), PlanKind::Implementation).await;
        carry_child_planned(&pool, repo.path(), child, "child")
            .await
            .unwrap();
        assert_eq!(
            plan_marker_state(&pool, repo.path(), "child").await,
            PlanMarkerState::Missing
        );
        say(&bus, parent, "approve").await;
        approve(&bus, parent, repo.path(), "work", false)
            .await
            .unwrap()
            .unwrap();
        let other_repo = repository().await;
        bus.emit(start_parent(other_repo.path())).await.unwrap();
        carry_child_planned(&pool, repo.path(), child, "child")
            .await
            .unwrap();
        assert_eq!(
            plan_marker_state(&pool, repo.path(), "child").await,
            PlanMarkerState::Missing
        );
        bus.emit(start_parent(repo.path())).await.unwrap();
        carry_child_planned(&pool, repo.path(), child, "child")
            .await
            .unwrap();
        assert_eq!(
            plan_marker_state(&pool, repo.path(), "child").await,
            PlanMarkerState::Present(PlanMarkerKind::Planned)
        );
        git(repo.path(), &["switch", "child"]).await;
        tokio::fs::create_dir_all(repo.path().join("docs/plans"))
            .await
            .unwrap();
        tokio::fs::write(repo.path().join(path), "Edited plan on child branch")
            .await
            .unwrap();
        git(repo.path(), &["add", path]).await;
        git(repo.path(), &["commit", "-m", "docs: revise carried plan"]).await;
        assert_eq!(
            plan_marker_state(&pool, repo.path(), "child").await,
            PlanMarkerState::Changed
        );
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn approval_checks_the_markers_own_proposal_revision() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let first = repository().await;
        let second = repository().await;
        tokio::fs::write(second.path().join("docs/plans/plan.md"), "Another plan")
            .await
            .unwrap();
        git(second.path(), &["commit", "-am", "docs: revise plan"]).await;
        propose_test_plan(&bus, thread, first.path(), PlanKind::Implementation).await;
        propose_test_plan(&bus, thread, second.path(), PlanKind::Implementation).await;
        say(&bus, thread, "approve").await;
        assert!(approve(&bus, thread, first.path(), "work", false)
            .await
            .unwrap()
            .is_some());
        tokio::fs::write(second.path().join("docs/plans/plan.md"), "Changed plan")
            .await
            .unwrap();
        git(second.path(), &["commit", "-am", "docs: change plan"]).await;
        assert!(matches!(
            approve(&bus, thread, second.path(), "work", false).await,
            Err(crate::engine::git_ops::PlanApprovalError::PlanChanged)
        ));
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_direct_variant_pick_approves_its_revised_committed_blob() {
        use super::super::thread_events::{AnswerKind, MessageOrigin};
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let repo = repository().await;
        propose_test_plan(&bus, thread, repo.path(), PlanKind::Implementation).await;
        let tool = "plan-variant";
        let input = serde_json::json!({"questions":[{"question":"Approve?", "options":[{"label":"Approve"},{"label":"Frontend only"}]}]});
        let question = crate::engine::question_parsing::parse_ask_user_question_inputs(&input)
            .unwrap()
            .remove(0);
        let option_id = question.options[1].id.clone();
        bus.emit(BusEvent::Thread {
            thread_id: thread,
            event: ThreadEvent::UserQuestionAsked {
                tool_use_id: tool.into(),
                batch: None,
                cc_session_id: String::new(),
                options: question.options,
                question: question.question,
                worktree_path: None,
                multi_select: false,
                owner_approval: None,
                permission_request: None,
                prepared_card: None,
                hook_input: None,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap();
        bus.emit(BusEvent::Thread {
            thread_id: thread,
            event: ThreadEvent::UserQuestionAnswered {
                compose: None,
                tool_use_id: tool.into(),
                quiet: false,
                answer: AnswerKind::Selected { option_id },
            },
            meta: EventMeta::with_actor(Some(MessageOrigin::Device {
                device_id: "test-device".into(),
            })),
        })
        .await
        .unwrap();
        tokio::fs::write(repo.path().join("docs/plans/plan.md"), "Frontend only")
            .await
            .unwrap();
        git(
            repo.path(),
            &["commit", "-am", "docs: select frontend variant"],
        )
        .await;
        let revision = plan_blob(repo.path(), "work", "docs/plans/plan.md")
            .await
            .unwrap();
        assert!(approve(&bus, thread, repo.path(), "work", false)
            .await
            .unwrap()
            .is_some());
        let approved: String = sqlx::query_scalar(
            "SELECT payload->>'plan_sha' FROM events WHERE thread_id = $1 AND event_type = 'PlanApproved'",
        ).bind(thread).fetch_one(&pool).await.unwrap();
        assert_eq!(approved, revision);
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn approval_refuses_another_threads_modern_proposal() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let owner = seed_coding_thread(&bus, None).await;
        let other = seed_coding_thread(&bus, None).await;
        let repo = repository().await;
        propose_test_plan(&bus, owner, repo.path(), PlanKind::Implementation).await;
        say(&bus, other, "approve").await;
        assert!(matches!(
            approve(&bus, other, repo.path(), "work", false).await,
            Err(crate::engine::git_ops::PlanApprovalError::PlanChanged)
        ));
        tokio::fs::write(repo.path().join("docs/plans/plan.md"), "Changed plan")
            .await
            .unwrap();
        git(repo.path(), &["commit", "-am", "docs: change plan"]).await;
        assert!(matches!(
            approve(&bus, other, repo.path(), "work", false).await,
            Err(crate::engine::git_ops::PlanApprovalError::PlanChanged)
        ));
        let state: String =
            sqlx::query_scalar("SELECT state FROM planned_branches WHERE branch_name = 'work'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, "proposed");
        let approvals: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'PlanApproved'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(approvals, 0, "a foreign caller cannot attest any revision");
        tokio::fs::write(repo.path().join("docs/plans/plan.md"), "The plan")
            .await
            .unwrap();
        git(
            repo.path(),
            &["commit", "-am", "docs: restore proposed plan"],
        )
        .await;
        say(&bus, owner, "approve").await;
        assert!(approve(&bus, owner, repo.path(), "work", false)
            .await
            .unwrap()
            .is_some());
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn approval_accepts_a_threadless_legacy_marker() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let repo = repository().await;
        crate::engine::git_ops::record_planned(
            &pool,
            repo.path(),
            "work",
            crate::engine::git_ops::PlanMarkerKind::Proposed,
            Some("docs/plans/plan.md"),
            None,
            &[],
            "head",
        )
        .await
        .unwrap();
        say(&bus, thread, "approve").await;
        assert!(approve(&bus, thread, repo.path(), "work", false)
            .await
            .unwrap()
            .is_some());
        let proposals: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'PlanProposed'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(proposals, 0, "legacy approval needs no fabricated proposal");
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn batch_binding_scopes_same_branch_to_repository_and_refuses_legacy_ambiguity() {
        use crate::engine::git_ops::{canonical_repo_root, proposed_plan_binding};
        use crate::runtime::CodingAgent;
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let first = repository().await;
        let second = repository().await;
        let thread = seed_coding_thread(&bus, None).await;
        let other = seed_coding_thread(&bus, None).await;
        propose_test_plan(&bus, thread, first.path(), PlanKind::Implementation).await;
        propose_test_plan(&bus, other, second.path(), PlanKind::Implementation).await;
        for (folder, expected) in [
            (
                first.path().to_string_lossy().to_string(),
                Some(first.path()),
            ),
            (
                second.path().to_string_lossy().to_string(),
                Some(second.path()),
            ),
            (String::new(), None),
        ] {
            bus.emit(BusEvent::Thread {
                thread_id: thread,
                event: ThreadEvent::SessionStarted {
                    sandbox: None,
                    coding_agent: CodingAgent::Codex,
                    session_id: Uuid::new_v4().to_string(),
                    branch: "work".into(),
                    repo_id: None,
                    coding_agent_kind: Default::default(),
                    coding_agent_folder: folder,
                    app_id: None,
                    integrated: false,
                    fork_sha: None,
                    review: None,
                    auto_compact_window: None,
                    auto_compact_arm: None,
                    continuity: None,
                },
                meta: EventMeta {
                    channel: Some(crate::engine::thread_events::EventChannel::CodingAgent),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
            let binding = proposed_plan_binding(&pool, thread).await;
            if let Some(repo) = expected {
                assert_eq!(
                    binding.unwrap().unwrap().repo_root,
                    canonical_repo_root(repo)
                );
            } else {
                assert!(binding.unwrap_err().contains("multiple plan markers"));
            }
        }
        sqlx::query("DELETE FROM planned_branches WHERE repo_root = $1")
            .bind(canonical_repo_root(second.path()))
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            proposed_plan_binding(&pool, thread)
                .await
                .unwrap()
                .unwrap()
                .repo_root,
            canonical_repo_root(first.path())
        );
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn proposals_bind_git_blobs_and_remarking_records_a_new_proposal() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let repo = repository().await;
        propose_test_plan(&bus, thread, repo.path(), PlanKind::Design).await;
        propose_test_plan(&bus, thread, repo.path(), PlanKind::Design).await;
        let shas: Vec<String> = sqlx::query_scalar("SELECT payload->>'plan_sha' FROM events WHERE thread_id = $1 AND event_type = 'PlanProposed'")
            .bind(thread).fetch_all(&pool).await.unwrap();
        let expected = plan_blob(repo.path(), "work", "docs/plans/plan.md")
            .await
            .unwrap();
        assert_eq!(shas, [expected.clone(), expected]);
        let marker: (String, String) = sqlx::query_as("SELECT state, kind FROM planned_branches")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(marker, ("proposed".into(), "design".into()));
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn failed_marker_mutation_rolls_back_the_event() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let error = bus.emit_with_mutation(thread, ThreadEvent::PlanStarted { kind: PlanKind::Design }, |conn| Box::pin(async move {
            sqlx::query("INSERT INTO planned_branches (repo_root, branch_name, state, head_sha, planned_at) VALUES ('/test', 'work', 'proposed', 'head', NOW())").execute(&mut *conn).await?;
            Err(sqlx::Error::Protocol("injected failure after marker write".into()))
        })).await.unwrap_err();
        assert!(error.to_string().contains("injected failure"));
        let events: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'PlanStarted'",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await
        .unwrap();
        let markers: i64 = sqlx::query_scalar("SELECT count(*) FROM planned_branches")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!((events, markers), (0, 0));
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn refused_proposal_never_writes_a_marker() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let repo = repository().await;
        crate::test_support::refuse_event_type(&pool, "PlanProposed").await;
        assert!(propose(
            &bus,
            thread,
            repo.path(),
            "work",
            "docs/plans/plan.md",
            "head",
            None,
            PlanKind::Design
        )
        .await
        .is_err());
        let markers: i64 = sqlx::query_scalar("SELECT count(*) FROM planned_branches")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(markers, 0);
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn refused_approval_leaves_the_marker_proposed() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let repo = repository().await;
        propose_test_plan(&bus, thread, repo.path(), PlanKind::Implementation).await;
        say(&bus, thread, "approve").await;
        crate::test_support::refuse_event_type(&pool, "PlanApproved").await;
        assert!(approve(&bus, thread, repo.path(), "work", false)
            .await
            .is_err());
        let state: String = sqlx::query_scalar("SELECT state FROM planned_branches")
            .fetch_one(&pool)
            .await
            .unwrap();
        let facts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'PlanApproved'",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(state, "proposed");
        assert_eq!(facts, 0);
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn concurrent_approval_records_one_scoped_fact_and_rejects_changed_blobs() {
        for (kind, later, reply, scope) in [
            (PlanKind::Design, false, "approve design", "plan-only"),
            (PlanKind::Implementation, true, "for later", "plan-only"),
            (PlanKind::Implementation, false, "approve", "implement"),
        ] {
            let (pool, db) = setup_test_db().await;
            let (bus, _callbacks) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            let repo = repository().await;
            propose_test_plan(&bus, thread, repo.path(), kind).await;
            say(&bus, thread, reply).await;
            let (a, b) = tokio::join!(
                approve(&bus, thread, repo.path(), "work", later),
                approve(&bus, thread, repo.path(), "work", later)
            );
            assert_eq!(
                usize::from(a.unwrap().is_some()) + usize::from(b.unwrap().is_some()),
                1
            );
            let scopes: Vec<String> = sqlx::query_scalar("SELECT payload->>'scope' FROM events WHERE thread_id = $1 AND event_type = 'PlanApproved'").bind(thread).fetch_all(&pool).await.unwrap();
            assert_eq!(scopes, [scope]);
            let branch: String = sqlx::query_scalar("SELECT payload->>'branch_name' FROM events WHERE thread_id = $1 AND event_type = 'PlanApproved'")
                .bind(thread).fetch_one(&pool).await.unwrap();
            assert_eq!(branch, "work");
            sqlx::query("DELETE FROM planned_branches")
                .execute(&pool)
                .await
                .unwrap();
            let historical = ThreadEvent::PlanApproved {
                kind: kind.into(),
                branch_name: None,
                plan_path: "docs/plans/plan.md".into(),
                plan_sha: plan_blob(repo.path(), "work", "docs/plans/plan.md")
                    .await
                    .unwrap(),
                scope: if scope == "implement" {
                    super::super::thread_events::PlanScope::Implement
                } else {
                    super::super::thread_events::PlanScope::PlanOnly
                },
                repo_root: None,
                plan_version: None,
                inherited_from_event_id: None,
            };
            let mut replay = pool.begin().await.unwrap();
            bus.update_thread_projection(&mut replay, thread, &historical, &EventMeta::NONE)
                .await
                .unwrap();
            replay.commit().await.unwrap();
            let markers: i64 = sqlx::query_scalar("SELECT count(*) FROM planned_branches")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(
                markers, 0,
                "replaying an approval never restores consumed permission"
            );
            tokio::fs::write(repo.path().join("docs/plans/plan.md"), "New plan")
                .await
                .unwrap();
            git(
                repo.path(),
                &["commit", "-am", "docs: start a new plan version"],
            )
            .await;
            propose_test_plan(&bus, thread, repo.path(), kind).await;
            say(&bus, thread, reply).await;
            tokio::fs::write(repo.path().join("docs/plans/plan.md"), "Changed plan")
                .await
                .unwrap();
            git(repo.path(), &["commit", "-am", "docs: change plan"]).await;
            assert!(matches!(
                approve(&bus, thread, repo.path(), "work", later).await,
                Err(super::super::git_ops::PlanApprovalError::PlanChanged)
            ));
            teardown_test_db(&db).await;
        }
    }

    #[tokio::test]
    async fn failed_append_is_reported_without_a_stage_fact() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        crate::test_support::refuse_event_type(&pool, "PlanStarted").await;
        let thread = seed_coding_thread(&bus, None).await;
        let error = start(&bus, thread, PlanKind::Design).await.unwrap_err();
        assert!(error.to_string().contains("refused"), "{error}");
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE aggregate_id = $1 AND event_type = 'PlanStarted'",
        )
        .bind(thread.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 0);
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn starts_follow_the_latest_proposals_kind() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let repo = repository().await;
        start(&bus, thread, PlanKind::Implementation).await.unwrap();
        propose_test_plan(&bus, thread, repo.path(), PlanKind::Design).await;
        start(&bus, thread, PlanKind::Design).await.unwrap();
        let kinds: Vec<String> = sqlx::query_scalar(
            "SELECT payload->>'kind' FROM events WHERE thread_id = $1 \
             AND event_type = 'PlanStarted' ORDER BY sequence",
        )
        .bind(thread)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            kinds,
            ["implementation"],
            "a proposal already began this kind"
        );
        start(&bus, thread, PlanKind::Implementation).await.unwrap();
        let kinds: Vec<String> = sqlx::query_scalar(
            "SELECT payload->>'kind' FROM events WHERE thread_id = $1 \
             AND event_type = 'PlanStarted' ORDER BY sequence",
        )
        .bind(thread)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(kinds, ["implementation", "implementation"]);
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn retries_and_concurrent_starts_record_one_stage_and_no_marker() {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let (first, second) = tokio::join!(
            start(&bus, thread, PlanKind::Implementation),
            start(&bus, thread, PlanKind::Implementation)
        );
        first.unwrap();
        second.unwrap();
        start(&bus, thread, PlanKind::Implementation).await.unwrap();
        let kinds: Vec<String> = sqlx::query_scalar(
            "SELECT payload->>'kind' FROM events WHERE aggregate_id = $1 AND event_type = 'PlanStarted' ORDER BY sequence",
        ).bind(thread.to_string()).fetch_all(&pool).await.unwrap();
        assert_eq!(kinds, ["implementation"]);
        start(&bus, thread, PlanKind::Design).await.unwrap();
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE aggregate_id = $1 AND event_type = 'PlanStarted'",
        )
        .bind(thread.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 2, "a different kind starts a real stage");
        let markers: i64 = sqlx::query_scalar("SELECT count(*) FROM planned_branches")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(markers, 0, "a start never opens the edit gate");
        teardown_test_db(&db).await;
    }
}
