pub use super::*;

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
