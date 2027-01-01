use super::*;
use crate::core::oauth::AuthorizationGrant;

fn unique_state(prefix: &str) -> String {
    format!(
        "{prefix}{STATE_PREFIX_SEPARATOR}{}",
        uuid::Uuid::new_v4().simple()
    )
}

fn browser(prefix: &str, local: bool, origin: Option<&str>) -> BrowserContext {
    BrowserContext {
        prefix: prefix.into(),
        local,
        origin: origin.map_or(BrowserOrigin::NotSeen, known),
    }
}

fn known(origin: &str) -> BrowserOrigin {
    BrowserOrigin::Known(origin.into())
}

const STAMPED: GatewayProof<'static> = GatewayProof {
    device: true,
    origin: None,
};

fn proxied(extra: &[(&'static str, &str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-prefix", "/dev@cloud/".parse().unwrap());
    for (name, value) in extra {
        headers.append(*name, value.parse().unwrap());
    }
    headers
}

fn origin_of(method: Method, headers: &HeaderMap, proof: GatewayProof<'_>) -> BrowserOrigin {
    BrowserContext::of_request(&method, headers, proof)
        .expect("a proxied request has a context")
        .origin
}

#[test]
fn without_a_gateway_the_engine_binds_the_port_itself() {
    for browser in [
        None,
        Some(browser("/dev/", true, None)),
        Some(last_seen_browser("a-device-never-heard-from")),
    ] {
        assert_eq!(
            CallbackRoute::select(false, browser),
            CallbackRoute::OwnListener
        );
    }
    assert_eq!(CallbackRoute::OwnListener.state_for("n0nce"), "n0nce");
}

#[test]
fn under_a_gateway_the_state_names_the_browser_prefix() {
    let route = CallbackRoute::select(true, Some(browser("/dev@cloud/", true, None)));
    assert_eq!(route.state_for("n0nce"), "/dev@cloud/~n0nce");
}

#[test]
fn a_flow_with_no_device_falls_back_to_a_local_browser() {
    let CallbackRoute::Gateway(browser) = CallbackRoute::select(true, None) else {
        panic!("a gateway owns the port");
    };
    assert!(browser.local);
}

#[test]
fn a_named_device_never_heard_from_is_not_taken_for_a_local_one() {
    let browser = last_seen_browser(&uuid::Uuid::new_v4().to_string());
    assert!(!browser.local);
    assert_eq!(browser.origin, BrowserOrigin::NotSeen);
}

#[test]
fn only_a_proxied_request_carries_a_browser_context() {
    assert_eq!(
        BrowserContext::of_request(&Method::GET, &HeaderMap::new(), STAMPED),
        None
    );
    assert_eq!(
        BrowserContext::of_request(&Method::GET, &proxied(&[]), STAMPED),
        Some(browser("/dev@cloud/", false, None))
    );
}

#[test]
fn a_browser_is_local_only_by_the_gateways_stamp() {
    let local = |value| {
        BrowserContext::of_request(
            &Method::GET,
            &proxied(&[(HEADER_LOCAL_BROWSER, value)]),
            STAMPED,
        )
        .unwrap()
        .local
    };
    assert!(!local("yes"));
    assert!(local("1"));
}

#[test]
fn a_missing_origin_names_its_cause() {
    let bare = proxied(&[]);
    for (method, stamped) in [
        (Method::GET, BrowserOrigin::NotSeen),
        (Method::HEAD, BrowserOrigin::NotSeen),
        (Method::POST, BrowserOrigin::NotConfirmed),
        (Method::PUT, BrowserOrigin::NotConfirmed),
        (Method::DELETE, BrowserOrigin::NotConfirmed),
    ] {
        assert_eq!(origin_of(method.clone(), &bare, STAMPED), stamped);
        assert_eq!(
            origin_of(method, &bare, GatewayProof::default()),
            BrowserOrigin::NoSharedKey
        );
    }
}

#[test]
fn a_verified_origin_wins_over_a_raw_one() {
    let raw = proxied(&[
        ("origin", "https://raw.example"),
        ("sec-fetch-site", "same-origin"),
    ]);
    let proof = GatewayProof {
        device: true,
        origin: Some("https://host.example:8443"),
    };
    assert_eq!(
        origin_of(Method::GET, &raw, proof),
        known("https://host.example:8443")
    );
}

#[test]
fn a_raw_origin_counts_only_from_one_same_origin_browser_request() {
    const SAME: (&str, &str) = ("sec-fetch-site", "same-origin");
    const ORIGIN: (&str, &str) = ("origin", "https://host.example");
    let read = |headers: &[(&'static str, &str)]| {
        origin_of(Method::POST, &proxied(headers), GatewayProof::default())
    };
    for (raw, serialized) in [
        (
            "https://Laptop.Example.ts.net",
            "https://laptop.example.ts.net",
        ),
        ("https://host.example:8443", "https://host.example:8443"),
        ("https://host.example:443", "https://host.example"),
    ] {
        assert_eq!(read(&[("origin", raw), SAME]), known(serialized));
    }
    for refused in [
        &[ORIGIN][..],
        &[ORIGIN, ("sec-fetch-site", "cross-site")],
        &[ORIGIN, ("sec-fetch-site", "same-site")],
        &[ORIGIN, SAME, SAME],
        &[ORIGIN, ORIGIN, SAME],
        &[("origin", "null"), SAME],
        &[("origin", "file:///etc/passwd"), SAME],
    ] {
        assert_eq!(read(refused), BrowserOrigin::NoSharedKey, "{refused:?}");
    }
}

#[test]
fn the_web_redirect_uri_sits_on_the_browsers_origin() {
    assert_eq!(
        web_redirect_uri("https://host.example"),
        "https://host.example/~/oauth/callback"
    );
}

#[test]
fn a_device_is_remembered_by_its_latest_prefix_and_last_origin() {
    let device = uuid::Uuid::new_v4().to_string();
    assert_eq!(browser_for_device(&device), None);
    note_browser(
        &device,
        browser("/dev/", false, Some("https://host.example")),
    );
    let merged = note_browser(&device, browser("/dev@cloud/", false, None));
    let expected = browser("/dev@cloud/", false, Some("https://host.example"));
    assert_eq!(merged, expected);
    assert_eq!(browser_for_device(&device), Some(expected));
}

#[test]
fn a_later_request_replaces_an_origin_only_with_better_news() {
    use BrowserOrigin::{NoSharedKey, NotConfirmed, NotSeen};
    let a = || known("https://a.example");
    for (earlier, now, then) in [
        (NotSeen, a(), a()),
        (NotConfirmed, a(), a()),
        (NoSharedKey, a(), a()),
        (known("https://b.example"), a(), a()),
        (a(), NotSeen, a()),
        (a(), NotConfirmed, a()),
        (a(), NoSharedKey, a()),
        (NotSeen, NotConfirmed, NotConfirmed),
        (NotConfirmed, NotSeen, NotConfirmed),
        (NotConfirmed, NoSharedKey, NoSharedKey),
        (NoSharedKey, NotSeen, NotSeen),
        (NoSharedKey, NotConfirmed, NotConfirmed),
    ] {
        assert_eq!(
            now.clone().after(Some(&earlier)),
            then,
            "{earlier:?}, {now:?}"
        );
    }
}

async fn deliver_to_flow(
    pending: PendingCallback,
    query: &str,
    connected: bool,
) -> (AuthorizationGrant, CallbackDelivery) {
    let flow = tokio::spawn(async move {
        let received = pending.received().await.unwrap();
        received.reply.settle(connected);
        received.grant
    });
    let delivery = deliver_callback(query).await;
    (flow.await.unwrap(), delivery)
}

#[tokio::test]
async fn a_delivered_callback_reaches_its_flow_and_closes_the_slot() {
    let state = unique_state("/dev/");
    let pending = PendingCallback::open(&state, "testprov");
    let query = format!("code=the-code&state={}", urlencoding::encode(&state));

    let (grant, delivery) = deliver_to_flow(pending, &query, true).await;
    let CallbackDelivery::Accepted {
        state: page_state,
        page,
    } = delivery
    else {
        panic!("the open flow owns its state");
    };
    assert_eq!(page_state, CallbackPageState::Connected);
    assert!(page.contains("Connected"), "{page}");
    assert_eq!(grant.code, "the-code");

    assert!(
        matches!(
            deliver_callback(&query).await,
            CallbackDelivery::Unclaimed { .. }
        ),
        "a replay finds no slot"
    );
}

#[tokio::test]
async fn a_flow_that_fails_after_the_callback_gets_the_failure_page() {
    let state = unique_state("/dev/");
    let pending = PendingCallback::open(&state, "testprov");
    let query = format!("code=the-code&state={}", urlencoding::encode(&state));

    let (_, delivery) = deliver_to_flow(pending, &query, false).await;
    let CallbackDelivery::Accepted { state, page } = delivery else {
        panic!("the open flow owns its state");
    };
    assert_eq!(state, CallbackPageState::Failed);
    assert!(page.contains("Connection failed"), "{page}");
    assert!(!page.contains("Connected"), "{page}");
}

#[tokio::test(start_paused = true)]
async fn a_flow_that_has_not_settled_in_time_leaves_the_page_pending() {
    let state = unique_state("/dev/");
    let pending = PendingCallback::open(&state, "testprov");
    let query = format!("code=the-code&state={}", urlencoding::encode(&state));
    let flow = tokio::spawn(async move {
        let received = pending.received().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        drop(received);
    });

    let CallbackDelivery::Accepted { state, page } = deliver_callback(&query).await else {
        panic!("the open flow owns its state");
    };
    assert_eq!(state, CallbackPageState::Pending);
    assert!(page.contains("Authorization received"), "{page}");
    flow.abort();
}

#[tokio::test]
async fn a_flow_that_ends_without_settling_leaves_the_page_pending() {
    let state = unique_state("/dev/");
    let pending = PendingCallback::open(&state, "testprov");
    let query = format!("code=the-code&state={}", urlencoding::encode(&state));
    let flow = tokio::spawn(async move { drop(pending.received().await) });

    let CallbackDelivery::Accepted { state, .. } = deliver_callback(&query).await else {
        panic!("the open flow owns its state");
    };
    assert_eq!(state, CallbackPageState::Pending);
    flow.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_callback_for_a_flow_that_already_ended_fails_at_once() {
    let state = unique_state("/dev/");
    let (deliver, received) = tokio::sync::oneshot::channel();
    drop(received);
    pending().insert(
        state.clone(),
        PendingEntry {
            provider: "testprov".to_string(),
            deliver,
        },
    );
    let query = format!("code=the-code&state={}", urlencoding::encode(&state));

    let started = tokio::time::Instant::now();
    let CallbackDelivery::Accepted { state, .. } = deliver_callback(&query).await else {
        panic!("the open slot owns its state");
    };
    assert_eq!(state, CallbackPageState::Failed);
    assert_eq!(
        started.elapsed(),
        std::time::Duration::ZERO,
        "no flow can settle the page"
    );
}

#[test]
fn the_page_wait_stays_under_the_gateways_engine_timeout() {
    assert!(
        crate::core::oauth::PAGE_SETTLE_WAIT < lucidos_engine_socket::OAUTH_CALLBACK_HOP_TIMEOUT
    );
}

#[tokio::test]
async fn a_delivered_callback_hands_its_flow_the_issued_client_id() {
    let state = unique_state("/dev/");
    let pending = PendingCallback::open(&state, "ChatGPT");
    let query = format!(
        "code=the-code&state={}&client_id=app_issued",
        urlencoding::encode(&state)
    );
    let (grant, delivery) = deliver_to_flow(pending, &query, true).await;
    assert!(matches!(delivery, CallbackDelivery::Accepted { .. }));
    assert_eq!(
        grant,
        AuthorizationGrant {
            code: "the-code".into(),
            client_id: Some("app_issued".into()),
        }
    );
}

#[tokio::test]
async fn a_provider_denial_is_delivered_as_the_flows_error() {
    let state = unique_state("/dev/");
    let pending = PendingCallback::open(&state, "testprov");
    let query = format!("error=access_denied&state={}", urlencoding::encode(&state));
    assert!(matches!(
        deliver_callback(&query).await,
        CallbackDelivery::Accepted {
            state: CallbackPageState::Refused,
            ..
        }
    ));
    let error = pending.received().await.unwrap_err().to_string();
    assert!(error.contains("access_denied"), "{error}");
}

#[tokio::test]
async fn an_unknown_or_tampered_state_is_refused() {
    let state = unique_state("/dev/");
    let _pending = PendingCallback::open(&state, "testprov");
    let nonce = state.rsplit_once(STATE_PREFIX_SEPARATOR).unwrap().1;

    for forged in [
        format!("code=x&state=/other/~{nonce}"),
        format!("code=x&state={nonce}"),
        "code=x&state=/dev/~not-a-nonce-we-issued".to_string(),
        "code=x".to_string(),
    ] {
        assert!(
            matches!(
                deliver_callback(&forged).await,
                CallbackDelivery::Unclaimed { .. }
            ),
            "{forged} must not reach the flow"
        );
    }
    assert!(
        pending().contains_key(&state),
        "a refused callback leaves the real flow waiting"
    );
}

#[tokio::test]
async fn a_finished_flow_cannot_be_delivered_to() {
    let state = unique_state("/dev/");
    drop(PendingCallback::open(&state, "testprov"));
    let query = format!("code=x&state={}", urlencoding::encode(&state));
    assert!(matches!(
        deliver_callback(&query).await,
        CallbackDelivery::Unclaimed { .. }
    ));
}
