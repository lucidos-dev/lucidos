use super::*;

const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz";

fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.insert(name.clone(), HeaderValue::from_str(value).unwrap());
    }
    map
}

fn write(dir: &std::path::Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

async fn serve(path: &std::path::Path, content_type: &'static str, h: &HeaderMap) -> Response {
    serve_file(&PinnedPath::resolve(path).unwrap(), content_type, h).await
}

async fn body_bytes(response: Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

fn header_of(response: &Response, name: header::HeaderName) -> Option<String> {
    Some(response.headers().get(name)?.to_str().unwrap().to_string())
}

#[tokio::test]
async fn a_full_read_advertises_ranges_and_carries_validators() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "note.md", b"# hello");

    let response = serve(&path, "text/plain", &HeaderMap::new()).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, header::ACCEPT_RANGES).as_deref(),
        Some("bytes")
    );
    assert_eq!(
        header_of(&response, header::CONTENT_TYPE).as_deref(),
        Some("text/plain")
    );
    assert_eq!(
        header_of(&response, header::CONTENT_LENGTH).as_deref(),
        Some("7")
    );
    let etag = header_of(&response, header::ETAG).expect("etag");
    assert!(etag.starts_with("\"7-"), "etag was {etag}");
    let modified = header_of(&response, header::LAST_MODIFIED).expect("last-modified");
    assert!(modified.ends_with(" GMT"), "last-modified was {modified}");
    assert_eq!(body_bytes(response).await, b"# hello");
}

#[tokio::test]
async fn a_mid_file_range_serves_only_that_slice() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);

    let response = serve(
        &path,
        "video/mp4",
        &headers(&[(header::RANGE, "bytes=5-9")]),
    )
    .await;

    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header_of(&response, header::CONTENT_RANGE).as_deref(),
        Some("bytes 5-9/26")
    );
    assert_eq!(
        header_of(&response, header::CONTENT_LENGTH).as_deref(),
        Some("5")
    );
    assert_eq!(
        header_of(&response, header::ACCEPT_RANGES).as_deref(),
        Some("bytes")
    );
    assert_eq!(body_bytes(response).await, b"fghij");
}

#[tokio::test]
async fn an_open_ended_range_runs_to_the_last_byte() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);

    let response = serve(
        &path,
        "video/mp4",
        &headers(&[(header::RANGE, "bytes=20-")]),
    )
    .await;

    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header_of(&response, header::CONTENT_RANGE).as_deref(),
        Some("bytes 20-25/26")
    );
    assert_eq!(body_bytes(response).await, b"uvwxyz");
}

#[tokio::test]
async fn a_suffix_range_serves_the_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);

    let response = serve(&path, "video/mp4", &headers(&[(header::RANGE, "bytes=-3")])).await;

    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header_of(&response, header::CONTENT_RANGE).as_deref(),
        Some("bytes 23-25/26")
    );
    assert_eq!(body_bytes(response).await, b"xyz");
}

#[tokio::test]
async fn a_range_past_the_end_is_416_with_the_total_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);

    let response = serve(
        &path,
        "video/mp4",
        &headers(&[(header::RANGE, "bytes=99-200")]),
    )
    .await;

    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        header_of(&response, header::CONTENT_RANGE).as_deref(),
        Some("bytes */26")
    );
    assert!(body_bytes(response).await.is_empty());
}

#[tokio::test]
async fn a_multi_range_request_falls_back_to_the_full_body() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);

    let response = serve(
        &path,
        "video/mp4",
        &headers(&[(header::RANGE, "bytes=0-3,10-12")]),
    )
    .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get(header::CONTENT_RANGE).is_none());
    assert_eq!(body_bytes(response).await, ALPHABET);
}

#[tokio::test]
async fn a_matching_if_none_match_is_304_with_no_body() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);

    let first = serve(&path, "video/mp4", &HeaderMap::new()).await;
    let etag = header_of(&first, header::ETAG).expect("etag");

    let response = serve(
        &path,
        "video/mp4",
        &headers(&[(header::IF_NONE_MATCH, &etag)]),
    )
    .await;

    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(header_of(&response, header::ETAG).as_deref(), Some(&*etag));
    assert!(body_bytes(response).await.is_empty());
}

#[tokio::test]
async fn a_weakened_or_listed_if_none_match_still_hits() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);
    let etag = header_of(
        &serve(&path, "video/mp4", &HeaderMap::new()).await,
        header::ETAG,
    )
    .expect("etag");

    for value in [
        format!("W/{etag}"),
        format!("\"stale\", {etag}"),
        "*".into(),
    ] {
        let response = serve(
            &path,
            "video/mp4",
            &headers(&[(header::IF_NONE_MATCH, &value)]),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_MODIFIED,
            "if-none-match: {value}"
        );
    }
}

