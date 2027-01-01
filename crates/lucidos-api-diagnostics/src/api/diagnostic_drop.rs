use super::{require_inbox_reader, ApiError, AppState};
use crate::{core::CredentialStore, diagnostic_bundles::Incoming, engine::event_bus::EventBus};
use age::secrecy::{ExposeSecret, SecretString};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use lucidos_diagnostic_log::{
    bundle::{DIAGNOSTIC_DROP_URL, MAX_COMPRESSED_BYTES},
    diagnostic_drop::{
        DropListing, ReportCode, DROP_IDENTITY_SECRET, DROP_TOKEN_SECRET, MAX_DROP_PAGE,
        MAX_DROP_RESPONSE_BYTES,
    },
};
use serde::Serialize;
use std::time::Duration;
use uuid::Uuid;

static OPERATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
const AGE_PREFIX: &[u8] = b"age-encryption.org/v1\n";

#[derive(Clone)]
enum DiagnosticIdentity {
    Pq(age::pq::Identity),
    X25519(age::x25519::Identity),
}

impl DiagnosticIdentity {
    /// age parses an identity only in uppercase, though Bech32 ignores case.
    fn parse(raw: &str) -> Result<Self, ()> {
        let raw = SecretString::from(raw.to_ascii_uppercase());
        let raw = raw.expose_secret();
        if let Ok(identity) = raw.parse::<age::pq::Identity>() {
            return Ok(Self::Pq(identity));
        }
        if let Ok(identity) = raw.parse::<age::x25519::Identity>() {
            return Ok(Self::X25519(identity));
        }
        Err(())
    }

    fn public_key(&self) -> String {
        match self {
            Self::Pq(identity) => identity.to_public().to_string(),
            Self::X25519(identity) => identity.to_public().to_string(),
        }
    }

    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, age::DecryptError> {
        match self {
            Self::Pq(identity) => age::decrypt(identity, ciphertext),
            Self::X25519(identity) => age::decrypt(identity, ciphertext),
        }
    }
}

#[derive(Serialize)]
pub(super) struct FetchResult {
    reports: Vec<FetchedReport>,
    skipped: Vec<SkippedReport>,
    more: bool,
}

#[derive(Serialize)]
struct SkippedReport {
    report_code: ReportCode,
    reason: &'static str,
}

#[derive(Serialize)]
struct FetchedReport {
    report_code: ReportCode,
    bundle_id: Uuid,
    imported: bool,
}

pub(super) async fn fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<FetchResult>, ApiError> {
    require_inbox_reader(&headers)?;
    let permit = OPERATIONS.try_acquire().map_err(|_| busy())?;
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| drop_error())?;
    let token = credential(&state.pool, DROP_TOKEN_SECRET).await?;
    let identity = identity(&state.pool).await?;
    let bus = state.engine.event_bus.clone();
    tokio::spawn(async move {
        let _permit = permit;
        fetch_page(
            bus.pool(),
            &bus,
            &client,
            DIAGNOSTIC_DROP_URL,
            &token,
            &identity,
        )
        .await
        .map(Json)
    })
    .await
    .map_err(|_| inbox_error())?
}

async fn fetch_page(
    pool: &sqlx::PgPool,
    bus: &EventBus,
    client: &reqwest::Client,
    endpoint: &str,
    token: &str,
    identity: &DiagnosticIdentity,
) -> Result<FetchResult, ApiError> {
    let fingerprint = recipient_fingerprint(identity);
    let after = cursor(pool, &fingerprint)
        .await
        .map_err(|_| inbox_error())?;
    let response = request(
        client
            .get(endpoint)
            .query(&[("after", after), ("limit", MAX_DROP_PAGE as i64)])
            .bearer_auth(token),
    )
    .await?;
    let page = read_body(response, MAX_DROP_RESPONSE_BYTES).await?;
    let page: DropListing = serde_json::from_slice(&page).map_err(|_| drop_error())?;
    if page.reports.len() > MAX_DROP_PAGE
        || page
            .reports
            .first()
            .is_some_and(|entry| entry.cursor <= after)
        || !page
            .reports
            .windows(2)
            .all(|pair| pair[0].cursor < pair[1].cursor)
    {
        return Err(drop_error());
    }
    let more = page.reports.len() == MAX_DROP_PAGE;
    let mut result = FetchResult {
        reports: Vec::with_capacity(page.reports.len()),
        skipped: Vec::new(),
        more,
    };
    for entry in page.reports {
        let response = client
            .get(format!("{endpoint}/{}", entry.report_code.as_str()))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| drop_error())?;
        let outcome = match response.status() {
            StatusCode::NOT_FOUND | StatusCode::GONE => Err("missing"),
            status if !status.is_success() => return Err(drop_status(status)),
            _ => match read_body(response, MAX_COMPRESSED_BYTES).await {
                Err(error) if error.status == StatusCode::PAYLOAD_TOO_LARGE => Err("too-large"),
                Err(error) => return Err(error),
                Ok(bytes) => match store(bus, bytes, Some(identity.clone())).await {
                    Ok(saved) => Ok(saved),
                    Err(StoreError::WrongKey) => Err("wrong-key"),
                    Err(StoreError::Invalid) => Err("invalid-report"),
                    Err(StoreError::Conflict) => Err("conflicting-report"),
                    Err(StoreError::Storage) => return Err(inbox_error()),
                },
            },
        };
        match outcome {
            Ok((bundle_id, imported)) => result.reports.push(FetchedReport {
                report_code: entry.report_code,
                bundle_id,
                imported,
            }),
            Err(reason) => result.skipped.push(SkippedReport {
                report_code: entry.report_code,
                reason,
            }),
        }
        advance_cursor(pool, &fingerprint, entry.cursor)
            .await
            .map_err(|_| inbox_error())?;
    }
    Ok(result)
}

