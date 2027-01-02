use super::engine_on;
use crate::engine::tools::bash::BashExt as _;
use crate::engine::LucidosEngine;
use crate::runtime::agent_sandbox::Sandbox;
use crate::test_support::{git_history, setup_test_db, teardown_test_db};
use serde_json::json;
use std::path::Path;

const NOTE: &str = "data/artifacts/note.md";
const UNSAVED: &str = "may not be in history";

async fn run_bash(engine: &LucidosEngine, command: &str) -> String {
    let args = json!({ "command": command });
    engine
        .execute_bash_tool(&args, uuid::Uuid::new_v4(), &Sandbox::unsandboxed(), None)
        .await
        .unwrap_or_else(|e| e.to_string())
}

fn stage_a_file(root: &Path) {
    std::fs::write(root.join("data/artifacts/staged.md"), "staged").unwrap();
    let repo = git2::Repository::open(root).unwrap();
    let mut index = repo.index().unwrap();
    index
        .add_path(Path::new("data/artifacts/staged.md"))
        .unwrap();
    index.write().unwrap();
}

#[tokio::test]
async fn run_bash_keeps_earlier_edits_and_says_when_it_could_not() {
    let (pool, db) = setup_test_db().await;
    let ws = tempfile::tempdir().unwrap();
    let engine = engine_on(&db, ws.path()).await;
    let root = engine.workspace_path().to_path_buf();

    std::fs::write(root.join(NOTE), "an edit nobody committed").unwrap();
    let reply = run_bash(&engine, "echo replaced > data/artifacts/note.md").await;
    assert!(!reply.contains(UNSAVED), "{reply}");
    assert_eq!(git_history(&root, NOTE), ["an edit nobody committed"]);

    stage_a_file(&root);
    for (command, says) in [("echo it ran", "it ran"), ("exit 3", "exit code 3")] {
        let reply = run_bash(&engine, command).await;
        assert!(reply.contains(says), "{reply}");
        assert!(reply.contains(UNSAVED), "{reply}");
    }
    let sandbox = Sandbox::unsandboxed();
    let args = json!({ "command": "sleep 5", "timeout_secs": 1 });
    let slow = engine.execute_bash_tool(&args, uuid::Uuid::new_v4(), &sandbox, None);
    let reply = slow.await.unwrap_err().to_string();
    assert!(reply.contains("timed out"), "{reply}");
    assert!(reply.contains(UNSAVED), "{reply}");

    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}
