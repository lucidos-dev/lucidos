use crate::support::{
    base_url, db_url, encoded_jpeg, png_bytes, sha256_hex, user_client, workspace_path,
};
use reqwest::multipart::{Form, Part};
use serde_json::json;
use uuid::Uuid;

fn threads_url() -> String {
    format!("{}/api/v1/threads", base_url())
}

fn blobs_url(thread_id: &Uuid) -> String {
    format!("{}/api/v1/threads/{}/blobs", base_url(), thread_id)
}

fn blob_url(hash: &str) -> String {
    format!("{}/api/v1/blobs/{}", base_url(), hash)
}

fn blob_preview_url(hash: &str) -> String {
    format!("{}/api/v1/blobs/{}/preview", base_url(), hash)
}

fn jpeg_form(bytes: Vec<u8>) -> Form {
    Form::new().part(
        "file",
        Part::bytes(bytes)
            .file_name("test.jpg")
            .mime_str("image/jpeg")
            .unwrap(),
    )
}

async fn create_thread(client: &reqwest::Client, mode: &str) -> Uuid {
    let id = Uuid::new_v4();
    let resp = client
        .post(threads_url())
        .json(&json!({ "id": id, "mode": mode }))
        .send()
        .await
        .expect("POST /threads failed");
    assert!(
        resp.status().is_success(),
        "thread creation failed: {}",
        resp.status()
    );
    id
}

fn png_form() -> Form {
    Form::new().part(
        "file",
        Part::bytes(png_bytes())
            .file_name("test.png")
            .mime_str("image/png")
            .unwrap(),
    )
}

#[tokio::test]
async fn post_blob_returns_hash_and_writes_file() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;
    let bytes = png_bytes();
    let expected_hash = sha256_hex(&bytes);

    let resp = client
        .post(blobs_url(&thread_id))
        .multipart(png_form())
        .send()
        .await
        .expect("POST /blobs failed");
    assert_eq!(resp.status(), 201, "POST /blobs should return 201");

    let body: serde_json::Value = resp.json().await.expect("response is not JSON");
    assert_eq!(body["hash"], expected_hash);
    assert_eq!(body["mime"], "image/png");
    assert_eq!(body["byte_size"], bytes.len());

    let blob_path = workspace_path()
        .join("data/blobs")
        .join(&expected_hash[..2])
        .join(format!("{expected_hash}.png"));
    assert!(
        blob_path.exists(),
        "blob file should exist on disk at {}",
        blob_path.display()
    );
    let on_disk = std::fs::read(&blob_path).expect("read blob");
    assert_eq!(on_disk, bytes, "on-disk bytes must equal upload");
}

#[tokio::test]
async fn post_blob_idempotent_on_same_bytes() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;

    let r1 = client
        .post(blobs_url(&thread_id))
        .multipart(png_form())
        .send()
        .await
        .expect("first POST failed");
    assert!(
        r1.status().is_success(),
        "first upload failed: {}",
        r1.status()
    );
    let h1: serde_json::Value = r1.json().await.unwrap();

    let r2 = client
        .post(blobs_url(&thread_id))
        .multipart(png_form())
        .send()
        .await
        .expect("second POST failed");
    assert!(
        r2.status().is_success(),
        "second upload failed: {}",
        r2.status()
    );
    let h2: serde_json::Value = r2.json().await.unwrap();

    assert_eq!(h1["hash"], h2["hash"], "same bytes must produce same hash");
}

#[tokio::test]
async fn post_blob_rejects_non_image_with_unsupported_mime() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;

    let form = Form::new().part(
        "file",
        Part::bytes(b"plain text not an image".to_vec())
            .file_name("notes.txt")
            .mime_str("text/plain")
            .unwrap(),
    );
    let resp = client
        .post(blobs_url(&thread_id))
        .multipart(form)
        .send()
        .await
        .expect("POST failed");
    assert_eq!(
        resp.status(),
        415,
        "non-image upload should be 415 Unsupported Media Type"
    );
}