pub(super) async fn import(
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_inbox_reader(req.headers())?;
    let permit = OPERATIONS.try_acquire().map_err(|_| busy())?;
    let bytes = axum::body::to_bytes(req.into_body(), MAX_COMPRESSED_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Diagnostic file is too large or unreadable",
            )
        })?;
    let identity = if bytes.starts_with(AGE_PREFIX) {
        Some(identity(&state.pool).await?)
    } else {
        None
    };
    let bus = state.engine.event_bus.clone();
    let (bundle_id, imported) = tokio::spawn(async move {
        let _permit = permit;
        store(&bus, bytes.to_vec(), identity).await
    })
    .await
    .map_err(|_| inbox_error())?
    .map_err(store_api_error)?;
    if !imported {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "This diagnostic bundle has already been received",
        ));
    }
    Ok(Json(serde_json::json!({"bundle_id": bundle_id})))
}

enum DecodeError {
    Invalid,
    WrongKey,
}

#[derive(Debug)]
enum StoreError {
    Invalid,
    WrongKey,
    Conflict,
    Storage,
}

fn store_api_error(error: StoreError) -> ApiError {
    match error {
        StoreError::Invalid | StoreError::WrongKey => {
            ApiError::bad_request("Invalid diagnostic file or wrong decryption key")
        }
        StoreError::Conflict => ApiError::new(
            StatusCode::CONFLICT,
            "This diagnostic bundle conflicts with a previous receipt",
        ),
        StoreError::Storage => inbox_error(),
    }
}

async fn store(
    bus: &EventBus,
    bytes: Vec<u8>,
    identity: Option<DiagnosticIdentity>,
) -> Result<(Uuid, bool), StoreError> {
    let incoming = tokio::task::spawn_blocking(move || decode(&bytes, identity.as_ref()))
        .await
        .map_err(|_| StoreError::Storage)?
        .map_err(|error| match error {
            DecodeError::Invalid => StoreError::Invalid,
            DecodeError::WrongKey => StoreError::WrongKey,
        })?;
    bus.receive_diagnostic_bundle_once(&incoming)
        .await
        .map_err(|error| {
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::AlreadyExists)
            {
                StoreError::Conflict
            } else {
                StoreError::Storage
            }
        })
}

fn decode(bytes: &[u8], identity: Option<&DiagnosticIdentity>) -> Result<Incoming, DecodeError> {
    match identity {
        Some(identity) => {
            if !bytes.starts_with(AGE_PREFIX) {
                return Err(DecodeError::Invalid);
            }
            let plain = identity.decrypt(bytes).map_err(|error| match error {
                age::DecryptError::NoMatchingKeys => DecodeError::WrongKey,
                _ => DecodeError::Invalid,
            })?;
            Incoming::from_file(&plain).map_err(|_| DecodeError::Invalid)
        }
        None => Incoming::from_file(bytes).map_err(|_| DecodeError::Invalid),
    }
}

async fn credential(pool: &sqlx::PgPool, name: &'static str) -> Result<String, ApiError> {
    let missing = || {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Set the workspace credential {name}"),
        )
    };
    let credential = CredentialStore::get(pool, name)
        .await
        .map_err(|_| inbox_error())?
        .ok_or_else(missing)?;
    credential
        .secret(pool)
        .await
        .map_err(|_| missing())
        .and_then(|value| {
            if value.trim().is_empty() {
                Err(missing())
            } else {
                Ok(value)
            }
        })
}

