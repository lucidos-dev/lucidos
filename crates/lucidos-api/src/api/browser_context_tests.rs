use axum::body::Body;
use axum::http::Method;
use lucidos_gateway_constants::HEADER_LOCAL_BROWSER;
use serde_json::{json, Value};
use tower::ServiceExt as _;

use super::*;
use crate::api::gateway_stamp::test_support::{insert_stamped_origin, stamped_device_headers};
use crate::api::AppState;
use crate::core::oauth::{prepare_oauth_flow, CallbackRoute};
use crate::core::oauth_callback::{browser_for_device, BrowserOrigin};

const ORIGIN: &str = "https://lucidos.corp.example:8443";
const WEB_URI: &str = "https://lucidos.corp.example:8443/~/oauth/callback";
const LOOPBACK_URI: &str = "http://127.0.0.1:14981/oauth/callback";

fn new_device() -> String {
    uuid::Uuid::new_v4().to_string()
}

struct Sent(Request);

impl Sent {
    fn new(method: Method, uri: &str, device: &str) -> Self {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::empty())
            .unwrap();
        request.headers_mut().extend(stamped_device_headers(device));
        Self(request)
    }

    fn relayed(method: Method, uri: &str, device: &str) -> Self {
        Self::new(method, uri, device).with("x-forwarded-prefix", "/dev@cloud/")
    }

    fn with(mut self, name: &'static str, value: &str) -> Self {
        self.0.headers_mut().insert(name, value.parse().unwrap());
        self
    }

    fn without(mut self, name: &str) -> Self {
        self.0.headers_mut().remove(name);
        self
    }

    fn stamped(mut self, device: &str, origin: &str) -> Self {
        insert_stamped_origin(self.0.headers_mut(), device, origin);
        self
    }

    fn json(mut self, body: Value) -> Self {
        *self.0.body_mut() = Body::from(body.to_string());
        self
    }
}

#[test]
fn only_a_page_on_the_engines_own_loopback_port_is_local() {
    let device = new_device();
    let page = || {
        Sent::new(Method::GET, "/threads/list", &device)
            .with("host", "127.0.0.1:17173")
            .with("sec-fetch-site", "same-origin")
    };
    assert!(observe(&page().0).unwrap().local);
    for other in [
        page().without("sec-fetch-site"),
        page().with("sec-fetch-site", "cross-site"),
        page().with("host", "lucidos.corp.example:8443"),
        page().without("host"),
        page().without(crate::core::subprocess_origin::HEADER_DEVICE_ID),
    ] {
        assert_eq!(observe(&other.0), None);
    }
}

#[test]
fn a_proxied_browser_is_classified_by_what_its_gateway_stamped() {
    let origin = |sent: Sent| observe(&sent.0).unwrap().origin;
    let post = |device: &str| Sent::relayed(Method::POST, "/chat/stream", device);
    let known = BrowserOrigin::Known(ORIGIN.into());

    let device = new_device();
    assert_eq!(origin(post(&device).stamped(&device, ORIGIN)), known);
    let device = new_device();
    assert_eq!(
        origin(post(&device).stamped("another-device", ORIGIN)),
        BrowserOrigin::NotConfirmed
    );
    let device = new_device();
    let keyless = post(&device).without(lucidos_gateway_stamp::HEADER_GATEWAY_STAMP);
    assert_eq!(origin(keyless), BrowserOrigin::NoSharedKey);
    let device = new_device();
    let direct_https = post(&device)
        .without(lucidos_gateway_stamp::HEADER_GATEWAY_STAMP)
        .with("origin", ORIGIN)
        .with("sec-fetch-site", "same-origin");
    assert_eq!(origin(direct_https), known);
}

#[test]
fn a_phone_connects_an_account_through_two_gateways() {
    crate::test_support::run_on_engine_runtime(
        "api::browser_context::tests::a_phone_connects_an_account_through_two_gateways",
        phone_case,
    );
}

struct Fixture {
    state: AppState,
}

impl Fixture {
    async fn send(&self, sent: Sent) -> Value {
        let response = crate::api::api_routes(&self.state)
            .oneshot(sent.0)
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap_or(Value::Null)
    }

    async fn settings(&self, sent: Sent) -> Result<String, String> {
        let answer = self
            .send(sent.json(json!({"provider": "acme", "scopes": "read"})))
            .await;
        match answer["auth_url"].as_str() {
            Some(url) => Ok(redirect_of(url)),
            None => Err(answer["error"].as_str().expect("a refusal").to_string()),
        }
    }

