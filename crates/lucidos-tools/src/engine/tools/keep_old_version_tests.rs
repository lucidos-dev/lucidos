use super::engine_on;
use crate::engine::tools::files::FileToolExt as _;
use crate::engine::LucidosEngine;
use crate::test_support::{commit_count, git_history, setup_test_db, teardown_test_db};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const EDIT: &str = "an edit nobody committed";

async fn with_engine<F: std::future::Future>(
    workspace: &Path,
    run: impl FnOnce(std::sync::Arc<LucidosEngine>) -> F,
) {
    let (pool, db) = setup_test_db().await;
    let engine = std::sync::Arc::new(engine_on(&db, workspace).await);
    run(engine.clone()).await;
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn call(engine: &LucidosEngine, tool: &str, args: Value) -> Result<String, String> {
    engine
        .execute_file_tool(tool, &args, uuid::Uuid::new_v4(), None)
        .await
        .map_err(|e| e.to_string())
}

fn put(file: &Path, text: &str) {
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// One call of each writer that lands on `path`.
fn writers(path: &str) -> [(&'static str, Value); 4] {
    [
        ("write_file", json!({ "path": path, "content": "new text" })),
        (
            "edit_file",
            json!({ "path": path, "old_string": "nobody", "new_string": "somebody" }),
        ),
        (
            "copy_file",
            json!({ "source": "artifacts/seed.md", "destination": path }),
        ),
        ("delete_file", json!({ "path": path })),
    ]
}

#[tokio::test]
async fn every_file_tool_keeps_an_uncommitted_edit_in_history() {
    let ws = tempfile::tempdir().unwrap();
    with_engine(ws.path(), |engine| async move {
        let root = engine.workspace_path().to_path_buf();
        put(&root.join("data/artifacts/seed.md"), "seed text");
        for path in [
            "knowhow/note.md",
            "artifacts/note.md",
            "apps/demo/index.html",
        ] {
            for (tool, args) in writers(path) {
                let file = root.join("data").join(path);
                let edit = format!("{EDIT} before {tool}");
                put(&file, &edit);

                let reply = call(&engine, tool, args).await.unwrap();

                assert!(reply.starts_with("[ACTION COMPLETED]"), "{reply}");
                assert!(!reply.contains("No copy of the old version"), "{reply}");
                let texts = git_history(&root, &format!("data/{path}"));
                assert!(texts.contains(&edit), "{tool} on {path} lost it: {texts:?}");
                let now = std::fs::read_to_string(&file).unwrap_or_default();
                assert_ne!(now, edit, "{tool} on {path} changed nothing");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn replacing_a_committed_file_adds_one_commit() {
    let ws = tempfile::tempdir().unwrap();
    with_engine(ws.path(), |engine| async move {
        let root = engine.workspace_path().to_path_buf();
        for text in ["one", "two"] {
            let args = json!({ "path": "knowhow/note.md", "content": text });
            let before = commit_count(&root);
            call(&engine, "write_file", args).await.unwrap();
            assert_eq!(commit_count(&root), before + 1);
        }
    })
    .await;
}

#[tokio::test]
async fn an_ignored_file_is_never_committed_and_the_reply_says_so() {
    let ws = tempfile::tempdir().unwrap();
    with_engine(ws.path(), |engine| async move {
        let root = engine.workspace_path().to_path_buf();
        put(&root.join("data/.gitignore"), "*.secret.md\n");
        put(&root.join("data/artifacts/seed.md"), "seed text");
        for path in ["knowhow/a.secret.md", "apps/demo/a.secret.md"] {
            for (tool, args) in writers(path) {
                put(&root.join("data").join(path), EDIT);

                let reply = call(&engine, tool, args).await.unwrap();

                assert!(
                    reply.contains("No copy of the old version"),
                    "{tool}: {reply}"
                );
                assert!(reply.contains("a.secret.md"), "{tool}: {reply}");
                assert!(git_history(&root, &format!("data/{path}")).is_empty());
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_version_that_cannot_be_kept_stops_every_file_tool() {
    let ws = tempfile::tempdir().unwrap();
    with_engine(ws.path(), |engine| async move {
        let root = engine.workspace_path().to_path_buf();
        put(&root.join("data/artifacts/seed.md"), "seed text");
        put(&root.join(".git/index.lock"), "");
        for path in ["knowhow/note.md", "apps/demo/index.html"] {
            let file = root.join("data").join(path);
            put(&file, EDIT);
            for (tool, args) in writers(path) {
                let refusal = call(&engine, tool, args).await.unwrap_err();
                assert!(refusal.contains("Nothing was "), "{tool}: {refusal}");
                let now = std::fs::read_to_string(&file).unwrap();
                assert_eq!(now, EDIT, "{tool} changed {path}");
            }
        }
    })
    .await;
}

const HOME_CHILD: &str = "LUCIDOS_TEST_HOME_CHILD";

fn child_home() -> Option<PathBuf> {
    std::env::var_os(HOME_CHILD).map(PathBuf::from)
}

/// Runs the named test again in a child process with its own `HOME` and `PATH`.
/// The engine finds `~/.lucidos` through the first and Git through the second.
fn rerun_with_own_home(test: &str, path: Option<&Path>) {
    let home = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "--nocapture"])
        .arg(format!(
            "engine::tools::files::tests::keep_old_version::{test}"
        ))
        .env(HOME_CHILD, home.path())
        .env("HOME", home.path());
    if let Some(path) = path {
        child.env("PATH", path);
    }
    let child = child.output().unwrap();
    let report = String::from_utf8_lossy(&child.stdout);
    let errors = String::from_utf8_lossy(&child.stderr);
    assert!(report.contains("1 passed"), "{report}\n{errors}");
}

#[tokio::test]
async fn a_workspace_inside_the_lucidos_folder_keeps_edits_in_its_own_history() {
    let Some(home) = child_home() else {
        return rerun_with_own_home(
            "a_workspace_inside_the_lucidos_folder_keeps_edits_in_its_own_history",
            None,
        );
    };
    let ws = home.join(".lucidos/workspaces/demo");
    std::fs::create_dir_all(&ws).unwrap();
    with_engine(&ws, |engine| async move {
        let root = engine.workspace_path().to_path_buf();
        put(&root.join("data/artifacts/seed.md"), "seed text");
        for path in ["knowhow/note.md", "apps/demo/index.html"] {
            for (tool, args) in writers(path) {
                let file = root.join("data").join(path);
                let edit = format!("{EDIT} before {tool}");
                put(&file, &edit);

                let reply = call(&engine, tool, args).await.unwrap();

                assert!(!reply.contains("No copy of the old version"), "{reply}");
                let texts = git_history(&root, &format!("data/{path}"));
                assert!(texts.contains(&edit), "{tool} on {path} lost it: {texts:?}");
                if tool != "delete_file" {
                    let now = std::fs::read_to_string(&file).unwrap();
                    assert_eq!(texts.first(), Some(&now), "{tool} left it uncommitted");
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn shared_knowhow_is_kept_without_a_git_program() {
    if let Some(home) = child_home() {
        return shared_knowhow_without_git(&home).await;
    }
    let no_programs = tempfile::tempdir().unwrap();
    rerun_with_own_home(
        "shared_knowhow_is_kept_without_a_git_program",
        Some(no_programs.path()),
    );
}

async fn shared_knowhow_without_git(home: &Path) {
    assert!(std::process::Command::new("git").output().is_err());
    let ws = tempfile::tempdir().unwrap();
    let shared = home.join(".lucidos");
    with_engine(ws.path(), |engine| async move {
        put(
            &engine.workspace_path().join("data/artifacts/seed.md"),
            "seed",
        );
        let _ = std::fs::remove_dir_all(shared.join(".git"));
        let file = shared.join("knowhow/note.md");
        for (tool, args) in writers("knowhow/note.md") {
            let edit = format!("{EDIT} before {tool}");
            put(&file, &edit);

            let reply = call(&engine, tool, args).await.unwrap();

            assert!(!reply.contains("No copy of the old version"), "{reply}");
            let texts = git_history(&shared, "knowhow/note.md");
            assert!(texts.contains(&edit), "{tool} lost it: {texts:?}");
            if tool != "delete_file" {
                let now = std::fs::read_to_string(&file).unwrap();
                assert_eq!(texts.first(), Some(&now), "{tool} left it uncommitted");
            }
        }
        assert!(!file.exists());
    })
    .await;
}
