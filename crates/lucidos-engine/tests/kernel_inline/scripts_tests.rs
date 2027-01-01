pub use super::*;

mod tests {
    use super::*;

    #[test]
    fn a_script_env_gets_the_read_only_handle_and_no_libpq_defaults() {
        crate::test_support::install_agent_database_url();
        let workspace = tempfile::TempDir::new().expect("tempdir");
        let env = engine_owned_script_env(
            workspace.path(),
            None,
            subprocess_origin_env_vars(Some(Uuid::new_v4()), 0, None),
        );
        for name in [
            "PGUSER",
            "PGPASSWORD",
            "PGHOST",
            "PGPORT",
            "PGDATABASE",
            "DATABASE_URL",
        ] {
            assert!(
                !env.iter().any(|(key, _)| key == name),
                "{name} reached a script"
            );
        }
        let handle = env
            .iter()
            .find(|(key, _)| key == crate::core::LUCIDOS_DATABASE_URL)
            .map(|(_, value)| value.as_str())
            .expect("a script gets the database handle");
        assert!(
            handle.ends_with(lucidos_pg_url::READ_ONLY_OPTION),
            "{handle}"
        );
    }

    #[tokio::test]
    async fn general_commands_never_receive_stored_secrets() {
        use crate::core::AuthType;
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
        crate::test_support::seed_credential(
            &pool,
            "example",
            "https://api.example.com",
            AuthType::Bearer,
            "credential-canary",
        )
        .await;
        crate::core::OAuthStore::connect(
            &pool,
            &engine.event_bus,
            "google",
            Some("user@example.com"),
            None,
            "oauth-canary",
            None,
            None,
            "",
            "",
            None,
        )
        .await
        .unwrap();
        let thread = crate::test_support::seed_chat_thread(&engine.event_bus, "check env").await;
        let dir = engine.workspace_path().join("data/scripts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("helper.sh"), "echo $CRED_EXAMPLE").unwrap();

        for command in [
            "echo $CRED_EXAMPLE $OAUTH_GOOGLE_ACCESS_TOKEN",
            "sh data/scripts/helper.sh",
            "import os; print(os.environ.get('CRED_EXAMPLE'))",
        ] {
            let err = engine
                .build_tool_env_vars(thread, command)
                .await
                .unwrap_err();
            assert!(err.contains("lucidos proxy"), "{command}: {err}");
        }

        for allowed in ["env", "grep CRED_EXAMPLE data/scripts/notes.txt"] {
            let env = engine.build_tool_env_vars(thread, allowed).await.unwrap();
            assert!(
                !env.vars.iter().any(|(key, value)| key.starts_with("CRED_")
                    || key.starts_with("OAUTH_")
                    || value.contains("credential-canary")
                    || value.contains("oauth-canary")),
                "{allowed}"
            );
        }

        std::fs::write(dir.join("root.sh"), "env").unwrap();
        let sandbox = crate::runtime::agent_sandbox::Sandbox::unsandboxed();
        let scheduled = engine.build_script_env_vars(None, None).await;
        let (child, _, _, _) = run_shell_script_with_timeout(
            &sandbox,
            &dir.join("root.sh"),
            engine.workspace_path(),
            &scheduled.vars,
            crate::core::inherited_secret_env(),
            std::time::Duration::from_secs(10),
        )
        .await
        .unwrap();
        let output = String::from_utf8_lossy(&child.stdout);
        assert!(
            !output.contains("CRED_EXAMPLE=") && !output.contains("OAUTH_GOOGLE_ACCESS_TOKEN="),
            "{output}"
        );

        std::fs::write(dir.join("root.sh"), "echo $CRED_EXAMPLE").unwrap();
        let error = engine
            .execute_script("data/scripts/root.sh", &[], &[], None)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("lucidos proxy"), "{error}");

        let cards: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'UserQuestionAsked'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(cards, 0, "scripts never raise raw credential cards");

        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_script_run_keeps_earlier_edits_and_says_when_it_could_not() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
        let root = engine.workspace_path().to_path_buf();
        let note = root.join("data/artifacts/note.md");
        std::fs::create_dir_all(root.join("data/scripts")).unwrap();
        let script = root.join("data/scripts/replace.sh");
        std::fs::write(&script, "echo replaced > data/artifacts/note.md; echo ran").unwrap();
        std::fs::write(&note, "an edit nobody committed").unwrap();
        let run = || engine.execute_script("data/scripts/replace.sh", &[], &[], None);

        let output = run().await.unwrap().output;

        assert_eq!(output.trim(), "ran");
        let texts = crate::test_support::git_history(&root, "data/artifacts/note.md");
        assert!(texts.iter().any(|t| t == "an edit nobody committed"));

        let stage = || {
            std::fs::write(&note, uuid::Uuid::new_v4().to_string()).unwrap();
            let repo = git2::Repository::open(&root).unwrap();
            let mut index = repo.index().unwrap();
            index
                .add_path(std::path::Path::new("data/artifacts/note.md"))
                .unwrap();
            index.write().unwrap();
        };
        stage();
        let output = run().await.unwrap().output;
        assert!(output.starts_with("ran"), "{output}");
        assert!(output.contains("may not be in history"), "{output}");

        std::fs::write(&script, "echo broken >&2; exit 3").unwrap();
        stage();
        let error = run().await.unwrap_err().to_string();
        assert!(error.contains("broken"), "{error}");
        assert!(error.contains("may not be in history"), "{error}");

        pool.close().await;
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn shell_script_timeout_kills_child() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let sentinel = dir.join("sentinel");
        let script = dir.join("slow.sh");
        std::fs::write(
            &script,
            format!("sleep 3\ntouch '{}'\n", sentinel.display()),
        )
        .unwrap();

        let err = run_shell_script_with_timeout(
            &crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
            &script,
            &dir,
            &[],
            &crate::core::InheritedSecretEnv::default(),
            std::time::Duration::from_millis(300),
        )
        .await
        .expect_err("script should time out");
        assert!(err.to_string().contains("timed out"), "got: {}", err);

        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        assert!(
            !sentinel.exists(),
            "sentinel was created — the timed-out shell child leaked (kill_on_drop missing)"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn script_group_stops_when_shell_exits_with_a_descendant_holding_stdout() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("slow.sh");
        std::fs::write(
            &script,
            "sleep 20 &\nchild=$!\n{ ps -o pid=,pgid=,nice= -p $$; echo $child; } > report\n",
        )
        .unwrap();

        let err = run_shell_script_with_timeout(
            &crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
            &script,
            tmp.path(),
            &[],
            &crate::core::InheritedSecretEnv::default(),
            std::time::Duration::from_secs(3),
        )
        .await
        .expect_err("the descendant keeps stdout open past the deadline");
        assert!(err.to_string().contains("timed out"), "{err}");
        let report = std::fs::read_to_string(tmp.path().join("report")).unwrap();
        crate::runtime::spawn_env::assert_script_group_stopped(&report).await;
    }

    mod guard_tests {
        use super::*;

        #[test]
        fn script_environment_handles_stay_reachable_in_the_sandbox() {
            crate::test_support::install_agent_database_url();
            let workspace = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
            let env = engine_owned_script_env(
                workspace.path(),
                None,
                subprocess_origin_env_vars(Some(Uuid::new_v4()), 0, None),
            );
            crate::runtime::agent_sandbox::env_guard_tests::assert_spawn_env_reachable(
                workspace.path(),
                env,
            );
        }

        #[test]
        fn a_scheduled_script_result_leaves_through_the_secret_redaction() {
            let src = crate::test_support::source_scan::read_production_source(
                &crate::test_support::source_scan::engine_source("engine/engine_impl/scripts.rs"),
            );
            let at = src
                .find("crate::core::subprocess_secret_values(&env_vars,")
                .expect(
                    "execute_script must read the injected secrets before the env is moved \
                 into a runtime",
                );
            let end = src[at..]
                .find("pub async fn commit_dirty_logged(")
                .expect("execute_script is followed by commit_dirty_logged");
            let body = &src[at..at + end];
            assert_eq!(
                body.matches("crate::core::redact_subprocess_output(")
                    .count(),
                3,
                "the error, the refusal evidence and the output must all redact. A script \
             that dies mid-request prints the request it was making, so the error path is \
             the likelier leak."
            );
            assert!(body.contains("stored_secret_values("));
            assert!(
                src.contains("crate::core::InheritedSecrets::Strip(inherited)"),
                "a scheduled shell script must not inherit the engine's secrets"
            );
        }
    }
}
