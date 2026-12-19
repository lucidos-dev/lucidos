pub use super::*;

// A test driver must never build a side database. Its DROP DATABASE waits on every
// half-open login, including the engine's own, which then stalls until Postgres times it out.
#[tokio::test]
async fn test_drivers_offer_models_from_the_engines_own_registry() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let claude_code = engine
        .agent_registry()
        .get_agent(crate::runtime::CodingAgent::ClaudeCode);
    let offers_a_dated_model = || {
        let options = claude_code.unwrap().model_options();
        options.iter().any(|row| row.value.starts_with("claude-"))
    };
    assert!(offers_a_dated_model(), "boot loads the migrated models");
    engine.model_registry().write().unwrap().clear();
    assert!(
        !offers_a_dated_model(),
        "the menu follows the engine's registry"
    );
    engine.pool().close().await;
    crate::test_support::teardown_test_db(&db).await;
}

// Standalone tests build the agent registry with no Postgres, so the drivers read models lazily.
#[test]
fn test_drivers_read_no_models_until_asked() {
    let drivers = crate::test_support::test_coding_agent_drivers(std::sync::Arc::new(
        || -> crate::llm::ModelRegistry { panic!("a driver read its models at construction") },
    ));
    let default_id = drivers[0].id().clone();
    crate::runtime::AgentRegistry::new(drivers, default_id).expect("registry builds");
}

mod restore_cleanup_tests {
    use super::*;

    #[tokio::test]
    async fn startup_keeps_retained_merge_tree_and_branch_but_cleans_unretained_state() {
        use crate::engine::git_ops::git_ran_ok;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git_ran_ok(&["init", "-b", "main"], root).await.unwrap();
        git_ran_ok(
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
            root,
        )
        .await
        .unwrap();
        let tree = root.join("merge-tree");
        let path = tree.to_str().unwrap();
        git_ran_ok(&["worktree", "add", "-b", "merge-temp", path], root)
            .await
            .unwrap();
        let retained = std::collections::BTreeSet::from([tree.clone()]);
        assert!(matches!(
            clear_unretained_temp_merge_state(root, &tree, "merge-temp", "main", &retained).await,
            TempMergeCleanup::Retained
        ));
        assert!(tree.is_dir());
        git_ran_ok(&["rev-parse", "--verify", "merge-temp"], root)
            .await
            .unwrap();
        assert!(matches!(
            clear_unretained_temp_merge_state(
                root,
                &tree,
                "merge-temp",
                "main",
                &Default::default()
            )
            .await,
            TempMergeCleanup::Cleared(Ok(()))
        ));
        assert!(!tree.exists());
    }
}
