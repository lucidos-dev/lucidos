pub use super::*;

mod resolve_tmp_path_tests {
    use super::resolve_tmp_path;

    #[test]
    fn resolves_a_real_scratch_file() {
        let ws = tempfile::tempdir().unwrap();
        let tmp = ws.path().join(crate::core::TMP_DIR);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("readme.md"), "hi").unwrap();

        let got = resolve_tmp_path(ws.path(), ".lucidos/tmp/readme.md").unwrap();
        assert_eq!(std::fs::read_to_string(got).unwrap(), "hi");
    }

    #[test]
    fn refuses_a_symlink_that_escapes_the_scratch_tree() {
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "private").unwrap();

        let ws = tempfile::tempdir().unwrap();
        let tmp = ws.path().join(crate::core::TMP_DIR);
        std::fs::create_dir_all(&tmp).unwrap();
        std::os::unix::fs::symlink(&secret, tmp.join("escape.txt")).unwrap();

        let err = resolve_tmp_path(ws.path(), ".lucidos/tmp/escape.txt").unwrap_err();
        assert!(err.contains("symlink"), "got: {err}");
    }

    #[test]
    fn refuses_a_new_file_under_a_directory_link_out_of_the_scratch_tree() {
        let outside = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let tmp = ws.path().join(crate::core::TMP_DIR);
        std::fs::create_dir_all(&tmp).unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.join("repo")).unwrap();

        let err = resolve_tmp_path(ws.path(), ".lucidos/tmp/repo/new.txt").unwrap_err();
        assert!(err.contains("symlink"), "got: {err}");
    }

    #[test]
    fn allows_a_symlink_that_stays_inside_the_scratch_tree() {
        let ws = tempfile::tempdir().unwrap();
        let tmp = ws.path().join(crate::core::TMP_DIR);
        std::fs::create_dir_all(tmp.join("repo")).unwrap();
        std::fs::write(tmp.join("repo/real.md"), "inside").unwrap();
        std::os::unix::fs::symlink(tmp.join("repo/real.md"), tmp.join("link.md")).unwrap();

        let got = resolve_tmp_path(ws.path(), ".lucidos/tmp/link.md").unwrap();
        assert_eq!(std::fs::read_to_string(got).unwrap(), "inside");
    }

    #[test]
    fn a_missing_file_is_not_reported_as_a_symlink_escape() {
        let ws = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ws.path().join(crate::core::TMP_DIR)).unwrap();

        let got = resolve_tmp_path(ws.path(), ".lucidos/tmp/nope.md").unwrap();
        assert!(!got.exists());
    }

    #[test]
    fn an_absent_scratch_dir_is_not_reported_as_a_symlink_escape() {
        let ws = tempfile::tempdir().unwrap();
        let got = resolve_tmp_path(ws.path(), ".lucidos/tmp/nope.md").unwrap();
        assert!(!got.exists());
    }
}

mod normalize_data_path_tests {
    use super::normalize_data_path;

    #[test]
    fn keeps_typed_prefixes_as_is() {
        for p in [
            "artifacts/report.md",
            "apps/x/index.html",
            "knowhow/foo.md",
            "triggers/t.md",
            "scripts/shared/run.py",
            "config/apis.json",
            "auth-modules/m.wasm",
            "system-knowhow/best-practices.md",
        ] {
            assert_eq!(normalize_data_path(p).unwrap(), p);
        }
    }

    #[test]
    fn every_data_prefix_resolves_to_itself() {
        for prefix in crate::core::data_prefixes::known_data_prefixes() {
            let path = format!("{prefix}x.json");
            assert_eq!(normalize_data_path(&path).unwrap(), path);
            assert_eq!(normalize_data_path(&format!("data/{path}")).unwrap(), path);
        }
        assert_eq!(
            normalize_data_path("themes/phosphor.json").unwrap(),
            "themes/phosphor.json"
        );
    }

    #[test]
    fn strips_leading_data_prefix_for_typed_paths() {
        assert_eq!(
            normalize_data_path("data/artifacts/report.md").unwrap(),
            "artifacts/report.md"
        );
        assert_eq!(
            normalize_data_path("data/knowhow/foo.md").unwrap(),
            "knowhow/foo.md"
        );
        assert_eq!(
            normalize_data_path("data/scripts/shared/run.py").unwrap(),
            "scripts/shared/run.py"
        );
    }

    #[test]
    fn untyped_bare_path_defaults_under_artifacts() {
        assert_eq!(
            normalize_data_path("report.md").unwrap(),
            "artifacts/report.md"
        );
        assert_eq!(
            normalize_data_path("research/notes.md").unwrap(),
            "artifacts/research/notes.md"
        );
    }

    #[test]
    fn explicit_data_root_untyped_path_is_rejected() {
        let err = normalize_data_path("data/.env").unwrap_err();
        assert!(err.contains("not writable"), "got: {err}");
        assert!(err.contains("run_python"), "got: {err}");

        assert!(normalize_data_path("data/postgres/x").is_err());
        assert!(normalize_data_path("data/report.md").is_err());
        assert!(normalize_data_path("data/").is_err());
    }

