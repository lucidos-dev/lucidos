use super::*;
use crate::engine::provider_test_support::TestProviders;
use crate::engine::tools::image::ImageExt as _;
use crate::llm::provider_factory::ImageResult;
use crate::llm::{ImageProvider, ImageSize};
use crate::test_support::{setup_test_db, teardown_test_db};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Default)]
struct CountingImages {
    calls: AtomicUsize,
    folder_made_during_the_call: Option<PathBuf>,
}

#[async_trait::async_trait]
impl ImageProvider for CountingImages {
    async fn generate(
        &self,
        _: &str,
        _: Vec<Vec<u8>>,
        _: ImageSize,
        _: crate::llm::metered::CallToken,
    ) -> Result<ImageResult, Box<dyn std::error::Error + Send + Sync>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(folder) = &self.folder_made_during_the_call {
            std::fs::create_dir_all(folder).unwrap();
        }
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        Ok(ImageResult {
            bytes: png.into_inner(),
            mime_type: "image/png".into(),
            input_tokens: None,
            output_tokens: None,
            model: "test-image".into(),
        })
    }

    fn supports_multi_image(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "test"
    }
}

fn commits(workspace: &Path) -> usize {
    let repo = git2::Repository::open(workspace).unwrap();
    let mut walk = repo.revwalk().unwrap();
    walk.push_head().unwrap();
    walk.count()
}

fn images_in(output: &str) -> usize {
    crate::engine::ports::agent_loop::split_tool_result(output)
        .images
        .len()
}

#[tokio::test]
async fn an_unusable_save_path_is_refused_before_the_paid_call() {
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let images = Arc::new(CountingImages::default());
    let providers = TestProviders {
        image: Some(images.clone()),
        ..Default::default()
    };
    let engine = engine_with(&db, workspace.path(), providers).await;
    let thread = uuid::Uuid::new_v4();
    let artifacts = workspace.path().join("data/artifacts");
    std::fs::create_dir_all(artifacts.join("shots")).unwrap();
    std::fs::write(artifacts.join("notes.md"), "uncommitted").unwrap();
    let before = commits(workspace.path());

    for path in [
        "artifacts/shots",
        "artifacts//x.png",
        "artifacts/new/",
        "artifacts/",
        "artifacts/notes.md/x.png",
        "../x.png",
    ] {
        let refused = engine
            .execute_generate_image(
                &json!({ "prompt": "a red square", "save_as_artifact": path }),
                thread,
            )
            .await
            .expect_err(path)
            .to_string();
        assert!(refused.contains(path), "{refused}");
        assert_eq!(images.calls.load(Ordering::SeqCst), 0, "{path}");
    }

    for (calls, blank) in ["", "  "].into_iter().enumerate() {
        let output = engine
            .execute_generate_image(
                &json!({ "prompt": "a red square", "save_as_artifact": blank }),
                thread,
            )
            .await
            .unwrap();
        assert_eq!(images_in(&output), 1);
        assert_eq!(images.calls.load(Ordering::SeqCst), calls + 1);
    }
    assert_eq!(commits(workspace.path()), before);

    let saved = engine
        .execute_generate_image(
            &json!({ "prompt": "a red square", "save_as_artifact": "artifacts/shots/red.png" }),
            thread,
        )
        .await
        .unwrap();
    assert!(saved.contains("saved to artifacts/shots/red.png"));
    assert!(artifacts.join("shots/red.png").is_file());

    engine.pool.close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_image_that_cannot_be_saved_after_the_call_is_still_returned() {
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let images = Arc::new(CountingImages {
        folder_made_during_the_call: Some(workspace.path().join("data/artifacts/red.png")),
        ..Default::default()
    });
    let providers = TestProviders {
        image: Some(images.clone()),
        ..Default::default()
    };
    let engine = engine_with(&db, workspace.path(), providers).await;

    let output = engine
        .execute_generate_image(
            &json!({ "prompt": "a red square", "save_as_artifact": "artifacts/red.png" }),
            uuid::Uuid::new_v4(),
        )
        .await
        .unwrap();

    assert_eq!(images_in(&output), 1);
    assert!(output.contains("not saved"), "the reply hides the failure");
    assert_eq!(images.calls.load(Ordering::SeqCst), 1);

    engine.pool.close().await;
    pool.close().await;
    teardown_test_db(&db).await;
}
