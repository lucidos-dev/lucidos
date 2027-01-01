use super::*;
use crate::core::oauth::UrlAccount;
use crate::core::AuthType;
use crate::test_support::{
    offline_event_bus, seed_credential, seed_oauth_connection, setup_test_db, teardown_test_db,
};
use axum::routing::any;
use axum::Router;
use std::sync::Mutex;

const CANARY: &str = "canary-proxy-url-7f3e9a";
const GITHUB_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

async fn spawn_echo_upstream() -> (String, Arc<Mutex<Option<String>>>) {
    let seen: Arc<Mutex<Option<String>>> = Arc::default();
    let seen_by_handler = seen.clone();
    let app = Router::new().fallback(any(move |req: axum::extract::Request| {
        let seen = seen_by_handler.clone();
        async move {
            if req.uri().path() == "/redirect" {
                return (
                    StatusCode::FOUND,
                    [("location", "http://127.0.0.1:1/elsewhere")],
                    String::new(),
                )
                    .into_response();
            }
            let auth = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            *seen.lock().unwrap() = Some(auth.clone());
            format!("you sent: {auth}").into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

async fn body_text(resp: Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

fn ctx<'a>(
    pool: &'a sqlx::PgPool,
    workspace: &'a std::path::Path,
    bus: &'a crate::engine::event_bus::EventBus,
) -> ScopeContext<'a> {
    ScopeContext {
        pool,
        workspace_path: workspace,
        event_bus: bus,
    }
}

#[tokio::test]
async fn the_proxy_and_http_request_pick_the_same_credential_for_each_url() {
    let (pool, db) = setup_test_db().await;
    seed_credential(
        &pool,
        "wide",
        "https://api.example.test",
        AuthType::Bearer,
        "w",
    )
    .await;
    seed_credential(
        &pool,
        "narrow",
        "https://api.example.test/v2",
        AuthType::Bearer,
        "n",
    )
    .await;
    seed_credential(
        &pool,
        "gh-pat",
        "https://api.github.com",
        AuthType::Bearer,
        "p",
    )
    .await;

    let table: [(&str, Option<&str>); 5] = [
        ("https://api.example.test/v1/items", Some("wide")),
        ("https://api.example.test/v2/items", Some("narrow")),
        ("https://api.example.test.evil.test/v2", None),
        ("https://api.github.com/user", Some("gh-pat")),
        ("https://other.example.test/", None),
    ];
    for (url, expected) in table {
        let http_pick = credential_for_url(&pool, url, None)
            .await
            .unwrap()
            .stored
            .map(|c| c.service_name);
        let proxy_pick = resolve_url_target(&pool, url, None)
            .await
            .ok()
            .and_then(|t| t.credential)
            .map(|c| c.service_name);
        assert_eq!(http_pick.as_deref(), expected, "http_request for {url}");
        assert_eq!(proxy_pick, http_pick, "the proxy disagrees for {url}");
    }

    seed_oauth_connection(&pool, "github", GITHUB_TOKEN_URL, "t").await;
    let target = resolve_url_target(&pool, "https://api.github.com/user", None)
        .await
        .unwrap();
    assert_eq!(target.oauth_provider.as_deref(), Some("github"));
    assert!(target.credential.is_none(), "{:?}", target.credential);
    assert_eq!(target.base_url, "https://api.github.com");
    assert_eq!(target.path, "/user");

    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn http_request_resolves_through_the_shared_resolver() {
    use crate::test_support::source_scan::{engine_source, read_production_source};
    let production = read_production_source(&engine_source("engine/tools/http.rs"));
    assert!(production.contains("credential_for_url("));
    assert!(!production.contains("find_by_url("));
    assert!(!production.contains("provider_for_url("));
}

#[tokio::test]
async fn a_type_that_is_never_sent_is_not_found_by_url() {
    let (pool, db) = setup_test_db().await;
    for (name, auth_type) in [
        ("signing", AuthType::Secret),
        ("mailbox", AuthType::EmailPassword),
    ] {
        let url = format!("https://{name}.example.test");
        seed_credential(&pool, name, &url, auth_type, CANARY).await;

        let http_pick = credential_for_url(&pool, &url, None).await.unwrap().stored;
        assert!(http_pick.is_none(), "http_request would send {name}");
        let err = resolve_url_target(&pool, &url, None)
            .await
            .expect_err("the proxy must not send it either");
        assert_eq!(err.0, StatusCode::NOT_FOUND);
        assert!(!err.1.contains(CANARY));
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_url_nothing_covers_is_refused() {
    let (pool, db) = setup_test_db().await;
    let err = resolve_url_target(&pool, "https://nobody.example.test/x", None)
        .await
        .unwrap_err();
    assert_eq!(err.0, StatusCode::NOT_FOUND);
    assert!(err.1.contains("https://nobody.example.test"), "{}", err.1);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn plain_http_off_this_machine_userinfo_and_non_urls_are_refused() {
    let pool = crate::test_support::offline_pool();
    for url in [
        "http://api.example.test/x",
        "https://user:pw@api.example.test/x",
        "ftp://api.example.test/x",
        "/relative/path",
    ] {
        let err = resolve_url_target(&pool, url, None).await.unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST, "{url}: {}", err.1);
    }
}

#[tokio::test]
async fn the_upstream_gets_the_secret_and_the_caller_never_sees_it() {
    let (pool, db) = setup_test_db().await;
    let (base, seen) = spawn_echo_upstream().await;
    seed_credential(&pool, "echo", &base, AuthType::Bearer, CANARY).await;
    let tmp = tempfile::tempdir().unwrap();
    let bus = offline_event_bus();

    let resp = dispatch_url(
        &ctx(&pool, tmp.path(), &bus),
        &format!("{base}/whoami?page=2"),
        None,
        Method::GET,
        HeaderMap::new(),
        Bytes::new(),
        &crate::api::proxy::Attempt::Retrying,
    )
    .await
    .unwrap();

    assert_eq!(
        seen.lock().unwrap().as_deref(),
        Some(format!("Bearer {CANARY}").as_str())
    );
    let body = body_text(resp).await;
    assert!(body.starts_with("you sent: "), "{body}");
    assert!(
        !body.contains(CANARY),
        "the reply leaked the secret: {body}"
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_basic_credential_signs_in_by_url_and_stays_hidden() {
    let (pool, db) = setup_test_db().await;
    let (base, seen) = spawn_echo_upstream().await;
    seed_credential(&pool, "echo", &base, AuthType::Basic, "Aladdin:open sesame").await;
    let tmp = tempfile::tempdir().unwrap();
    let bus = offline_event_bus();

    let resp = dispatch_url(
        &ctx(&pool, tmp.path(), &bus),
        &format!("{base}/whoami"),
        None,
        Method::GET,
        HeaderMap::new(),
        Bytes::new(),
        &crate::api::proxy::Attempt::Retrying,
    )
    .await
    .unwrap();

    assert_eq!(
        seen.lock().unwrap().as_deref(),
        Some("Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==")
    );
    assert_eq!(body_text(resp).await, "you sent: [REDACTED]");

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn absolute_url_records_only_billable_replies_and_preserves_the_bytes() {
    use crate::core::subprocess_origin::{
        init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
    };
    use crate::engine::event_bus::{BusEvent, EventBus};
    use crate::engine::thread_events::billing_provider::BillingProvider;
    use crate::engine::thread_events::ThreadEvent;
    use std::time::Duration;

    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    let mut events = bus.subscribe();
    let thread = uuid::Uuid::new_v4();
    init_agent_origin_secret("secret-for-actor-tests".into());
    let token = mint_agent_origin_token(Some(thread), 1, Some("trg-test")).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
    headers.insert(
        axum::http::header::ACCEPT_ENCODING,
        "gzip, br".parse().unwrap(),
    );
    let tmp = tempfile::tempdir().unwrap();
    let context = ctx(&pool, tmp.path(), &bus);
    let known = b"data: {\"model\":\"served-model\",\"usage\":{\"prompt_tokens\":9}}\n\n";
    let speech = r#"{"model":"tts-1-hd","input":"Héllo"}"#.as_bytes();
    let model = br#"{"model":"test-model"}"#.as_slice();
    for (status, path, request, reply, expected) in [
        (
            StatusCode::OK,
            "/v1/responses",
            model,
            known.as_slice(),
            Some(Some(9)),
        ),
        (
            StatusCode::OK,
            "/v1/responses",
            model,
            b"finished",
            Some(None),
        ),
        (
            StatusCode::FORBIDDEN,
            "/v1/responses",
            model,
            b"refused",
            None,
        ),
        (
            StatusCode::OK,
            "/v1/threads/example/messages",
            model,
            b"created",
            None,
        ),
        (
            StatusCode::OK,
            "/v1/audio/speech",
            speech,
            b"\xff\xf3audio",
            Some(Some(5)),
        ),
    ] {
        let upstream = Router::new().fallback(any(move |req: axum::extract::Request| async move {
            assert_eq!(req.headers()["authorization"], format!("Bearer {CANARY}"));
            assert_eq!(
                req.headers()
                    .get(axum::http::header::ACCEPT_ENCODING)
                    .and_then(|value| value.to_str().ok()),
                Some("identity"),
                "model provider calls strip caller compression; credential redaction requests identity"
            );
            assert_eq!(
                axum::body::to_bytes(req.into_body(), 1024).await.unwrap(),
                request
            );
            (
                status,
                [("content-type", "application/octet-stream")],
                reply,
            )
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        seed_credential(&pool, "fixture", &base, AuthType::Bearer, CANARY).await;
        let mut target = resolve_url_target(&pool, &format!("{base}{path}"), None)
            .await
            .unwrap();
        // Only substitute billing evidence; credential resolution and forwarding stay loopback.
        target.model_provider = Some(BillingProvider::Openai);
        let response = dispatch_url_target(
            &context,
            target,
            Method::POST,
            headers.clone(),
            Bytes::from_static(request),
            &crate::api::proxy::Attempt::Retrying,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap(),
            reply
        );
        server.abort();
        if let Some(input) = expected {
            let captured = tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(captured.emitting_trigger_id.as_deref(), Some("trg-test"));
            let BusEvent::Thread {
                thread_id,
                event:
                    ThreadEvent::ContextCaptured {
                        usage,
                        cost_unknown,
                        provider,
                        ..
                    },
                ..
            } = captured.typed
            else {
                panic!("expected a ContextCaptured event");
            };
            assert_eq!(thread_id, thread);
            assert_eq!(provider, Some(BillingProvider::Openai.into()));
            assert_eq!(usage.map(|u| u.input_tokens), input);
            assert_eq!(cost_unknown, input.is_none());
        }
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(200), events.recv())
            .await
            .is_err()
    );
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_redirect_to_another_origin_is_refused() {
    let (pool, db) = setup_test_db().await;
    let (base, _) = spawn_echo_upstream().await;
    seed_credential(&pool, "echo", &base, AuthType::Bearer, CANARY).await;
    let tmp = tempfile::tempdir().unwrap();
    let bus = offline_event_bus();

    let err = dispatch_url(
        &ctx(&pool, tmp.path(), &bus),
        &format!("{base}/redirect"),
        None,
        Method::GET,
        HeaderMap::new(),
        Bytes::new(),
        &crate::api::proxy::Attempt::Retrying,
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_GATEWAY, "{}", err.1);
    assert!(!err.1.contains(CANARY), "{}", err.1);

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn two_accounts_on_one_provider_are_never_picked_between_silently() {
    let (pool, db) = setup_test_db().await;
    seed_oauth_connection(&pool, "google", GOOGLE_TOKEN_URL, CANARY).await;
    seed_oauth_connection(&pool, "gyoutube", GOOGLE_TOKEN_URL, CANARY).await;
    let url = "https://www.googleapis.com/youtube/v3/channels?part=id&mine=true";

    let err = resolve_url_target(&pool, url, None).await.unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST, "{}", err.1);
    assert!(err.1.contains("google, gyoutube"), "{}", err.1);
    assert!(!err.1.contains(CANARY), "{}", err.1);
    let http = credential_for_url(&pool, url, None).await.unwrap().oauth;
    assert_eq!(
        http,
        UrlAccount::Refused(err.1.clone()),
        "http_request disagrees"
    );

    let target = resolve_url_target(&pool, url, Some("gyoutube"))
        .await
        .unwrap();
    assert_eq!(target.oauth_provider.as_deref(), Some("gyoutube"));
    assert_eq!(target.base_url, "https://www.googleapis.com");
    assert_eq!(target.path, "/youtube/v3/channels");
    assert_eq!(
        credential_for_url(&pool, url, Some("gyoutube"))
            .await
            .unwrap()
            .oauth,
        UrlAccount::Account("gyoutube".into())
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_named_account_off_its_issuers_hosts_is_refused() {
    let (pool, db) = setup_test_db().await;
    seed_oauth_connection(&pool, "gyoutube", GOOGLE_TOKEN_URL, CANARY).await;
    seed_oauth_connection(&pool, "google", "https://idp.example.test/token", CANARY).await;

    for (url, named) in [
        ("https://api.github.com/user", "gyoutube"),
        ("https://api.example.test/x", "gyoutube"),
        ("https://www.googleapis.com/x", "google"),
        ("https://www.googleapis.com/x", "ghealth"),
    ] {
        let err = resolve_url_target(&pool, url, Some(named))
            .await
            .unwrap_err();
        assert_eq!(
            err.0,
            StatusCode::BAD_REQUEST,
            "{named} on {url}: {}",
            err.1
        );
        assert!(err.1.contains(named), "{}", err.1);
        assert!(!err.1.contains(CANARY), "{}", err.1);
    }
    let target = resolve_url_target(&pool, "https://www.googleapis.com/x", None)
        .await
        .unwrap();
    assert_eq!(
        target.oauth_provider.as_deref(),
        Some("gyoutube"),
        "a google-named connection on a foreign issuer does not cover Google"
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

mod guard_tests {
    #[test]
    fn every_registry_api_base_carries_its_providers_token() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../system-knowhow");
        let providers = crate::core::oauth_registry::load_providers(Some(&dir));
        assert!(!providers.is_empty());
        for row in providers {
            assert_eq!(
                crate::core::oauth::provider_for_url(&row.base_url),
                Some(row.id.as_str()),
                "{}",
                row.base_url
            );
        }
    }
}