#[tokio::test]
async fn post_blob_names_the_uploaded_format_in_its_415() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;

    let form = Form::new().part(
        "file",
        Part::bytes(b"%PDF-1.7".to_vec())
            .file_name("report.pdf")
            .mime_str("image/png")
            .unwrap(),
    );
    let resp = client
        .post(blobs_url(&thread_id))
        .multipart(form)
        .send()
        .await
        .expect("POST failed");
    assert_eq!(resp.status(), 415, "a PDF is outside the allowlist");

    let body: serde_json::Value = resp.json().await.unwrap();
    let error = body["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("PDF"),
        "the 415 must name the format, got: {error}"
    );
    assert!(
        !error.contains("webp"),
        "the 415 must not recite the allowlist, got: {error}"
    );
}

#[tokio::test]
async fn post_blob_preserves_tiff_bytes_and_serves_a_jpeg_preview() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;
    let mut buffer = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(4, 2)
        .write_to(&mut buffer, image::ImageFormat::Tiff)
        .unwrap();
    let tiff = buffer.into_inner();
    let hash = sha256_hex(&tiff);
    let part = Part::bytes(tiff.clone()).file_name("tiny.tiff");
    let response = client
        .post(blobs_url(&thread_id))
        .multipart(Form::new().part("file", part))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["hash"], hash);
    assert_eq!(body["mime"], "image/tiff");

    let original = client.get(blob_url(&hash)).send().await.unwrap();
    assert_eq!(original.bytes().await.unwrap().as_ref(), tiff.as_slice());
    let preview = client.get(blob_preview_url(&hash)).send().await.unwrap();
    assert_eq!(preview.status(), 200);
    assert_eq!(preview.headers()["content-type"], "image/jpeg");
    assert_eq!(
        image::load_from_memory(&preview.bytes().await.unwrap())
            .unwrap()
            .width(),
        4
    );
}

#[tokio::test]
async fn post_blob_calls_an_empty_upload_empty() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;

    let form = Form::new().part(
        "file",
        Part::bytes(Vec::new())
            .file_name("image.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let resp = client
        .post(blobs_url(&thread_id))
        .multipart(form)
        .send()
        .await
        .expect("POST failed");
    assert_eq!(resp.status(), 415, "zero bytes are not an image");

    let body: serde_json::Value = resp.json().await.unwrap();
    let error = body["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("empty"),
        "the 415 must say the upload was empty, got: {error}"
    );
}

#[tokio::test]
async fn post_blob_rejects_missing_thread() {
    let client = user_client().await;
    let bogus = Uuid::new_v4();
    let resp = client
        .post(blobs_url(&bogus))
        .multipart(png_form())
        .send()
        .await
        .expect("POST failed");
    assert_eq!(
        resp.status(),
        404,
        "upload to nonexistent thread should be 404"
    );
}

#[tokio::test]
async fn post_blob_rejects_discarded_thread() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;
    let del = client
        .delete(format!("{}/api/v1/threads/{}", base_url(), thread_id))
        .send()
        .await
        .expect("DELETE failed");
    assert!(del.status().is_success(), "DELETE failed: {}", del.status());

    let resp = client
        .post(blobs_url(&thread_id))
        .multipart(png_form())
        .send()
        .await
        .expect("POST failed");
    assert_eq!(
        resp.status(),
        410,
        "upload to discarded thread should be 410 Gone"
    );
}

#[tokio::test]
async fn post_blob_emits_image_uploaded_event() {
    let client = user_client().await;
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("connect to e2e db");
    let thread_id = create_thread(&client, "lucidos").await;
    let expected_hash = sha256_hex(&png_bytes());

    let resp = client
        .post(blobs_url(&thread_id))
        .multipart(png_form())
        .send()
        .await
        .expect("POST failed");
    assert!(resp.status().is_success());

    let row: Option<(serde_json::Value,)> = sqlx::query_as(
        "SELECT payload FROM events WHERE event_type = 'ImageUploaded' AND aggregate_id = $1",
    )
    .bind(thread_id.to_string())
    .fetch_optional(&pool)
    .await
    .expect("query");
    let (payload,) = row.expect("ImageUploaded event must exist for the thread");
    assert_eq!(payload["hash"], expected_hash);
    assert_eq!(payload["mime"], "image/png");
    assert_eq!(payload["byte_size"], png_bytes().len());
}

