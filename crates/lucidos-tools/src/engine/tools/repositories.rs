use uuid::Uuid;

use super::{agent_tool_actor, ToolTextResult};
use crate::core::repositories::{RepositoryMatch, RepositoryStore};
use crate::core::repository_folder::{repository_folder, RepositoryFolder};
use crate::engine::event_bus::EventBus;

pub(crate) async fn manage_repositories_impl(
    pool: &sqlx::PgPool,
    event_bus: &EventBus,
    workspace: &std::path::Path,
    args: &serde_json::Value,
    thread_id: Uuid,
) -> ToolTextResult {
    let action = match args.get("action").and_then(|v| v.as_str()) {
        Some(a) => a,
        None => return Err("Error: 'action' is required (add, list, remove)".to_string()),
    };

    match action {
        "list" => list_repositories(pool).await,
        "add" => add_repository(pool, event_bus, workspace, args, thread_id).await,
        "remove" => remove_repository(pool, event_bus, args, thread_id).await,
        other => Err(format!(
            "Error: unknown action '{}'. Use 'add', 'list', or 'remove'.",
            other
        )),
    }
}

async fn list_repositories(pool: &sqlx::PgPool) -> ToolTextResult {
    match RepositoryStore::list(pool).await {
        Ok(repos) if repos.is_empty() => Ok("No repositories registered.".to_string()),
        Ok(repos) => {
            let mut out = format!("{} registered repositories:\n", repos.len());
            for r in &repos {
                out.push_str(&format!(
                    "- **{}** (id `{}`): `{}`",
                    r.name,
                    r.id,
                    crate::core::home_path::abbreviate_str(&r.path)
                ));
                if let Some(ref desc) = r.description {
                    out.push_str(&format!(" ({})", desc));
                }
                out.push('\n');
            }
            Ok(out)
        }
        Err(e) => Err(format!("Error: failed to list repositories: {}", e)),
    }
}

async fn add_repository(
    pool: &sqlx::PgPool,
    event_bus: &EventBus,
    workspace: &std::path::Path,
    args: &serde_json::Value,
    thread_id: Uuid,
) -> ToolTextResult {
    let name = match args.get("name").and_then(|v| v.as_str()) {
        Some(n) if !n.is_empty() => n,
        _ => return Err("Error: 'name' is required for 'add' action".to_string()),
    };
    let path = match args.get("path").and_then(|v| v.as_str()) {
        Some(p) if !p.is_empty() => p,
        _ => return Err("Error: 'path' is required for 'add' action".to_string()),
    };

    let expanded = crate::core::home_path::expand(path);

    if !std::path::Path::new(&expanded).exists() {
        return Err(format!(
            "Error: path does not exist: {}",
            crate::core::home_path::abbreviate_str(&expanded)
        ));
    }

    lucidos_home::private::repository::require_public(workspace, std::path::Path::new(&expanded))
        .map_err(|e| format!("Error: {e}"))?;

    match repository_folder(std::path::Path::new(&expanded)).await {
        Ok(RepositoryFolder::Top) => {}
        Ok(RepositoryFolder::Below(refusal)) => return Err(format!("Error: {refusal}")),
        Ok(RepositoryFolder::NotARepository) => {
            return Err(format!(
                "Error: not a git repository: {}",
                crate::core::home_path::abbreviate_str(&expanded)
            ));
        }
        Err(e) => return Err(format!("Error: failed to check git repo: {}", e)),
    }

    let desc = args.get("description").and_then(|v| v.as_str());
    let root_commit_sha =
        crate::engine::git_ops::root_commit_sha(std::path::Path::new(&expanded)).await;
    match RepositoryStore::register(
        pool,
        event_bus,
        name,
        &expanded,
        desc,
        root_commit_sha.as_deref(),
        Some(agent_tool_actor(thread_id)),
    )
    .await
    {
        Ok(repo) => Ok(format!(
            "Repository '{}' registered at `{}`",
            repo.name,
            crate::core::home_path::abbreviate_str(&repo.path)
        )),
        Err(e) => Err(format!("Error: failed to add repository: {}", e)),
    }
}

