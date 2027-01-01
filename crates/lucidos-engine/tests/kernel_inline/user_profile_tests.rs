pub use super::*;

mod tests {
    use super::*;

    fn workspace_with_profile(content: Option<&str>) -> tempfile::TempDir {
        let tmp = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let artifacts = tmp.path().join(crate::core::ARTIFACTS_DIR);
        std::fs::create_dir_all(&artifacts).unwrap();
        if let Some(content) = content {
            std::fs::write(artifacts.join(USER_PROFILE_ARTIFACT), content).unwrap();
        }
        tmp
    }

    #[tokio::test]
    async fn load_from_workspace_reads_the_profile_verbatim() {
        let ws = workspace_with_profile(Some("  # Profile\n\nLikes tea.\n\n"));
        let cache = UserProfileCache::load_from_workspace(ws.path());
        assert_eq!(cache.snapshot().await, "  # Profile\n\nLikes tea.\n\n");
    }

    #[tokio::test]
    async fn load_from_workspace_is_empty_without_a_profile() {
        let ws = workspace_with_profile(None);
        let cache = UserProfileCache::load_from_workspace(ws.path());
        assert_eq!(cache.snapshot().await, "");
    }

    #[tokio::test]
    async fn a_profile_linked_elsewhere_loads_unless_agents_may_not_see_it() {
        let ws = workspace_with_profile(None);
        let elsewhere = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let target = elsewhere.path().canonicalize().unwrap();
        std::fs::write(target.join("me.md"), "Likes tea.").unwrap();
        let link = ws
            .path()
            .join(crate::core::ARTIFACTS_DIR)
            .join(USER_PROFILE_ARTIFACT);
        std::os::unix::fs::symlink(target.join("me.md"), link).unwrap();
        let cache = UserProfileCache::load_from_workspace(ws.path());
        assert_eq!(cache.snapshot().await, "Likes tea.");

        std::fs::create_dir_all(ws.path().join(".lucidos")).unwrap();
        lucidos_home::private::replace_paths(
            &lucidos_home::private::workspace_paths_file(ws.path()),
            &[],
            &[target],
        )
        .unwrap();
        cache
            .artifact_written_on_disk(ws.path(), USER_PROFILE_ARTIFACT)
            .await;
        assert_eq!(cache.snapshot().await, "");
    }

    #[tokio::test]
    async fn writing_the_profile_replaces_the_cached_content() {
        let ws = workspace_with_profile(Some("old"));
        let cache = UserProfileCache::load_from_workspace(ws.path());

        cache
            .artifact_written(USER_PROFILE_ARTIFACT, b"# Profile\n\nNew facts.\n")
            .await;

        assert_eq!(cache.snapshot().await, "# Profile\n\nNew facts.\n");
    }

    #[tokio::test]
    async fn writing_another_artifact_leaves_the_profile_untouched() {
        let ws = workspace_with_profile(Some("mine"));
        let cache = UserProfileCache::load_from_workspace(ws.path());

        for path in [
            "notes.md",
            "imported/user_profile.md",
            "imported/contacts/user_profile.md",
            "old_user_profile.md",
            "user_profile.md.bak",
        ] {
            cache.artifact_written(path, b"theirs").await;
            assert_eq!(cache.snapshot().await, "mine", "{} touched the cache", path);
        }
    }

    #[tokio::test]
    async fn a_write_seen_only_on_disk_is_reread_into_the_cache() {
        let ws = workspace_with_profile(Some("old"));
        let cache = UserProfileCache::load_from_workspace(ws.path());
        std::fs::write(
            ws.path()
                .join(crate::core::ARTIFACTS_DIR)
                .join(USER_PROFILE_ARTIFACT),
            "copied in",
        )
        .unwrap();

        cache
            .artifact_written_on_disk(ws.path(), USER_PROFILE_ARTIFACT)
            .await;

        assert_eq!(cache.snapshot().await, "copied in");
    }

    #[tokio::test]
    async fn a_write_seen_only_on_disk_ignores_another_artifact() {
        let ws = workspace_with_profile(Some("mine"));
        let cache = UserProfileCache::load_from_workspace(ws.path());
        std::fs::write(
            ws.path()
                .join(crate::core::ARTIFACTS_DIR)
                .join(USER_PROFILE_ARTIFACT),
            "changed behind our back",
        )
        .unwrap();

        cache
            .artifact_written_on_disk(ws.path(), "imported/user_profile.md")
            .await;

        assert_eq!(cache.snapshot().await, "mine");
    }

    #[tokio::test]
    async fn deleting_the_profile_clears_the_cache() {
        let ws = workspace_with_profile(Some("mine"));
        let cache = UserProfileCache::load_from_workspace(ws.path());

        cache.artifact_deleted(USER_PROFILE_ARTIFACT).await;

        assert_eq!(cache.snapshot().await, "");
    }

    #[tokio::test]
    async fn deleting_another_artifact_leaves_the_profile_untouched() {
        let ws = workspace_with_profile(Some("mine"));
        let cache = UserProfileCache::load_from_workspace(ws.path());

        cache.artifact_deleted("imported/user_profile.md").await;

        assert_eq!(cache.snapshot().await, "mine");
    }

    #[tokio::test]
    async fn a_non_utf8_write_caches_what_a_restart_would_load() {
        let ws = workspace_with_profile(Some("mine"));
        let cache = UserProfileCache::load_from_workspace(ws.path());
        let invalid = [0x23, 0x20, 0xff, 0xfe];

        cache
            .artifact_written(USER_PROFILE_ARTIFACT, &invalid)
            .await;

        std::fs::write(
            ws.path()
                .join(crate::core::ARTIFACTS_DIR)
                .join(USER_PROFILE_ARTIFACT),
            invalid,
        )
        .unwrap();
        let after_restart = UserProfileCache::load_from_workspace(ws.path());
        assert_eq!(cache.snapshot().await, after_restart.snapshot().await);
    }
}
