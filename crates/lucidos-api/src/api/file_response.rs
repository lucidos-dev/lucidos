//! INVARIANT: Serve a file over HTTP with cache validators and byte-range support.
//!
//! `serve_file` answers `GET /api/v1/data/*path`, the `/data` mount, app files
//! and plugin media.
//! Those range from a 2 KB app icon to an 80 MB video artifact. Three
//! properties the callers depend on:
//!
//! - **Validators, because `Cache-Control: no-cache` needs something to
//!   revalidate against.** The engine stamps `no-cache` on every response, which
//!   means "revalidate before reuse", not "do not store". Without an `ETag` a
//!   browser cannot make a conditional request, so it reuses the stored body
//!   forever. A rebuilt video then plays its old bytes until the file is renamed.
//! - **Ranges, so a `<video>` element can seek** without refetching the whole
//!   resource.
//! - **Streaming**, so peak memory does not scale with the artifact.

use crate::core::pinned_path::PinnedPath;
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

#[derive(Debug, PartialEq, Eq)]
enum RangeOutcome {
    Full,
    Slice { start: u64, end: u64 },
    Unsatisfiable,
}

/// INVARIANT: Serve `path` as `content_type`, honouring the conditional and range headers
/// in `request_headers`.
///
/// Always emits `Accept-Ranges: bytes`. Note that the compression layer strips
/// that header from anything it compresses, so `api::mod::compression_predicate`
/// is the other half of making ranges usable on media.
pub(super) async fn serve_file(
    path: &PinnedPath,
    content_type: &'static str,
    request_headers: &HeaderMap,
) -> Response {
    // INVARIANT: Open first, then stat the open handle, and stream that same handle. A
    // path-based stat would describe a different file from the one we send the
    // moment an artifact is rebuilt mid-request: the headers would carry the old
    // length and ETag over the new bytes. Rebuilding an artifact is exactly the
    // workflow this module exists for, so the window is not hypothetical.
    let file = match open(path).await {
        Ok(file) => file,
        Err(e) if names_no_file(&e) => {
            return (StatusCode::NOT_FOUND, "File not found").into_response()
        }
        Err(e) => return read_failed(e),
    };
    let meta = match file.metadata().await {
        Ok(meta) => meta,
        Err(e) => return read_failed(e),
    };

    let len = meta.len();
    let modified = meta.modified().ok();
    let etag = modified.as_ref().and_then(|m| etag_for(len, m));
    let last_modified = modified.as_ref().map(http_date);

    let mut base = HeaderMap::new();
    base.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    base.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(etag) = etag.as_deref().and_then(|v| HeaderValue::from_str(v).ok()) {
        base.insert(header::ETAG, etag);
    }
    if let Some(date) = last_modified
        .as_deref()
        .and_then(|v| HeaderValue::from_str(v).ok())
    {
        base.insert(header::LAST_MODIFIED, date);
    }

    let unmodified = match header_str(request_headers, header::IF_NONE_MATCH) {
        Some(tags) => etag
            .as_deref()
            .is_some_and(|etag| if_none_match_hits(tags, etag)),
        None => header_str(request_headers, header::IF_MODIFIED_SINCE)
            .zip(modified.as_ref())
            .is_some_and(|(since, modified)| unmodified_since(since, modified)),
    };
    if unmodified {
        return (StatusCode::NOT_MODIFIED, base).into_response();
    }

    let range_is_fresh = match header_str(request_headers, header::IF_RANGE) {
        None => true,
        Some(v) => {
            let v = v.trim();
            etag.as_deref().is_some_and(|e| e == v)
                || last_modified.as_deref().is_some_and(|d| d == v)
        }
    };
    let outcome = if range_is_fresh {
        resolve_range(header_str(request_headers, header::RANGE), len)
    } else {
        RangeOutcome::Full
    };

    match outcome {
        RangeOutcome::Unsatisfiable => {
            let mut headers = base;
            headers.remove(header::CONTENT_TYPE);
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{}", len)) {
                headers.insert(header::CONTENT_RANGE, v);
            }
            (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response()
        }
        RangeOutcome::Full => match body_slice(file, 0, len).await {
            Ok(body) => (StatusCode::OK, with_length(base, len), body).into_response(),
            Err(e) => read_failed(e),
        },
        RangeOutcome::Slice { start, end } => {
            let count = end - start + 1;
            match body_slice(file, start, count).await {
                Ok(body) => {
                    let mut headers = with_length(base, count);
                    if let Ok(v) =
                        HeaderValue::from_str(&format!("bytes {}-{}/{}", start, end, len))
                    {
                        headers.insert(header::CONTENT_RANGE, v);
                    }
                    (StatusCode::PARTIAL_CONTENT, headers, body).into_response()
                }
                Err(e) => read_failed(e),
            }
        }
    }
}