    #[test]
    fn rejects_path_traversal() {
        assert!(normalize_data_path("../secret").is_err());
        assert!(normalize_data_path("/etc/passwd").is_err());
        assert!(normalize_data_path("artifacts/../../escape").is_err());
    }

    #[test]
    fn tmp_scratch_paths_survive_normalization() {
        for p in [
            ".lucidos/tmp/t3code_readme.md",
            ".lucidos/tmp/oura_data.json",
            ".lucidos/tmp/some-repo/README.md",
            ".lucidos/tmp/plugins/uploads/abc/x.lucidos-plugin",
        ] {
            assert_eq!(normalize_data_path(p).unwrap(), p, "path {p}");
        }
    }

    #[test]
    fn no_lucidos_path_can_reach_artifacts() {
        for p in [
            ".lucidos",
            ".lucidos/",
            ".lucidos/tmp",
            ".lucidos/tmp/",
            ".lucidos/tmp/x.md",
            ".lucidos/exhaust/y",
            ".lucidos/worktrees/thread-x/src/main.rs",
            ".lucidos/engine.pid",
            ".lucidos/engine.lock",
            "data/.lucidos/tmp/x.md",
        ] {
            match normalize_data_path(p) {
                Ok(n) => assert!(!n.starts_with("artifacts/"), "{p} normalized to {n}"),
                Err(e) => assert!(!e.contains("artifacts/.lucidos"), "{p} suggested {e}"),
            }
        }
    }

    #[test]
    fn only_the_tmp_subtree_is_addressable() {
        for p in [
            ".lucidos/worktrees/thread-x/src/main.rs",
            ".lucidos/exhaust/run.log",
            ".lucidos/engine.pid",
            ".lucidos/engine.lock",
            ".lucidos/ports",
            ".lucidos/cc-commands.json",
        ] {
            let err = normalize_data_path(p).unwrap_err();
            assert!(err.contains("not addressable"), "{p} got: {err}");
            assert!(err.contains(".lucidos/tmp/<file>"), "{p} got: {err}");
        }
    }

    #[test]
    fn tmp_directory_itself_is_not_a_file() {
        for p in [".lucidos", ".lucidos/", ".lucidos/tmp", ".lucidos/tmp/"] {
            assert!(normalize_data_path(p).is_err(), "{p} should be refused");
        }
    }

    #[test]
    fn data_prefixed_lucidos_path_is_corrected_not_rerouted() {
        let err = normalize_data_path("data/.lucidos/tmp/x.json").unwrap_err();
        assert!(err.contains("beside data/"), "got: {err}");
        assert!(err.contains("'.lucidos/tmp/x.json'"), "got: {err}");
    }

    #[test]
    fn refusals_name_the_route_that_works() {
        let err = normalize_data_path(".lucidos/exhaust/y").unwrap_err();
        assert!(err.contains("run_python"), "got: {err}");
    }

    #[test]
    fn a_dotfile_that_merely_starts_with_lucidos_is_not_scratch() {
        assert_eq!(
            normalize_data_path(".lucidosrc").unwrap(),
            "artifacts/.lucidosrc"
        );
    }

    #[test]
    fn the_file_tools_cannot_address_a_permission_grant_file() {
        for file in crate::core::GrantFile::ALL {
            for path in [
                format!(".lucidos/{}", file.file_name()),
                format!("data/.lucidos/{}", file.file_name()),
            ] {
                assert!(
                    normalize_data_path(&path).is_err(),
                    "{path} must be unreachable: a permission file the agent can \
                     rewrite is not a permission file"
                );
            }
        }
    }
}

mod cc_settings_tests {
    use super::resolve_cc_settings;
    use serde_json::json;

    #[test]
    fn pending_pick_survives_init_emit_for_same_turn() {
        let rows = vec![
            (
                12,
                json!({"model": "opus", "reasoning_effort": "medium", "request_event_id": "t1"}),
            ),
            (11, json!({"model": "sonnet", "reasoning_effort": "high"})),
            (
                10,
                json!({"model": "opus", "reasoning_effort": "medium", "request_event_id": "t1"}),
            ),
        ];
        let snap = resolve_cc_settings(&rows);
        assert_eq!(snap.applied, (Some("opus".into()), Some("medium".into())));
        assert_eq!(snap.desired, (Some("sonnet".into()), Some("high".into())));
        assert_eq!(
            snap.pending_against(&snap.applied),
            Some((Some("sonnet".into()), Some("high".into())))
        );
    }

    #[test]
    fn picking_back_running_pair_clears_pending() {
        let rows = vec![
            (16, json!({"model": "opus", "reasoning_effort": "medium"})),
            (15, json!({"model": "sonnet", "reasoning_effort": "high"})),
            (
                10,
                json!({"model": "opus", "reasoning_effort": "medium", "request_event_id": "t1"}),
            ),
        ];
        let snap = resolve_cc_settings(&rows);
        assert_eq!(snap.pending_against(&snap.applied), None);
    }

