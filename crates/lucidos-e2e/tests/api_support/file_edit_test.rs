use crate::support::{base_url, unique_marker, user_client, workspace_path};

fn write_file_to_disk(path: &str, content: &str) {
    let full_path = workspace_path().join("data/artifacts").join(path);
    if let Some(parent) = full_path.parent() {
        std::fs::create_dir_all(parent).expect("Failed to create parent dirs");
    }
    std::fs::write(&full_path, content).expect("Failed to write test file");
}

struct RemoveOnDrop(std::path::PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn read_artifact(client: &reqwest::Client, path: &str) -> String {
    let url = format!("{}/api/v1/data/artifacts/{}", base_url(), path);
    client
        .get(&url)
        .send()
        .await
        .expect("Read request failed")
        .text()
        .await
        .expect("Failed to read body")
}

async fn post_file_edit(client: &reqwest::Client, body: serde_json::Value) -> reqwest::Response {
    let url = format!("{}/api/v1/data/edit", base_url());
    client
        .post(&url)
        .json(&body)
        .send()
        .await
        .expect("Edit request failed")
}

#[tokio::test]
async fn edit_json_and_text_modes() {
    let client = user_client().await;
    let _tree = crate::support::workspace_tree_lock().read().await;

    let json_marker = unique_marker("edit-json");
    let json_path = format!("{}.json", json_marker);

    write_file_to_disk(&json_path, &format!(r#"{{"title": "{}"}}"#, json_marker));

    let resp = post_file_edit(
        &client,
        serde_json::json!({
            "path": format!("artifacts/{}", json_path),
            "operations": [{ "json_path": "title", "json_value": "updated" }]
        }),
    )
    .await;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.expect("Invalid JSON");
    assert_eq!(status, 200, "JSON mode failed: {:?}", body);
    assert_eq!(body["success"], true);

    let content = read_artifact(&client, &json_path).await;
    let doc: serde_json::Value = serde_json::from_str(&content).expect("Not valid JSON");
    assert_eq!(doc["title"], "updated");

    let text_marker = unique_marker("edit-text");
    let text_path = format!("{}.md", text_marker);

    write_file_to_disk(&text_path, &format!("hello {}", text_marker));

    let resp = post_file_edit(
        &client,
        serde_json::json!({
            "path": format!("artifacts/{}", text_path),
            "operations": [{ "find": "hello", "replace": "goodbye" }]
        }),
    )
    .await;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.expect("Invalid JSON");
    assert_eq!(status, 200, "Text mode failed: {:?}", body);
    assert_eq!(body["success"], true);

    let content = read_artifact(&client, &text_path).await;
    assert!(
        content.contains("goodbye"),
        "Expected 'goodbye' in: {}",
        content
    );
    assert!(
        !content.contains("hello"),
        "Expected no 'hello' in: {}",
        content
    );
}

#[tokio::test]
async fn edit_empty_path_returns_400() {
    let client = user_client().await;
    let resp = post_file_edit(
        &client,
        serde_json::json!({
            "path": "",
            "operations": [{ "json_path": "title", "json_value": "x" }]
        }),
    )
    .await;
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn edit_path_traversal_returns_400() {
    let client = user_client().await;
    let resp = post_file_edit(
        &client,
        serde_json::json!({
            "path": "../etc/passwd",
            "operations": [{ "find": "root", "replace": "hacked" }]
        }),
    )
    .await;
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn edit_file_not_found_returns_400() {
    let client = user_client().await;
    let marker = unique_marker("edit-notfound");
    let resp = post_file_edit(
        &client,
        serde_json::json!({
            "path": format!("artifacts/{}-nonexistent.json", marker),
            "operations": [{ "json_path": "title", "json_value": "x" }]
        }),
    )
    .await;
    assert_eq!(resp.status(), 400);
    let body: serde_json::Value = resp.json().await.expect("Invalid JSON");
    assert!(body["error"].as_str().unwrap().contains("not found"));
}

#[tokio::test]
async fn edit_old_string_not_found_returns_400() {
    let client = user_client().await;
    let marker = unique_marker("edit-nomatch");
    let path = format!("{}.md", marker);

    let _tree = crate::support::workspace_tree_lock().read().await;
    write_file_to_disk(&path, "some content");
    let _uncommitted = RemoveOnDrop(workspace_path().join("data/artifacts").join(&path));

    let resp = post_file_edit(
        &client,
        serde_json::json!({
            "path": format!("artifacts/{}", path),
            "operations": [{ "find": "nonexistent string", "replace": "replacement" }]
        }),
    )
    .await;
    assert_eq!(resp.status(), 400);
    let body: serde_json::Value = resp.json().await.expect("Invalid JSON");
    assert!(body["error"].as_str().unwrap().contains("not found"));
}

#[tokio::test]
async fn concurrent_json_edits_to_one_file_all_land() {
    let client = user_client().await;
    let _tree = crate::support::workspace_tree_lock().read().await;
    let marker = unique_marker("edit-concurrent");
    let path = format!("{}.json", marker);
    let seed: serde_json::Map<String, serde_json::Value> = (0..8)
        .map(|i| (format!("key{i}"), serde_json::Value::Null))
        .collect();
    write_file_to_disk(&path, &serde_json::Value::Object(seed).to_string());

    let edits = (0..8).map(|i| {
        let client = client.clone();
        let path = path.clone();
        async move {
            post_file_edit(
                &client,
                serde_json::json!({
                    "path": format!("artifacts/{path}"),
                    "operations": [{ "json_path": format!("key{i}"), "json_value": i }]
                }),
            )
            .await
            .status()
        }
    });
    for status in futures::future::join_all(edits).await {
        assert_eq!(status, 200);
    }

    let content = read_artifact(&client, &path).await;
    let doc: serde_json::Value = serde_json::from_str(&content).expect("Not valid JSON");
    for i in 0..8 {
        assert_eq!(doc[format!("key{i}")], i, "key{i} was lost: {content}");
    }
}

fn versions_in_history(path: &str) -> Vec<String> {
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(workspace_path())
            .output()
            .expect("git should run");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    let (listed, commits) = git(&["log", "--format=%H", "--", path]);
    assert!(listed, "git log failed for {path}");
    commits
        .lines()
        .filter_map(|commit| {
            let (exists, content) = git(&["show", &format!("{commit}:{path}")]);
            exists.then_some(content)
        })
        .collect()
}

#[tokio::test]
async fn an_app_write_and_delete_keep_an_edit_nobody_committed() {
    let client = user_client().await;
    let _tree = crate::support::workspace_tree_lock().read().await;
    let path = format!("{}.md", unique_marker("keep-edit"));
    let url = format!("{}/api/v1/data/artifacts/{path}", base_url());
    let in_repo = format!("data/artifacts/{path}");

    let put = |body: &'static str| client.put(&url).body(body).send();
    assert_eq!(put("first").await.unwrap().status(), 200);

    write_file_to_disk(&path, "edited before the write");
    let written = put("second").await.unwrap();
    assert_eq!(written.status(), 200);
    let reply: serde_json::Value = written.json().await.unwrap();
    assert!(reply.get("previous_version_kept").is_none(), "{reply}");
    assert_eq!(read_artifact(&client, &path).await, "second");

    write_file_to_disk(&path, "edited before the delete");
    let deleted = client.delete(&url).send().await.unwrap();
    assert_eq!(deleted.status(), 200);
    assert!(!workspace_path().join(&in_repo).exists());

    assert_eq!(
        versions_in_history(&in_repo),
        [
            "edited before the delete",
            "second",
            "edited before the write",
            "first",
        ]
    );
}
