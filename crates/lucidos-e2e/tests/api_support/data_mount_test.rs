use crate::support::{base_url, http_client, unique_marker, workspace_path};

#[tokio::test]
async fn media_shape_reads_workspace_video_only() {
    let client = crate::support::user_client().await;
    let dir = format!("artifacts/{}", unique_marker("shape"));
    let path = format!("{dir}/clip.mov");
    let mut clip = b"\0\0\0\x6cmoov\0\0\0\x64trak\0\0\0\x5ctkhd".to_vec();
    clip.resize(100, 0);
    clip[65] = 1;
    clip[81] = 1;
    clip.extend_from_slice(&[0, 48, 0, 0, 0, 96, 0, 0]);
    crate::support::write_data_fixture(&client, &path, std::str::from_utf8(&clip).unwrap())
        .await
        .unwrap();
    let url = format!("{}/api/v1/media/shape", base_url());
    let response = client
        .get(&url)
        .query(&[("path", &path)])
        .send()
        .await
        .unwrap();
    crate::support::remove_data_fixtures(&client, &dir, &[path]).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        serde_json::json!({"width":48,"height":96})
    );
    let refused = client
        .get(url)
        .query(&[("path", "../clip.mov")])
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 404);
}

fn write_data_file(rel: &str, body: &str) -> std::path::PathBuf {
    let path = workspace_path().join("data").join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("Failed to create parent dirs");
    }
    std::fs::write(&path, body).expect("Failed to write test file");
    path
}

#[tokio::test]
async fn the_data_mount_serves_artifacts_and_refuses_everything_else() {
    let client = http_client();
    let _tree = crate::support::workspace_tree_lock().read().await;

    let marker = unique_marker("mount");
    let allowed = write_data_file(&format!("artifacts/{marker}.txt"), "served");
    let refused = write_data_file(&format!("blobs/{marker}/secret.txt"), "not served");

    let resp = client
        .get(format!("{}/data/artifacts/{marker}.txt", base_url()))
        .send()
        .await
        .expect("allowed read failed");
    assert_eq!(resp.status(), 200, "an artifact must still be served");
    assert_eq!(resp.text().await.unwrap(), "served");

    let resp = client
        .get(format!("{}/data/blobs/{marker}/secret.txt", base_url()))
        .send()
        .await
        .expect("refused read failed");
    assert_eq!(
        resp.status(),
        404,
        "a file under a non-allowlisted prefix must not be served, even though \
         it is on disk"
    );

    let _ = std::fs::remove_file(&allowed);
    let _ = std::fs::remove_file(&refused);
    let _ = std::fs::remove_dir(refused.parent().unwrap());
}