#[tokio::test]
async fn if_modified_since_revalidates_only_without_an_etag_check() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "note.md", b"note");
    let first = serve(&path, "text/plain", &HeaderMap::new()).await;
    let date = header_of(&first, header::LAST_MODIFIED).expect("last-modified");
    let old = "Mon, 01 Jan 2001 00:00:00 GMT";

    for (sent, expected) in [
        (vec![(header::IF_MODIFIED_SINCE, &*date)], 304),
        (vec![(header::IF_MODIFIED_SINCE, old)], 200),
        (vec![(header::IF_MODIFIED_SINCE, "yesterday")], 200),
        (
            vec![
                (header::IF_MODIFIED_SINCE, &*date),
                (header::IF_NONE_MATCH, "\"stale\""),
            ],
            200,
        ),
    ] {
        let response = serve(&path, "text/plain", &headers(&sent)).await;
        assert_eq!(response.status().as_u16(), expected, "{sent:?}");
    }
}

#[tokio::test]
async fn a_rewritten_file_gets_a_new_etag() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);
    let before = header_of(
        &serve(&path, "video/mp4", &HeaderMap::new()).await,
        header::ETAG,
    )
    .expect("etag");

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    std::fs::write(&path, b"rebuilt with different bytes entirely").unwrap();

    let after = serve(
        &path,
        "video/mp4",
        &headers(&[(header::IF_NONE_MATCH, &before)]),
    )
    .await;

    assert_eq!(after.status(), StatusCode::OK);
    assert_ne!(header_of(&after, header::ETAG), Some(before));
    assert_eq!(
        body_bytes(after).await,
        b"rebuilt with different bytes entirely"
    );
}

#[tokio::test]
async fn a_stale_if_range_degrades_to_the_full_body() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);

    let response = serve(
        &path,
        "video/mp4",
        &headers(&[(header::IF_RANGE, "\"26-1\""), (header::RANGE, "bytes=5-9")]),
    )
    .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get(header::CONTENT_RANGE).is_none());
    assert_eq!(body_bytes(response).await, ALPHABET);
}

#[tokio::test]
async fn a_fresh_if_range_serves_the_slice() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);
    let first = serve(&path, "video/mp4", &HeaderMap::new()).await;
    let etag = header_of(&first, header::ETAG).expect("etag");
    let modified = header_of(&first, header::LAST_MODIFIED).expect("last-modified");

    for validator in [etag, modified] {
        let response = serve(
            &path,
            "video/mp4",
            &headers(&[(header::IF_RANGE, &validator), (header::RANGE, "bytes=5-9")]),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::PARTIAL_CONTENT,
            "if-range: {validator}"
        );
    }
}

#[tokio::test]
async fn a_rebuild_mid_request_cannot_change_the_bytes_already_promised() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "clip.mp4", ALPHABET);

    let response = serve(&path, "video/mp4", &HeaderMap::new()).await;
    assert_eq!(
        header_of(&response, header::CONTENT_LENGTH).as_deref(),
        Some("26")
    );

    let replacement = write(
        dir.path(),
        "clip.mp4.tmp",
        b"a much longer rebuilt artifact",
    );
    std::fs::rename(&replacement, &path).unwrap();

    assert_eq!(
        body_bytes(response).await,
        ALPHABET,
        "the body must be the file the headers measured"
    );
}

#[tokio::test]
async fn a_missing_file_is_404_and_a_directory_is_not_an_empty_200() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("nested")).unwrap();

    let missing = serve(&dir.path().join("gone.md"), "text/plain", &HeaderMap::new()).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let directory = serve(&dir.path().join("nested"), "text/plain", &HeaderMap::new()).await;
    assert_eq!(directory.status(), StatusCode::NOT_FOUND);

    let file = write(dir.path(), "note.md", b"note");
    let below = serve(&file.join("index.html"), "text/html", &HeaderMap::new()).await;
    assert_eq!(below.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_empty_file_reads_as_an_empty_200() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "empty.txt", b"");

    let response = serve(&path, "text/plain", &HeaderMap::new()).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, header::CONTENT_LENGTH).as_deref(),
        Some("0")
    );
    assert!(body_bytes(response).await.is_empty());
}

#[tokio::test]
async fn every_byte_of_a_larger_file_survives_the_stream() {
    let dir = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let path = write(dir.path(), "big.bin", &bytes);

    let full = serve(&path, "application/octet-stream", &HeaderMap::new()).await;
    assert_eq!(body_bytes(full).await, bytes);

    let slice = serve(
        &path,
        "application/octet-stream",
        &headers(&[(header::RANGE, "bytes=131072-262143")]),
    )
    .await;
    assert_eq!(
        header_of(&slice, header::CONTENT_LENGTH).as_deref(),
        Some("131072")
    );
    assert_eq!(body_bytes(slice).await, bytes[131072..=262143]);
}