    #[test]
    fn model_pick_without_effort_does_not_inherit_older_effort() {
        let rows = vec![
            (16, json!({"model": "haiku"})),
            (15, json!({"model": "sonnet", "reasoning_effort": "high"})),
            (
                10,
                json!({"model": "opus", "reasoning_effort": "medium", "request_event_id": "t1"}),
            ),
        ];
        let snap = resolve_cc_settings(&rows);
        assert_eq!(snap.desired, (Some("haiku".into()), None));
        assert_eq!(
            snap.pending_against(&snap.applied),
            Some((Some("haiku".into()), None))
        );
    }

    #[test]
    fn effort_only_pick_keeps_running_model() {
        let rows = vec![
            (15, json!({"reasoning_effort": "xhigh"})),
            (
                10,
                json!({"model": "opus", "reasoning_effort": "medium", "request_event_id": "t1"}),
            ),
        ];
        let snap = resolve_cc_settings(&rows);
        assert_eq!(snap.desired, (Some("opus".into()), Some("xhigh".into())));
        assert_eq!(
            snap.pending_against(&snap.applied),
            Some((Some("opus".into()), Some("xhigh".into())))
        );
    }

    #[test]
    fn next_turn_start_clears_earlier_pending_pick() {
        let rows = vec![
            (
                20,
                json!({"model": "sonnet", "reasoning_effort": "high", "request_event_id": "t2"}),
            ),
            (15, json!({"model": "sonnet", "reasoning_effort": "high"})),
            (
                10,
                json!({"model": "opus", "reasoning_effort": "medium", "request_event_id": "t1"}),
            ),
        ];
        let snap = resolve_cc_settings(&rows);
        assert_eq!(snap.applied, (Some("sonnet".into()), Some("high".into())));
        assert_eq!(snap.desired, snap.applied);
        assert_eq!(snap.pending_against(&snap.applied), None);
    }

    #[test]
    fn keep_alive_init_does_not_wipe_pending_pick() {
        let rows = vec![
            (
                20,
                json!({"cc_session_id": "sid-1", "request_event_id": "ka1"}),
            ),
            (15, json!({"model": "sonnet", "reasoning_effort": "high"})),
            (
                10,
                json!({"model": "opus", "reasoning_effort": "medium", "request_event_id": "t1"}),
            ),
        ];
        let snap = resolve_cc_settings(&rows);
        assert_eq!(snap.applied, (Some("opus".into()), Some("medium".into())));
        assert_eq!(snap.desired, (Some("sonnet".into()), Some("high".into())));
        assert_eq!(snap.latest_request_event_id.as_deref(), Some("t1"));
        assert_eq!(
            snap.pending_against(&snap.applied),
            Some((Some("sonnet".into()), Some("high".into())))
        );
    }

    #[test]
    fn latest_turn_effortless_model_does_not_inherit_previous_turn_effort() {
        let rows = vec![
            (
                20,
                json!({"model": "claude-haiku-4-5", "request_event_id": "t2"}),
            ),
            (
                10,
                json!({"model": "opus", "reasoning_effort": "medium", "request_event_id": "t1"}),
            ),
        ];
        let snap = resolve_cc_settings(&rows);
        assert_eq!(snap.applied, (Some("claude-haiku-4-5".into()), None));
        assert_eq!(snap.desired, (Some("claude-haiku-4-5".into()), None));
    }

    #[test]
    fn empty_startup_anchor_preserves_mid_startup_pending_pick() {
        let rows = vec![
            (
                15,
                json!({"model": "opus", "cc_session_id": "sid-1", "request_event_id": "t1"}),
            ),
            (11, json!({"model": "sonnet", "reasoning_effort": "high"})),
            (10, json!({"request_event_id": "t1"})),
        ];
        let snap = resolve_cc_settings(&rows);
        assert_eq!(snap.applied, (Some("opus".into()), None));
        assert_eq!(snap.desired, (Some("sonnet".into()), Some("high".into())));
        assert_eq!(
            snap.pending_against(&snap.applied),
            Some((Some("sonnet".into()), Some("high".into())))
        );
    }

    #[test]
    fn pending_against_options_treats_alias_and_resolved_model_as_equal() {
        let options = vec![crate::llm::coding_agent_models::CcMenuOption {
            value: "opus".into(),
            label: "Opus 5.5".into(),
            description: String::new(),
            resolved_model: Some("claude-opus-5-5[1m]".into()),
            moving_alias: true,
            supported_models: None,
            reasoning_efforts: None,
            default_effort: Some("medium".into()),
            context_window: None,
            offered: true,
        }];
        let rows = vec![
            (16, json!({"model": "opus", "reasoning_effort": "medium"})),
            (15, json!({"model": "sonnet", "reasoning_effort": "high"})),
            (
                10,
                json!({"model": "claude-opus-5-5[1m]", "reasoning_effort": "medium", "request_event_id": "t1"}),
            ),
        ];
        let snap = resolve_cc_settings(&rows);
        assert_eq!(
            snap.pending_against_options(
                &(Some("claude-opus-5-5[1m]".into()), Some("medium".into())),
                &options
            ),
            None
        );
    }
}
