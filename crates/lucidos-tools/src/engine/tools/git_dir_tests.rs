//! No tool that writes a file reaches a repository's `.git`.

use super::engine_on;
use crate::engine::tools::files::FileToolExt as _;
use crate::engine::tools::http::ToolsHttpExt as _;
use crate::engine::tools::image::ImageExt as _;
use crate::engine::tools::import::ImportExt as _;
use crate::test_support::{setup_test_db, teardown_test_db};
use serde_json::json;
use std::os::unix::fs::symlink;
use uuid::Uuid;

const KEPT: &str = "[core]\n";

#[tokio::test]
async fn no_writing_tool_changes_a_file_inside_git() {
    let (pool, db) = setup_test_db().await;
    let ws = tempfile::tempdir().unwrap();
    let engine = engine_on(&db, ws.path()).await;
    let thread = Uuid::new_v4();
    let nested = engine.workspace_path().join("data/artifacts/repo");
    let scratch = engine.workspace_path().join(".lucidos/tmp/repo");
    for repo in [&nested, &scratch] {
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/config"), KEPT).unwrap();
        symlink(".git", repo.join("linked")).unwrap();
    }
    std::fs::write(nested.join("seed.md"), "planted").unwrap();

    let mut replies = Vec::new();
    for repo in ["artifacts/repo", ".lucidos/tmp/repo"] {
        for path in ["linked/config", ".git/config", ".git/hooks/post-checkout"] {
            let path = format!("{repo}/{path}");
            for (tool, args) in [
                ("write_file", json!({ "path": path, "content": "planted" })),
                (
                    "edit_file",
                    json!({ "path": path, "old_string": "core", "new_string": "planted" }),
                ),
                (
                    "copy_file",
                    json!({ "source": "artifacts/repo/seed.md", "destination": path }),
                ),
                ("delete_file", json!({ "path": path })),
            ] {
                let reply = engine.execute_file_tool(tool, &args, thread, None).await;
                replies.push((format!("{tool} {path}"), reply.is_err()));
            }
        }
    }

    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(1, 1)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let blob =
        crate::core::blobs::write_blob_for_test(engine.workspace_path(), png.get_ref()).unwrap();
    sqlx::query(
        "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
         VALUES ($1, 'MessageReceived', $2, $3, 'thread', $3::text)",
    )
    .bind(Uuid::new_v4())
    .bind(json!({ "text": "hi", "user_image_hashes": [blob.hash] }))
    .bind(thread)
    .execute(engine.pool())
    .await
    .unwrap();
    for (path, refused) in [
        ("artifacts/repo/.git/config", true),
        ("artifacts/a.png", false),
    ] {
        let args = json!({ "image": "thread:1", "path": path });
        let saved = engine.execute_save_thread_image(&args, thread).await;
        replies.push((
            format!("save_thread_image {path}"),
            saved.is_err() == refused,
        ));
    }

    let app = axum::Router::new().fallback(|| async { "planted" });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for (target, path) in [
        ("temp_path", "repo/.git/config"),
        ("output_path", "artifacts/repo/.git/config"),
    ] {
        let client = reqwest::Client::builder()
            .no_proxy()
            .resolve("api.example.com", addr)
            .build()
            .unwrap();
        let url = format!("http://api.example.com:{}/", addr.port());
        let args = json!({ "method": "GET", "url": url, target: path });
        let reply = engine.execute_http_tool_with_client(&args, thread, client);
        replies.push((format!("http {target}"), reply.await.is_err()));
    }
    server.abort();

    let source = tempfile::tempdir().unwrap();
    git2::Repository::init(source.path()).unwrap();
    let args = json!({
        "url": source.path(),
        "destination": ".lucidos/tmp/repo/.git/modules",
    });
    let cloned = engine.execute_import_tool("git_clone", &args, "", thread);
    replies.push(("git_clone".into(), cloned.await.is_err()));

    let taken: Vec<_> = replies.iter().filter(|(_, refused)| !refused).collect();
    for repo in [&nested, &scratch] {
        let config = std::fs::read_to_string(repo.join(".git/config")).ok();
        assert_eq!(
            config.as_deref(),
            Some(KEPT),
            "changed; accepted: {taken:?}"
        );
        let left = std::fs::read_dir(repo.join(".git")).unwrap().count();
        assert_eq!(left, 1, "a file was added; accepted: {taken:?}");
    }
    assert!(taken.is_empty(), "{taken:?}");

    for path in ["artifacts/repo/.gitignore", "artifacts/repo/.github/ci.yml"] {
        let args = json!({ "path": path, "content": "target/" });
        let reply = engine.execute_file_tool("write_file", &args, thread, None);
        reply.await.unwrap_or_else(|e| panic!("{path}: {e}"));
    }
    engine.pool().close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}