#[tokio::test]
async fn get_blob_returns_bytes_with_mime_after_upload() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;
    let bytes = png_bytes();

    let upload = client
        .post(blobs_url(&thread_id))
        .multipart(png_form())
        .send()
        .await
        .expect("upload failed");
    assert!(upload.status().is_success());
    let hash = upload.json::<serde_json::Value>().await.unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = client
        .get(blob_url(&hash))
        .send()
        .await
        .expect("GET failed");
    assert_eq!(resp.status(), 200, "GET should be 200");
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/png"),
        "GET must set Content-Type from sniffed mime"
    );
    let returned = resp.bytes().await.expect("read body").to_vec();
    assert_eq!(returned, bytes, "GET must return the uploaded bytes");
}

#[tokio::test]
async fn get_blob_sets_immutable_cache_header() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;
    let upload = client
        .post(blobs_url(&thread_id))
        .multipart(png_form())
        .send()
        .await
        .expect("upload failed");
    let hash = upload.json::<serde_json::Value>().await.unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = client
        .get(blob_url(&hash))
        .send()
        .await
        .expect("GET failed");
    let cache = resp
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        cache.contains("immutable") && cache.contains("max-age=31536000"),
        "Cache-Control must declare immutable and 1y max-age, got: {cache:?}"
    );
}

#[tokio::test]
async fn get_blob_returns_404_for_unknown_hash() {
    let client = user_client().await;
    let bogus = "0".repeat(64);
    let resp = client
        .get(blob_url(&bogus))
        .send()
        .await
        .expect("GET failed");
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn get_blob_returns_404_for_malformed_hash() {
    let client = user_client().await;
    let resp = client
        .get(blob_url("..%2F..%2Fetc%2Fpasswd"))
        .send()
        .await
        .expect("GET failed");
    assert_ne!(resp.status(), 200);
    let resp = client
        .get(blob_url("short"))
        .send()
        .await
        .expect("GET failed");
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn get_blob_preview_downscales_large_image_to_jpeg() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;
    let bytes = encoded_jpeg(4000, 3000);
    let upload = client
        .post(blobs_url(&thread_id))
        .multipart(jpeg_form(bytes.clone()))
        .send()
        .await
        .expect("upload failed");
    assert!(upload.status().is_success());
    let hash = upload.json::<serde_json::Value>().await.unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = client
        .get(blob_preview_url(&hash))
        .send()
        .await
        .expect("GET preview failed");
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/jpeg"),
        "preview is always JPEG"
    );

    let returned = resp.bytes().await.expect("read body").to_vec();
    assert!(
        returned.len() < bytes.len(),
        "preview should be smaller than original ({} >= {})",
        returned.len(),
        bytes.len()
    );

    let img = image::load_from_memory(&returned).expect("preview must decode as JPEG");
    assert_eq!(
        (img.width(), img.height()),
        (2048, 1536),
        "long edge clamped to 2048, aspect preserved"
    );
}

#[tokio::test]
async fn get_blob_preview_serves_original_when_image_within_cap() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;
    let bytes = png_bytes();
    let upload = client
        .post(blobs_url(&thread_id))
        .multipart(png_form())
        .send()
        .await
        .expect("upload failed");
    let hash = upload.json::<serde_json::Value>().await.unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = client
        .get(blob_preview_url(&hash))
        .send()
        .await
        .expect("GET preview failed");
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/png"),
        "small image: serve original mime"
    );
    let returned = resp.bytes().await.expect("read body").to_vec();
    assert_eq!(
        returned, bytes,
        "small image: returned bytes match original"
    );
}

#[tokio::test]
async fn get_blob_preview_returns_404_for_unknown_hash() {
    let client = user_client().await;
    let bogus = "0".repeat(64);
    let resp = client
        .get(blob_preview_url(&bogus))
        .send()
        .await
        .expect("GET failed");
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn get_blob_preview_sets_immutable_cache_header() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;
    let upload = client
        .post(blobs_url(&thread_id))
        .multipart(png_form())
        .send()
        .await
        .expect("upload failed");
    let hash = upload.json::<serde_json::Value>().await.unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = client
        .get(blob_preview_url(&hash))
        .send()
        .await
        .expect("GET preview failed");
    let cache = resp
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        cache.contains("immutable") && cache.contains("max-age=31536000"),
        "Cache-Control must declare immutable and 1y max-age, got: {cache:?}"
    );
}