    async fn agent(&self, device: Option<&str>) -> Result<String, String> {
        prepare_oauth_flow(
            &self.state.pool,
            &self.state.engine.event_bus,
            "acme",
            "read",
            None,
            CallbackRoute::for_device(device),
        )
        .await
        .map(|flow| redirect_of(&flow.auth_url))
        .map_err(|e| e.to_string())
    }
}

fn redirect_of(auth_url: &str) -> String {
    let url = reqwest::Url::parse(auth_url).unwrap();
    url.query_pairs()
        .find(|(name, _)| name == "redirect_uri")
        .expect("an authorize URL names its redirect")
        .1
        .into_owned()
}

async fn phone_case() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    crate::test_support::seed_credential(
        engine.pool(),
        "acme",
        "https://api.example.com",
        crate::core::AuthType::OauthClient,
        &json!({
            "client_id": "cid",
            "client_secret": "secret",
            "auth_url": "https://oauth.example.com/authorize",
            "token_url": "https://oauth.example.com/token",
            "web_redirect_uris": [WEB_URI],
        })
        .to_string(),
    )
    .await;
    let workspace_path = engine.workspace_path().to_path_buf();
    let f = Fixture {
        state: crate::api::permission_requests::test_fixtures::permission_test_state(
            engine,
            workspace_path,
        )
        .await,
    };
    std::env::set_var("LUCIDOS_GATEWAY_PORT", "1");
    let connect = |device: &str| Sent::relayed(Method::POST, "/oauth/reauthorize", device);
    let get = |device: &str| Sent::relayed(Method::GET, "/oauth/providers", device);
    let chat = |device: &str| Sent::relayed(Method::POST, "/chat/stream", device);

    let phone = new_device();
    let first_post = connect(&phone).stamped(&phone, ORIGIN);
    assert_eq!(f.settings(first_post).await.as_deref(), Ok(WEB_URI));

    let phone = new_device();
    let refusal = f.agent(Some(&phone)).await.unwrap_err();
    assert!(refusal.contains("Send a message"), "{refusal}");
    f.send(get(&phone)).await;
    let refusal = f.agent(Some(&phone)).await.unwrap_err();
    assert!(refusal.contains("Send a message"), "{refusal}");
    f.send(chat(&phone).stamped(&phone, ORIGIN)).await;
    assert_eq!(f.agent(Some(&phone)).await.as_deref(), Ok(WEB_URI));
    f.send(get(&phone)).await;
    assert_eq!(f.agent(Some(&phone)).await.as_deref(), Ok(WEB_URI));

    let phone = new_device();
    let old_gateway = f.settings(connect(&phone)).await.unwrap_err();
    assert!(old_gateway.contains("both computers"), "{old_gateway}");
    let refusal = f.agent(Some(&phone)).await.unwrap_err();
    assert!(refusal.contains("both computers"), "{refusal}");

    let phone = new_device();
    let unsigned = get(&phone).without(lucidos_gateway_stamp::HEADER_GATEWAY_STAMP);
    f.send(unsigned).await;
    let refusal = f.agent(Some(&phone)).await.unwrap_err();
    assert!(refusal.contains("Restart it"), "{refusal}");

    let phone = new_device();
    let other_port = "https://lucidos.corp.example:9443";
    let unregistered = connect(&phone).stamped(&phone, other_port);
    let refusal = f.settings(unregistered).await.unwrap_err();
    assert!(
        refusal.contains("Register https://lucidos.corp.example:9443/~/oauth/callback"),
        "{refusal}"
    );
    let plain = connect(&phone).stamped(&phone, "http://192.168.1.20:8080");
    let refusal = f.settings(plain).await.unwrap_err();
    assert!(refusal.contains("over https"), "{refusal}");

    let desktop = new_device();
    let local = connect(&desktop)
        .stamped(&desktop, "https://localhost:5251")
        .with(HEADER_LOCAL_BROWSER, "1");
    assert_eq!(f.settings(local).await.as_deref(), Ok(LOOPBACK_URI));
    assert_eq!(f.agent(Some(&desktop)).await.as_deref(), Ok(LOOPBACK_URI));
    assert_eq!(f.agent(None).await.as_deref(), Ok(LOOPBACK_URI));

    let own_port = new_device();
    f.send(
        Sent::new(Method::GET, "/oauth/providers", &own_port)
            .with("host", "127.0.0.1:17173")
            .with("sec-fetch-site", "same-origin"),
    )
    .await;
    assert!(browser_for_device(&own_port).unwrap().local);
    assert_eq!(f.agent(Some(&own_port)).await.as_deref(), Ok(LOOPBACK_URI));

    f.state.pool.close().await;
    crate::test_support::teardown_test_db(&db).await;
}