async fn remove_repository(
    pool: &sqlx::PgPool,
    event_bus: &EventBus,
    args: &serde_json::Value,
    thread_id: Uuid,
) -> ToolTextResult {
    let name = match args.get("name").and_then(|v| v.as_str()) {
        Some(n) if !n.is_empty() => n,
        _ => return Err("Error: 'name' is required for 'remove' action".to_string()),
    };

    let repo = match RepositoryStore::resolve(pool, name).await {
        Ok(RepositoryMatch::One(repo)) => repo,
        Ok(RepositoryMatch::Several(refusal)) => return Err(format!("Error: {refusal}")),
        Ok(RepositoryMatch::None) => {
            return Err(format!(
                "Error: no repository found with name or id '{name}'. Use action 'list' to see \
                 registered repos."
            ))
        }
        Err(e) => return Err(format!("Error: failed to look up repository: {e}")),
    };
    let actor = Some(agent_tool_actor(thread_id));
    match RepositoryStore::unregister(pool, event_bus, repo.id, actor).await {
        Ok(true) => Ok(format!(
            "Repository '{}' at `{}` removed",
            repo.name,
            crate::core::home_path::abbreviate_str(&repo.path)
        )),
        Ok(false) => Err(format!(
            "Error: repository '{name}' not found at remove time"
        )),
        Err(e) => Err(format!("Error: failed to remove repository: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::thread_events::{ActorMode, MessageOrigin};
    use crate::test_support::{setup_test_db, teardown_test_db};

    fn init_git_repo(dir: &std::path::Path) {
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "--initial-branch=main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(dir.join("README.md"), "hi\n").unwrap();
        run(&["add", "README.md"]);
        run(&["commit", "-m", "initial"]);
    }

    async fn the_repository(pool: &sqlx::PgPool) -> crate::core::repositories::Repository {
        let mut repos = RepositoryStore::list(pool).await.unwrap();
        assert_eq!(repos.len(), 1);
        repos.remove(0)
    }

    fn add_args(path: &std::path::Path) -> serde_json::Value {
        serde_json::json!({
            "action": "add",
            "name": "Example",
            "path": path.to_string_lossy(),
        })
    }

    async fn repo_event_types(pool: &sqlx::PgPool, repo_id: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT event_type FROM events \
             WHERE event_type IN ('RepositoryAdded', 'RepositoryRemoved') \
               AND payload->'data'->>'repo_id' = $1 \
             ORDER BY sequence",
        )
        .bind(repo_id)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    async fn projected_name(pool: &sqlx::PgPool, repo_id: Uuid) -> Option<String> {
        sqlx::query_scalar("SELECT name FROM repo_names WHERE id = $1")
            .bind(repo_id)
            .fetch_optional(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn add_emits_repository_added_and_projects_the_name() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());

        let out = manage_repositories_impl(
            &pool,
            &bus,
            tmp.path(),
            &add_args(tmp.path()),
            Uuid::new_v4(),
        )
        .await
        .expect("add succeeds");
        assert!(out.contains("Example"), "tool result names the repo: {out}");

        let repo = the_repository(&pool).await;
        assert_eq!(
            repo_event_types(&pool, &repo.id.to_string()).await,
            vec!["RepositoryAdded"],
        );
        assert_eq!(
            projected_name(&pool, repo.id).await.as_deref(),
            Some("Example"),
            "RepositoryAdded must reach the repo_names projection"
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn add_refuses_a_repository_that_reaches_into_a_private_folder() {
        use crate::core::git::test_support::PrivateRepos;
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let workspace = tempfile::tempdir().unwrap();
        let repos = PrivateRepos::new(workspace.path()).await;

        for (shape, repo) in &repos.reaching {
            let told = manage_repositories_impl(
                &pool,
                &bus,
                workspace.path(),
                &add_args(repo),
                Uuid::new_v4(),
            )
            .await;
            let refused = told.expect_err(shape);
            assert!(
                refused.contains("in a private folder"),
                "{shape}: {refused}"
            );
        }
        assert!(RepositoryStore::list(&pool).await.unwrap().is_empty());
        let added: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'RepositoryAdded'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(added, 0);

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn list_abbreviates_a_path_under_the_home_directory() {
        let home = std::env::var("HOME").expect("HOME is set for the test run");
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let path = format!(
            "{}/lucidos-list-abbreviation-check",
            home.trim_end_matches('/')
        );
        RepositoryStore::register(&pool, &bus, "Homey", &path, None, None, None)
            .await
            .unwrap();

        let out = manage_repositories_impl(
            &pool,
            &bus,
            std::path::Path::new("/"),
            &serde_json::json!({ "action": "list" }),
            Uuid::new_v4(),
        )
        .await
        .expect("list succeeds");

        assert!(out.contains("`~/lucidos-list-abbreviation-check`"), "{out}");
        assert!(
            !out.contains(&home),
            "the raw home path reached the result: {out}"
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn list_names_each_repository_id() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        manage_repositories_impl(
            &pool,
            &bus,
            tmp.path(),
            &add_args(tmp.path()),
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        let repo = the_repository(&pool).await;

        let out = manage_repositories_impl(
            &pool,
            &bus,
            std::path::Path::new("/"),
            &serde_json::json!({ "action": "list" }),
            Uuid::new_v4(),
        )
        .await
        .expect("list succeeds");
        assert!(
            out.contains(&format!("**Example** (id `{}`)", repo.id)),
            "{out}"
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn add_stamps_the_agent_thread_as_actor() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let thread_id = Uuid::new_v4();

        manage_repositories_impl(&pool, &bus, tmp.path(), &add_args(tmp.path()), thread_id)
            .await
            .unwrap();

        let actor: serde_json::Value = sqlx::query_scalar(
            "SELECT payload->'data'->'actor' FROM events WHERE event_type = 'RepositoryAdded'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let origin: MessageOrigin =
            serde_json::from_value(actor).expect("actor is a MessageOrigin");
        match origin {
            MessageOrigin::ThreadLink {
                thread_id: linked,
                mode,
                ..
            } => {
                assert_eq!(linked, thread_id);
                assert_eq!(mode, ActorMode::Agent);
            }
            other => panic!("expected a ThreadLink agent actor, got {other:?}"),
        }

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn remove_emits_repository_removed_and_retains_the_projected_name() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let thread_id = Uuid::new_v4();

        manage_repositories_impl(&pool, &bus, tmp.path(), &add_args(tmp.path()), thread_id)
            .await
            .unwrap();
        let repo_id = the_repository(&pool).await.id;

        manage_repositories_impl(
            &pool,
            &bus,
            std::path::Path::new("/"),
            &serde_json::json!({ "action": "remove", "name": "Example" }),
            thread_id,
        )
        .await
        .expect("remove succeeds");

        assert!(RepositoryStore::get(&pool, repo_id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            repo_event_types(&pool, &repo_id.to_string()).await,
            vec!["RepositoryAdded", "RepositoryRemoved"],
        );
        assert_eq!(
            projected_name(&pool, repo_id).await.as_deref(),
            Some("Example"),
        );

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn rejected_add_emits_nothing() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let tmp = tempfile::tempdir().unwrap();

        let err = manage_repositories_impl(
            &pool,
            &bus,
            tmp.path(),
            &add_args(tmp.path()),
            Uuid::new_v4(),
        )
        .await
        .expect_err("a non-git path is rejected");
        assert!(err.contains("not a git repository"), "{err}");

        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'RepositoryAdded'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0);

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn add_refuses_a_subfolder_and_keeps_the_registration() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let add = |path: std::path::PathBuf| {
            let (pool, bus, workspace) = (&pool, &bus, workspace.path());
            async move {
                manage_repositories_impl(pool, bus, workspace, &add_args(&path), Uuid::new_v4())
                    .await
            }
        };
        add(tmp.path().to_path_buf()).await.expect("the top folder");
        let before = the_repository(&pool).await;

        let sub = tmp.path().join("docs");
        std::fs::create_dir(&sub).unwrap();
        let err = add(sub).await.expect_err("a subfolder is refused");
        let top = crate::core::home_path::abbreviate(&tmp.path().canonicalize().unwrap());
        assert!(err.ends_with(&format!(": {top}")), "{err}");

        let after = the_repository(&pool).await;
        assert_eq!((after.id, after.path), (before.id, before.path));

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn rejected_remove_emits_nothing() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());

        let err = manage_repositories_impl(
            &pool,
            &bus,
            std::path::Path::new("/"),
            &serde_json::json!({ "action": "remove", "name": "ghost" }),
            Uuid::new_v4(),
        )
        .await
        .expect_err("unknown repo name is rejected");
        assert!(err.contains("no repository found"), "{err}");

        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'RepositoryRemoved'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 0);

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn remove_never_picks_between_two_repositories_of_one_name() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let mut ids = Vec::new();
        for path in ["/srv/one", "/srv/two"] {
            let repo = RepositoryStore::register(&pool, &bus, "Example", path, None, None, None)
                .await
                .unwrap();
            ids.push(repo.id);
        }
        let remove = |name: String| {
            let (pool, bus) = (&pool, &bus);
            async move {
                manage_repositories_impl(
                    pool,
                    bus,
                    std::path::Path::new("/"),
                    &serde_json::json!({ "action": "remove", "name": name }),
                    Uuid::new_v4(),
                )
                .await
            }
        };

        for name in ["Example", "example"] {
            let refused = remove(name.into()).await.expect_err("the name fits two");
            for id in &ids {
                assert!(refused.contains(&id.to_string()), "{refused}");
            }
            assert!(refused.contains("/srv/one") && refused.contains("/srv/two"));
        }
        assert_eq!(RepositoryStore::list(&pool).await.unwrap().len(), 2);

        let removed = remove(ids[0].to_string()).await.unwrap();
        assert!(removed.contains("/srv/one"), "{removed}");
        let left = RepositoryStore::list(&pool).await.unwrap();
        assert_eq!(left.iter().map(|r| r.id).collect::<Vec<_>>(), ids[1..]);

        teardown_test_db(&db_name).await;
    }
}