#[test]
fn range_specs_resolve_against_the_file_length() {
    use RangeOutcome::*;

    assert_eq!(resolve_range(None, 26), Full);
    assert_eq!(
        resolve_range(Some("bytes=0-0"), 26),
        Slice { start: 0, end: 0 }
    );
    assert_eq!(
        resolve_range(Some("bytes=20-999"), 26),
        Slice { start: 20, end: 25 }
    );
    assert_eq!(
        resolve_range(Some("bytes=-999"), 26),
        Slice { start: 0, end: 25 }
    );
    assert_eq!(resolve_range(Some("bytes=26-"), 26), Unsatisfiable);
    assert_eq!(resolve_range(Some("bytes=-0"), 26), Unsatisfiable);
    assert_eq!(resolve_range(Some("bytes=9-5"), 26), Unsatisfiable);
    assert_eq!(resolve_range(Some("bytes=0-0"), 0), Unsatisfiable);
    for junk in ["", "bytes=", "items=0-1", "bytes=abc-def", "bytes=1-x"] {
        assert_eq!(resolve_range(Some(junk), 26), Full, "spec: {junk}");
    }
}

fn typed(content_type: &str) -> Response {
    ([(header::CONTENT_TYPE, content_type.to_string())], "body").into_response()
}

#[test]
fn an_active_document_is_sandboxed_without_the_workspace_origin() {
    for content_type in [
        "text/html",
        "text/html; charset=utf-8",
        "TEXT/HTML",
        "application/xhtml+xml",
        "image/svg+xml",
        "application/xml",
        "text/xml",
    ] {
        let response = sandbox_documents(typed(content_type), "application/octet-stream");
        let csp = header_of(&response, header::CONTENT_SECURITY_POLICY)
            .unwrap_or_else(|| panic!("{content_type} served with no sandbox"));
        assert!(csp.starts_with("sandbox "), "{content_type}: {csp}");
        assert!(csp.contains("allow-scripts"), "{content_type}: {csp}");
        assert!(!csp.contains("allow-same-origin"), "{content_type}: {csp}");
        assert!(!csp.contains("escape-sandbox"), "{content_type}: {csp}");
    }
}

#[test]
fn every_other_type_keeps_its_exact_headers() {
    for content_type in [
        "text/plain",
        "text/markdown",
        "text/css",
        "application/json",
        "application/javascript",
        "application/pdf",
        "image/png",
        "video/mp4",
        "font/woff2",
        "application/octet-stream",
    ] {
        let response = sandbox_documents(typed(content_type), "application/octet-stream");
        assert_eq!(
            header_of(&response, header::CONTENT_SECURITY_POLICY),
            None,
            "{content_type}"
        );
        assert_eq!(response.headers().len(), 1, "{content_type}");
    }
}

#[test]
fn a_response_with_no_type_is_left_alone() {
    let response = sandbox_documents(StatusCode::NOT_FOUND.into_response(), "text/plain");
    assert_eq!(header_of(&response, header::CONTENT_SECURITY_POLICY), None);
}

#[test]
fn a_not_modified_answer_is_sandboxed_by_what_its_path_names() {
    let response = sandbox_documents(StatusCode::NOT_MODIFIED.into_response(), "text/html");
    assert_eq!(
        header_of(&response, header::CONTENT_SECURITY_POLICY).as_deref(),
        Some(DOCUMENT_SANDBOX_CSP)
    );
}

#[test]
fn the_served_type_outranks_the_path() {
    let response = sandbox_documents(typed("text/plain"), "text/html");
    assert_eq!(header_of(&response, header::CONTENT_SECURITY_POLICY), None);
}

#[test]
fn app_documents_get_enforcing_sandbox_nosniff_and_no_referrer_on_200_and_304() {
    for content_type in ["text/html", "image/svg+xml", "application/xhtml+xml"] {
        let ok = sandbox_app_document(typed(content_type), "application/octet-stream");
        let csp = header_of(&ok, header::CONTENT_SECURITY_POLICY).expect("csp on 200");
        assert_eq!(csp, APP_DOCUMENT_SANDBOX_CSP);
        assert!(!csp.contains("allow-same-origin"));
        assert_eq!(
            header_of(&ok, header::X_CONTENT_TYPE_OPTIONS).as_deref(),
            Some("nosniff")
        );
        assert_eq!(
            header_of(&ok, header::REFERRER_POLICY).as_deref(),
            Some("no-referrer")
        );

        let not_modified =
            sandbox_app_document(StatusCode::NOT_MODIFIED.into_response(), content_type);
        assert_eq!(
            header_of(&not_modified, header::CONTENT_SECURITY_POLICY).as_deref(),
            Some(APP_DOCUMENT_SANDBOX_CSP)
        );
        assert_eq!(
            header_of(&not_modified, header::X_CONTENT_TYPE_OPTIONS).as_deref(),
            Some("nosniff")
        );
        assert_eq!(
            header_of(&not_modified, header::REFERRER_POLICY).as_deref(),
            Some("no-referrer")
        );
    }

    let plain = sandbox_app_document(typed("application/javascript"), "application/javascript");
    assert_eq!(header_of(&plain, header::CONTENT_SECURITY_POLICY), None);
}