#[tokio::test]
async fn post_blob_pregenerates_preview_in_background_for_large_image() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;
    let bytes = encoded_jpeg(4000, 3000);

    let upload = client
        .post(blobs_url(&thread_id))
        .multipart(jpeg_form(bytes))
        .send()
        .await
        .expect("upload failed");
    assert!(
        upload.status().is_success(),
        "upload failed: {}",
        upload.status()
    );
    let hash = upload.json::<serde_json::Value>().await.unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();

    let cache_path = workspace_path()
        .join(".lucidos/blob-previews")
        .join(&hash[..2])
        .join(format!(
            "{hash}-{}.jpg",
            lucidos_engine::core::blobs::PREVIEW_MAX_EDGE
        ));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if cache_path.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!(
        "preview cache file should exist after background pre-generation: {}",
        cache_path.display()
    );
}

#[tokio::test]
async fn post_blob_returns_quickly_even_when_pregeneration_is_slow() {
    let client = user_client().await;
    let thread_id = create_thread(&client, "lucidos").await;
    let bytes = encoded_jpeg(4000, 3000);

    let start = std::time::Instant::now();
    let upload = client
        .post(blobs_url(&thread_id))
        .multipart(jpeg_form(bytes))
        .send()
        .await
        .expect("upload failed");
    let elapsed = start.elapsed();
    assert!(upload.status().is_success());

    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "POST /blobs took {elapsed:?} — preview pre-generation must not block the response"
    );
}

fn chat_url() -> String {
    format!("{}/api/v1/chat/stream", base_url())
}

fn inline_image(bytes: &[u8]) -> serde_json::Value {
    use base64::Engine as _;
    json!({ "base64": base64::engine::general_purpose::STANDARD.encode(bytes) })
}

#[tokio::test]
async fn chat_stream_refuses_an_inline_pdf_like_an_upload_and_starts_nothing() {
    let client = user_client().await;
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("connect to e2e db");
    let thread_id = Uuid::new_v4();
    let pdf = b"%PDF-1.7";

    let resp = client
        .post(chat_url())
        .json(&json!({
            "message": "what is in this image?",
            "mode": "human",
            "thread_id": thread_id,
            "new_thread": true,
            "images": [inline_image(&png_bytes()), inline_image(pdf)],
        }))
        .send()
        .await
        .expect("POST /chat/stream failed");
    assert_eq!(resp.status(), 415, "a PDF is outside the allowlist");
    let body: serde_json::Value = resp.json().await.unwrap();
    let error = body["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("PDF"),
        "the 415 names the format, got: {error}"
    );

    let (rows,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_one(&pool)
            .await
            .expect("query");
    assert_eq!(rows, 0, "a refused image must not leave a thread behind");
}

#[tokio::test]
async fn chat_stream_stores_an_inline_image_under_its_sniffed_format() {
    let client = user_client().await;
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("connect to e2e db");
    let thread_id = Uuid::new_v4();
    let bytes = png_bytes();
    let expected_hash = sha256_hex(&bytes);
    let mut image = inline_image(&bytes);
    image["mime_type"] = json!("image/jpeg");

    let resp = client
        .post(chat_url())
        .json(&json!({
            "message": "what is in this image?",
            "mode": "human",
            "thread_id": thread_id,
            "new_thread": true,
            "images": [image],
        }))
        .send()
        .await
        .expect("POST /chat/stream failed");
    assert_eq!(resp.status(), 200, "a PNG is accepted, whatever its label");

    let blob_path = workspace_path()
        .join("data/blobs")
        .join(&expected_hash[..2])
        .join(format!("{expected_hash}.png"));
    assert!(
        blob_path.exists(),
        "stored as a PNG at {}",
        blob_path.display()
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let row: Option<(serde_json::Value,)> = sqlx::query_as(
            "SELECT payload FROM events WHERE event_type = 'MessageReceived' AND thread_id = $1",
        )
        .bind(thread_id)
        .fetch_optional(&pool)
        .await
        .expect("query");
        if let Some((payload,)) = row {
            assert_eq!(payload["user_image_hashes"], json!([expected_hash]));
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "MessageReceived never landed for {thread_id}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}
