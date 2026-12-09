pub use crate::engine::ports::agent_session::{
    classify_resolved_folder, err_no_lucidos_source, resolve_folder_input, FolderClassification,
    FolderResolutionError,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::apps::is_valid_app_id;
    use crate::engine::ports::agent_session::{looks_like_repo_name, match_app_id};
    use crate::engine::thread_events::CodingAgentKind;
    use std::path::Path;

    #[test]
    fn resolve_folder_input_expands_a_tilde_path() {
        let home = std::env::var("HOME").expect("HOME must be set to run this test");
        let expected = std::fs::canonicalize(&home).expect("home dir must exist");
        let workspace_root = Path::new("/nonexistent-workspace-root");

        let resolved = resolve_folder_input("~", workspace_root, |_| Ok(None))
            .expect("`~` must resolve to the home dir");
        assert_eq!(resolved, expected);

        let resolved = resolve_folder_input("~/.", workspace_root, |_| Ok(None))
            .expect("`~/.` must resolve to the home dir");
        assert_eq!(resolved, expected);
    }

    #[test]
    fn resolve_folder_input_still_rejects_a_missing_tilde_path() {
        let err = resolve_folder_input(
            "~/definitely-not-a-real-directory-9f3a2b",
            Path::new("/nonexistent-workspace-root"),
            |_| Ok(None),
        );
        assert!(err.is_err());
    }

    #[test]
    fn refusal_messages_never_carry_the_home_dir() {
        let home = std::env::var("HOME").expect("HOME must be set to run this test");
        let home_dir = Path::new(&home);
        let ws = home_dir.join("kind-test-workspace");
        let lucidos_root = home_dir.join("kind-test-source");
        let mut messages =
            vec![
                resolve_folder_input("~/definitely-not-a-real-directory-9f3a2b", &ws, |_| {
                    Ok(None)
                })
                .expect_err("a missing folder is refused")
                .to_string(),
            ];
        for folder in [
            ws.join(".lucidos/worktrees/thread-foo"),
            ws.join("data/knowhow"),
            home_dir.join("kind-test-elsewhere"),
        ] {
            messages.push(
                classify_resolved_folder(&folder, &ws, Some(&lucidos_root), |_| None)
                    .expect_err("expected refusal")
                    .to_string(),
            );
        }
        for message in messages {
            assert!(
                !message.contains(&home) && message.contains('~'),
                "a refusal reaches the model provider, so it must name the path as `~/…`: {message}"
            );
        }
    }

    #[test]
    fn coding_agent_kind_round_trips_str() {
        for k in [
            CodingAgentKind::Lucidos,
            CodingAgentKind::App,
            CodingAgentKind::External,
        ] {
            assert_eq!(CodingAgentKind::parse(k.as_str()), k);
        }
    }

    #[test]
    fn coding_agent_kind_parses_unknown_to_lucidos() {
        assert_eq!(CodingAgentKind::parse(""), CodingAgentKind::Lucidos);
        assert_eq!(CodingAgentKind::parse("nonsense"), CodingAgentKind::Lucidos);
    }

    #[test]
    fn match_app_id_accepts_exact_app_folder() {
        assert_eq!(
            match_app_id(Path::new("apps/habit-tracker")),
            Some("habit-tracker".to_string())
        );
        assert_eq!(
            match_app_id(Path::new("apps/habit-tracker/")),
            Some("habit-tracker".to_string())
        );
    }

    #[test]
    fn match_app_id_refuses_subpaths() {
        assert_eq!(match_app_id(Path::new("apps/habit-tracker/ui")), None);
        assert_eq!(
            match_app_id(Path::new("apps/habit-tracker/index.html")),
            None
        );
        assert_eq!(
            match_app_id(Path::new("apps/habit-tracker/knowhow/intent.md")),
            None
        );
    }

    #[test]
    fn match_app_id_refuses_non_apps_subtrees() {
        assert_eq!(match_app_id(Path::new("knowhow")), None);
        assert_eq!(match_app_id(Path::new("triggers/morning")), None);
        assert_eq!(match_app_id(Path::new("artifacts/foo.md")), None);
    }

    #[test]
    fn match_app_id_refuses_path_traversal_in_id() {
        assert_eq!(match_app_id(Path::new("apps/.")), None);
        assert_eq!(match_app_id(Path::new("apps/..")), None);
        assert_eq!(match_app_id(Path::new("apps/")), None);
    }

    #[test]
    fn is_valid_app_id_rejects_traversal() {
        assert!(!is_valid_app_id(""));
        assert!(!is_valid_app_id("."));
        assert!(!is_valid_app_id(".."));
        assert!(!is_valid_app_id("a/b"));
        assert!(!is_valid_app_id("a\\b"));
        assert!(!is_valid_app_id(".hidden"));
        assert!(is_valid_app_id("habit-tracker"));
        assert!(is_valid_app_id("habit-tracker"));
        assert!(is_valid_app_id("app_v2"));
    }

    #[test]
    fn looks_like_repo_name_rules() {
        assert!(looks_like_repo_name("acme"));
        assert!(looks_like_repo_name("abc123def-456"));
        assert!(!looks_like_repo_name("data/apps/foo"));
        assert!(!looks_like_repo_name("./repo"));
        assert!(!looks_like_repo_name("~/repos/x"));
        assert!(!looks_like_repo_name("a.b"));
        assert!(!looks_like_repo_name(""));
    }

    #[test]
    fn classify_refuses_inside_lucidos_state() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let target = ws.join(".lucidos/worktrees/thread-foo");
        let _ = std::fs::create_dir_all(&target);
        let lucidos_root = ws.join("lucidos-source");
        let _ = std::fs::create_dir_all(&lucidos_root);
        let res = classify_resolved_folder(&target, &ws, Some(&lucidos_root), |_| None);
        let err = res.expect_err("expected refusal").to_string();
        assert!(
            err.contains(".lucidos/"),
            "error must explain the .lucidos/ state refusal: {err}",
        );
    }

    #[test]
    fn classify_returns_app_for_canonical_app_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let target = ws.join("data/apps/habit-tracker");
        let _ = std::fs::create_dir_all(&target);
        let lucidos_root = ws.join("lucidos-source");
        let _ = std::fs::create_dir_all(&lucidos_root);
        let res = classify_resolved_folder(&target, &ws, Some(&lucidos_root), |_| None);
        match res {
            Ok(FolderClassification::App {
                workspace_root,
                app_id,
            }) => {
                assert_eq!(workspace_root, ws);
                assert_eq!(app_id, "habit-tracker");
            }
            other => panic!(
                "expected App, got {:?}",
                other.as_ref().err().map(|e| e.to_string())
            ),
        }
    }

    #[test]
    fn classify_refuses_app_subpath() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let target = ws.join("data/apps/habit-tracker/ui");
        let _ = std::fs::create_dir_all(&target);
        let lucidos_root = ws.join("lucidos-source");
        let _ = std::fs::create_dir_all(&lucidos_root);
        let res = classify_resolved_folder(&target, &ws, Some(&lucidos_root), |_| None);
        let err = res.expect_err("expected refusal").to_string();
        assert!(
            err.contains("data/apps/<app_id>"),
            "error must point at the canonical app-folder shape: {err}",
        );
    }

    #[test]
    fn classify_refuses_non_app_data_subtree() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let target = ws.join("data/knowhow");
        let _ = std::fs::create_dir_all(&target);
        let lucidos_root = ws.join("lucidos-source");
        let _ = std::fs::create_dir_all(&lucidos_root);
        let res = classify_resolved_folder(&target, &ws, Some(&lucidos_root), |_| None);
        let err = res.expect_err("expected refusal").to_string();
        assert!(
            err.contains("`lucidos` CLI"),
            "error must point at the chat-path / lucidos-CLI alternative: {err}",
        );
    }

    #[test]
    fn classify_returns_lucidos_for_repo_root() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let lucidos_root = ws.join("lucidos");
        let _ = std::fs::create_dir_all(&lucidos_root);
        let res = classify_resolved_folder(&lucidos_root, &ws, Some(&lucidos_root), |_| None);
        match res {
            Ok(FolderClassification::Lucidos { repo_root }) => {
                assert_eq!(repo_root, lucidos_root);
            }
            other => panic!(
                "expected Lucidos, got {:?}",
                other.as_ref().err().map(|e| e.to_string())
            ),
        }
    }

    #[test]
    fn classify_returns_external_when_registry_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let lucidos_root = ws.join("lucidos");
        let _ = std::fs::create_dir_all(&lucidos_root);
        let ext = ws.join("acme");
        let _ = std::fs::create_dir_all(&ext);
        let ext_ref = ext.clone();
        let res = classify_resolved_folder(&ext, &ws, Some(&lucidos_root), |p| {
            if p == ext_ref {
                Some(ext_ref.clone())
            } else {
                None
            }
        });
        match res {
            Ok(FolderClassification::External { repo_root }) => assert_eq!(repo_root, ext),
            other => panic!(
                "expected External, got {:?}",
                other.as_ref().err().map(|e| e.to_string())
            ),
        }
    }

    #[test]
    fn classify_refuses_unrecognised_path() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let target = ws.join("scratch");
        let _ = std::fs::create_dir_all(&target);
        let lucidos_root = ws.join("lucidos");
        let _ = std::fs::create_dir_all(&lucidos_root);
        let res = classify_resolved_folder(&target, &ws, Some(&lucidos_root), |_| None);
        let err = res.expect_err("expected refusal").to_string();
        assert!(
            err.contains("not the Lucidos source repo"),
            "error must explain why the path was rejected: {err}",
        );
    }

    #[test]
    fn classify_app_without_lucidos_source() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let target = ws.join("data/apps/habit-tracker");
        let _ = std::fs::create_dir_all(&target);
        let res = classify_resolved_folder(&target, &ws, None, |_| None);
        match res {
            Ok(FolderClassification::App {
                workspace_root,
                app_id,
            }) => {
                assert_eq!(workspace_root, ws);
                assert_eq!(app_id, "habit-tracker");
            }
            other => panic!(
                "expected App, got {:?}",
                other.as_ref().err().map(|e| e.to_string())
            ),
        }
    }

    #[test]
    fn classify_external_without_lucidos_source() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let ext = ws.join("acme");
        let _ = std::fs::create_dir_all(&ext);
        let ext_ref = ext.clone();
        let res = classify_resolved_folder(&ext, &ws, None, |p| {
            if p == ext_ref {
                Some(ext_ref.clone())
            } else {
                None
            }
        });
        match res {
            Ok(FolderClassification::External { repo_root }) => assert_eq!(repo_root, ext),
            other => panic!(
                "expected External, got {:?}",
                other.as_ref().err().map(|e| e.to_string())
            ),
        }
    }

    #[test]
    fn classify_would_be_source_falls_through_without_lucidos_source() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let would_be_source = ws.join("lucidos");
        let _ = std::fs::create_dir_all(&would_be_source);
        let res = classify_resolved_folder(&would_be_source, &ws, None, |_| None);
        let err = res
            .expect_err("expected refusal with no Lucidos source")
            .to_string();
        assert!(
            err.contains("not the Lucidos source repo"),
            "would-be source must fall through to the unrecognised-path refusal: {err}",
        );
    }

    #[test]
    fn no_lucidos_source_refusal_names_the_working_alternatives() {
        let msg = err_no_lucidos_source().to_string();
        assert!(
            msg.contains("no source checkout"),
            "must state WHY it is refused: {msg}"
        );
        assert!(
            msg.contains("data/apps/<id>"),
            "must point at the app coding-agent route: {msg}"
        );
        assert!(
            msg.contains("manage_repositories"),
            "must point at the external-repo route: {msg}"
        );
        assert!(
            msg.contains("Apply"),
            "must warn off the apply/restart narration that made this a user-visible lie: {msg}"
        );
        assert!(
            msg.contains("ON THIS INSTALL")
                && msg.contains(
                    r#"run_coding_agent(workspace="<workspace>@<pairing>", relation="top","#
                )
                && msg.contains("coding_agent=..., model=...")
                && msg.contains("lucidos workspaces targets"),
            "refusal must scope itself and name the route to another install: {msg}"
        );
    }
}