async fn identity(pool: &sqlx::PgPool) -> Result<DiagnosticIdentity, ApiError> {
    let raw = credential(pool, DROP_IDENTITY_SECRET).await?;
    DiagnosticIdentity::parse(raw.trim())
        .map_err(|()| ApiError::bad_request("Invalid diagnostic drop identity"))
}

async fn request(request: reqwest::RequestBuilder) -> Result<reqwest::Response, ApiError> {
    let response = request.send().await.map_err(|_| drop_error())?;
    if !response.status().is_success() {
        return Err(drop_status(response.status()));
    }
    Ok(response)
}

fn drop_status(status: StatusCode) -> ApiError {
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        format!("Diagnostic drop returned HTTP {}", status.as_u16()),
    )
}

async fn read_body(mut response: reqwest::Response, max: usize) -> Result<Vec<u8>, ApiError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| drop_error())? {
        if bytes.len().saturating_add(chunk.len()) > max {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Diagnostic drop response exceeds its size limit",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn recipient_fingerprint(identity: &DiagnosticIdentity) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(identity.public_key()))
}

async fn cursor(pool: &sqlx::PgPool, fingerprint: &str) -> Result<i64, sqlx::Error> {
    Ok(sqlx::query_scalar(
        "SELECT position FROM diagnostic_drop_cursor WHERE recipient_fingerprint = $1",
    )
    .bind(fingerprint)
    .fetch_optional(pool)
    .await?
    .unwrap_or(0))
}

async fn advance_cursor(
    pool: &sqlx::PgPool,
    fingerprint: &str,
    value: i64,
) -> Result<(), sqlx::Error> {
    // INVARIANT: Advance this identity's cursor after a committed receipt or definitive rejection, never on a transport or storage error.
    sqlx::query("INSERT INTO diagnostic_drop_cursor (recipient_fingerprint, position) VALUES ($1, $2)
        ON CONFLICT (recipient_fingerprint) DO UPDATE SET position = GREATEST(diagnostic_drop_cursor.position, EXCLUDED.position)")
        .bind(fingerprint)
        .bind(value)
        .execute(pool)
        .await?;
    Ok(())
}

fn busy() -> ApiError {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "Diagnostic fetch or import is already running",
    )
}

fn drop_error() -> ApiError {
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "The diagnostic drop is unavailable or returned an invalid response",
    )
}