pub(super) use crate::api_shared::{
    is_active_document, APP_DOCUMENT_SANDBOX_CSP, DOCUMENT_SANDBOX_CSP,
};

/// INVARIANT: Sandbox a workspace file response when it is an active document.
///
/// Inline workspace files and app documents pass through here. Non-document
/// responses retain their headers.
///
/// `path_type` is the type the file's name implies, read only when the response
/// carries none. A `304` may have no `Content-Type`, and a browser merges a
/// `304`'s headers into the copy it cached. Without the fallback, a
/// page cached before the sandbox existed would keep running unsandboxed.
pub(super) fn sandbox_documents(mut response: Response, path_type: &str) -> Response {
    if is_active_response(&response, path_type) {
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(DOCUMENT_SANDBOX_CSP),
        );
    }
    response
}

fn is_active_response(response: &Response, path_type: &str) -> bool {
    is_active_document(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or(path_type),
    )
}

/// INVARIANT: Sandbox direct app HTML/SVG/XML responses (ADR 0883).
///
/// Covers `serve_app_ui` and active files under `serve_app_file` on both `200`
/// and `304`, so no app document ever runs with the workspace shell's origin.
pub(super) fn sandbox_app_document(mut response: Response, path_type: &str) -> Response {
    if is_active_response(&response, path_type) {
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(APP_DOCUMENT_SANDBOX_CSP),
        );
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
    }
    response
}

pub(super) async fn open(path: &PinnedPath) -> std::io::Result<tokio::fs::File> {
    let path = path.clone();
    let file = tokio::task::spawn_blocking(move || path.open())
        .await
        .map_err(std::io::Error::other)??;
    Ok(tokio::fs::File::from_std(file))
}

/// A missing file, a folder, or a path that runs through a file.
pub(super) fn names_no_file(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{InvalidInput, NotADirectory, NotFound};
    matches!(e.kind(), NotFound | NotADirectory | InvalidInput)
}

fn read_failed(e: std::io::Error) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("Error reading file: {}", e),
    )
        .into_response()
}

fn with_length(mut headers: HeaderMap, len: u64) -> HeaderMap {
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers
}

async fn body_slice(
    mut file: tokio::fs::File,
    start: u64,
    count: u64,
) -> Result<Body, std::io::Error> {
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start)).await?;
    }
    Ok(Body::from_stream(ReaderStream::new(file.take(count))))
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

fn etag_for(len: u64, modified: &SystemTime) -> Option<String> {
    let nanos = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some(format!("\"{}-{}\"", len, nanos))
}

fn http_date(t: &SystemTime) -> String {
    let stamp: chrono::DateTime<chrono::Utc> = (*t).into();
    stamp.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// HTTP dates hold whole seconds, so the file's fraction is dropped.
fn unmodified_since(since: &str, modified: &SystemTime) -> bool {
    let Ok(since) = chrono::DateTime::parse_from_rfc2822(since.trim()) else {
        return false;
    };
    modified
        .duration_since(UNIX_EPOCH)
        .is_ok_and(|age| i64::try_from(age.as_secs()).is_ok_and(|secs| secs <= since.timestamp()))
}

pub(super) fn if_none_match_hits(header: &str, etag: &str) -> bool {
    let header = header.trim();
    if header == "*" {
        return true;
    }
    header
        .split(',')
        .map(|candidate| candidate.trim().trim_start_matches("W/"))
        .any(|candidate| candidate == etag)
}

fn resolve_range(header: Option<&str>, len: u64) -> RangeOutcome {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return RangeOutcome::Full;
    };
    let mut parts = spec.split(',');
    let (Some(single), None) = (parts.next(), parts.next()) else {
        return RangeOutcome::Full;
    };
    let single = single.trim();
    let Some((first, last)) = single.split_once('-') else {
        return RangeOutcome::Full;
    };
    let (first, last) = (first.trim(), last.trim());

    if first.is_empty() {
        let Ok(suffix) = last.parse::<u64>() else {
            return RangeOutcome::Full;
        };
        if suffix == 0 || len == 0 {
            return RangeOutcome::Unsatisfiable;
        }
        return RangeOutcome::Slice {
            start: len.saturating_sub(suffix),
            end: len - 1,
        };
    }

    let Ok(start) = first.parse::<u64>() else {
        return RangeOutcome::Full;
    };
    if start >= len {
        return RangeOutcome::Unsatisfiable;
    }
    let end = if last.is_empty() {
        len - 1
    } else {
        match last.parse::<u64>() {
            Ok(end) => end.min(len - 1),
            Err(_) => return RangeOutcome::Full,
        }
    };
    if end < start {
        return RangeOutcome::Unsatisfiable;
    }
    RangeOutcome::Slice { start, end }
}

#[cfg(test)]
#[path = "file_response_tests.rs"]
mod tests;
