use super::*;
use crate::test_support::{setup_test_db, teardown_test_db};
use serde_json::json;

const BEFORE: &str = "keep this line\n";

#[tokio::test]
async fn an_edit_without_replacement_text_changes_nothing() {
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let checkout = tempfile::tempdir().unwrap();
    let engine = engine_on(&db, workspace.path()).await;
    let thread = uuid::Uuid::new_v4();

    git2::Repository::init(checkout.path()).unwrap();
    crate::core::repositories::RepositoryStore::register(
        &engine.pool,
        &engine.event_bus,
        "example-repo",
        &checkout.path().to_string_lossy(),
        None,
        None,
        None,
    )
    .await
    .unwrap();

    let in_data = workspace.path().join("data/knowhow/notes.md");
    std::fs::create_dir_all(in_data.parent().unwrap()).unwrap();
    let in_repo = checkout.path().join("notes.md");

    for (file, mut args) in [
        (&in_data, json!({ "path": "knowhow/notes.md" })),
        (
            &in_repo,
            json!({ "path": "notes.md", "repo": "example-repo", "commit": false }),
        ),
    ] {
        std::fs::write(file, BEFORE).unwrap();
        args["old_string"] = json!("this ");

        for bad in [None, Some(json!(7)), Some(json!(null))] {
            let mut args = args.clone();
            if let Some(bad) = bad {
                args["new_string"] = bad;
            }
            let refused = engine
                .execute_file_tool("edit_file", &args, thread, None)
                .await
                .expect_err("an edit without replacement text must be refused")
                .to_string();
            assert!(refused.contains("new_string"), "{refused}");
            assert_eq!(std::fs::read_to_string(file).unwrap(), BEFORE);
        }

        args["new_string"] = json!("");
        engine
            .execute_file_tool("edit_file", &args, thread, None)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), "keep line\n");
    }

    engine.pool.close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_edit_in_a_repository_whose_name_two_share_changes_neither() {
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let engine = engine_on(&db, workspace.path()).await;
    let checkouts = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let mut ids = Vec::new();
    for checkout in &checkouts {
        git2::Repository::init(checkout.path()).unwrap();
        std::fs::write(checkout.path().join("notes.md"), BEFORE).unwrap();
        let repo = crate::core::repositories::RepositoryStore::register(
            &engine.pool,
            &engine.event_bus,
            "example-repo",
            &checkout.path().to_string_lossy(),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        ids.push(repo.id.to_string());
    }
    let edit = |repo: String| {
        json!({
            "repo": repo, "path": "notes.md", "commit": false,
            "old_string": "this ", "new_string": "that ",
        })
    };
    let thread = uuid::Uuid::new_v4();

    let refused = engine
        .execute_file_tool("edit_file", &edit("example-repo".into()), thread, None)
        .await
        .expect_err("the name fits two repositories")
        .to_string();
    for id in &ids {
        assert!(refused.contains(id), "{refused}");
    }
    for checkout in &checkouts {
        let text = std::fs::read_to_string(checkout.path().join("notes.md")).unwrap();
        assert_eq!(text, BEFORE);
    }

    engine
        .execute_file_tool("edit_file", &edit(ids[1].clone()), thread, None)
        .await
        .unwrap();
    let text = std::fs::read_to_string(checkouts[1].path().join("notes.md")).unwrap();
    assert_eq!(text, "keep that line\n");

    engine.pool.close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}