fn inbox_error() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "The diagnostic inbox is unavailable",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::AuthType;
    use axum::{extract::Query, routing::get, Router};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    #[allow(deprecated)]
    fn classic_identity() -> age::x25519::Identity {
        age::x25519::Identity::generate()
    }

    fn sample_bundle_bytes(label: &str) -> Vec<u8> {
        let json = json!({"manifest": {
            "format_version": 1, "sources": {}, "trimmed_lines": 0,
            "gateway_version": label, "gateway_build": "test", "release": "test", "versions": {},
            "missing_versions": {}, "failure_window_days": 7, "failure_row_limit": 2000,
            "configured": {}, "engine_healthy": null
        }, "timeline": []});
        zstd::stream::encode_all(json.to_string().as_bytes(), 3).unwrap()
    }

    async fn exercise_drop_round_trip(
        identity_secret: &str,
        expected_public_key: &str,
        sealed: Vec<u8>,
        retired: Vec<u8>,
        wrong: DiagnosticIdentity,
    ) {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (bus, _) = EventBus::new(pool.clone());
        let token = "test-diagnostic-drop-token";
        CredentialStore::upsert(
            &pool,
            &bus,
            DROP_IDENTITY_SECRET,
            &[],
            AuthType::Secret,
            identity_secret,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let loaded = identity(&pool).await.unwrap();
        let expected_fp = format!("{:x}", Sha256::digest(expected_public_key.as_bytes()));
        assert_eq!(recipient_fingerprint(&loaded), expected_fp);

        let download = sealed.clone();
        let app = Router::new()
            .route("/drop", get(move |headers: HeaderMap, Query(args): Query<std::collections::HashMap<String, i64>>| async move {
                assert_eq!(headers["authorization"], format!("Bearer {token}").as_str());
                let reports = if args["after"] == 0 { vec![
                    json!({"cursor": 1, "report_code": "ABCD-0000"}),
                    json!({"cursor": 2, "report_code": "ABCD-0001"}),
                    json!({"cursor": 3, "report_code": "ABCD-0002"}),
                    json!({"cursor": 4, "report_code": "ABCD-1234"}),
                ] } else { vec![] };
                Json(json!({"reports": reports}))
            }))
            .route("/drop/ABCD-0000", get(move || { let retired = retired.clone(); async move { retired } }))
            .route("/drop/ABCD-0001", get(|| async { "invalid report" }))
            .route("/drop/ABCD-0002", get(|| async { StatusCode::NOT_FOUND }))
            .route("/drop/ABCD-1234", get(move || { let download = download.clone(); async move { download } }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/drop", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let wrong_fp = recipient_fingerprint(&wrong);
        let right_fp = recipient_fingerprint(&loaded);
        let mismatch = fetch_page(&pool, &bus, &client, &endpoint, token, &wrong)
            .await
            .unwrap();
        assert!(mismatch.reports.is_empty());
        assert_eq!(cursor(&pool, &wrong_fp).await.unwrap(), 4);
        assert_eq!(cursor(&pool, &right_fp).await.unwrap(), 0);
        let first = fetch_page(&pool, &bus, &client, &endpoint, token, &loaded)
            .await
            .unwrap();
        assert_eq!(first.reports.len(), 1);
        assert!(first.reports[0].imported);
        assert_eq!(
            serde_json::to_value(&first).unwrap()["skipped"],
            json!([
                {"report_code": "ABCD-0000", "reason": "wrong-key"},
                {"report_code": "ABCD-0001", "reason": "invalid-report"},
                {"report_code": "ABCD-0002", "reason": "missing"}
            ])
        );
        assert_eq!(cursor(&pool, &right_fp).await.unwrap(), 4);
        let again = fetch_page(&pool, &bus, &client, &endpoint, token, &loaded)
            .await
            .unwrap();
        assert!(again.reports.is_empty());
        let imported = store(&bus, sealed, Some(loaded)).await.unwrap();
        assert_eq!(imported, (first.reports[0].bundle_id, false));
        let events: Vec<String> = sqlx::query_scalar(
            "SELECT payload::text FROM events WHERE event_type = 'DiagnosticBundleReceived'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(events.len(), 1);
        for text in [&events[0], &serde_json::to_string(&first).unwrap()] {
            assert!(!text.contains(token));
            assert!(!text.contains(identity_secret));
        }
        server.abort();
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn fetch_and_import_support_post_quantum_identities_without_exposing_credentials() {
        let pq = age::pq::Identity::generate();
        let other = age::pq::Identity::generate();
        let wrong = DiagnosticIdentity::X25519(classic_identity());
        let raw = sample_bundle_bytes("pq-test");
        let sealed = age::encrypt(&pq.to_public(), &raw).unwrap();
        let retired = age::encrypt(&other.to_public(), &raw).unwrap();
        let secret = pq.to_string();
        let public = pq.to_public().to_string();
        exercise_drop_round_trip(secret.expose_secret(), &public, sealed, retired, wrong).await;
    }

    #[tokio::test]
    async fn fetch_and_import_support_classic_x25519_identities_without_exposing_credentials() {
        let classic = classic_identity();
        let other = classic_identity();
        let wrong = DiagnosticIdentity::Pq(age::pq::Identity::generate());
        let raw = sample_bundle_bytes("x25519-test");
        let sealed = age::encrypt(&classic.to_public(), &raw).unwrap();
        let retired = age::encrypt(&other.to_public(), &raw).unwrap();
        let secret = classic.to_string();
        let public = classic.to_public().to_string();
        exercise_drop_round_trip(secret.expose_secret(), &public, sealed, retired, wrong).await;
    }

    #[test]
    fn an_identity_stored_in_lowercase_still_parses() {
        let pq = age::pq::Identity::generate();
        let classic = classic_identity();
        for (secret, public) in [
            (pq.to_string(), pq.to_public().to_string()),
            (classic.to_string(), classic.to_public().to_string()),
        ] {
            let lowercase = secret.expose_secret().to_ascii_lowercase();
            let parsed = DiagnosticIdentity::parse(&lowercase).expect("lowercase identity parses");
            assert_eq!(parsed.public_key(), public);
        }
    }

    #[tokio::test]
    async fn identity_rejects_invalid_stored_credential() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (bus, _) = EventBus::new(pool.clone());
        CredentialStore::upsert(
            &pool,
            &bus,
            DROP_IDENTITY_SECRET,
            &[],
            AuthType::Secret,
            "not-an-age-identity",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let err = identity(&pool)
            .await
            .err()
            .expect("invalid credential should fail");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        crate::test_support::teardown_test_db(&db).await;
    }
}
