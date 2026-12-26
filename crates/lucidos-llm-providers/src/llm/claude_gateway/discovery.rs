use std::error::Error;
use std::fmt;
use std::io::{self, ErrorKind};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use serde::Deserialize;
use tokio::time::Instant;

use super::token_endpoint::gateway_client_builder;
use super::GatewayOrigin;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const GATEWAY_PROTOCOL_VERSION: u64 = 1;
const RECOVERY_WINDOW: Duration = Duration::from_secs(6);
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];

pub(super) const DISCOVERY_PATH: &str = "/.well-known/oauth-authorization-server";

/// INVARIANT: The gateway's OAuth endpoints. All lie on the gateway origin, so the
/// device code and the tokens never leave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayEndpoints {
    pub device_authorization: String,
    pub token: String,
    pub revocation: Option<String>,
}

#[derive(Deserialize)]
struct DiscoveryDocument {
    issuer: String,
    device_authorization_endpoint: Option<String>,
    token_endpoint: Option<String>,
    revocation_endpoint: Option<String>,
    gateway_protocol_version: Option<serde_json::Value>,
}

#[derive(Debug)]
pub(super) struct NameLookupFailed(pub(super) io::Error);

impl fmt::Display for NameLookupFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DNS lookup failed: {}", self.0)
    }
}

impl Error for NameLookupFailed {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.0)
    }
}

struct SystemResolver;

impl reqwest::dns::Resolve for SystemResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str().to_owned(), 0))
                .await
                .map_err(NameLookupFailed)?;
            Ok(Box::new(addresses) as reqwest::dns::Addrs)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectFailure {
    Dns,
    ConnectionRefused,
    NetworkUnreachable,
    HostUnreachable,
    NetworkDown,
}

impl fmt::Display for ConnectFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Dns => "DNS lookup failed",
            Self::ConnectionRefused => "connection refused",
            Self::NetworkUnreachable => "network unreachable",
            Self::HostUnreachable => "host unreachable",
            Self::NetworkDown => "network down",
        })
    }
}

fn classify<'a>(
    is_connect: bool,
    is_timeout: bool,
    chain: impl IntoIterator<Item = &'a (dyn Error + 'static)>,
) -> Option<ConnectFailure> {
    if !is_connect || is_timeout {
        return None;
    }
    chain.into_iter().find_map(|cause| {
        if cause.is::<NameLookupFailed>() {
            return Some(ConnectFailure::Dns);
        }
        match cause.downcast_ref::<io::Error>()?.kind() {
            ErrorKind::ConnectionRefused => Some(ConnectFailure::ConnectionRefused),
            ErrorKind::NetworkUnreachable => Some(ConnectFailure::NetworkUnreachable),
            ErrorKind::HostUnreachable => Some(ConnectFailure::HostUnreachable),
            ErrorKind::NetworkDown => Some(ConnectFailure::NetworkDown),
            _ => None,
        }
    })
}

#[derive(Debug)]
pub(super) struct DiscoveryUnreachable {
    pub(super) origin: GatewayOrigin,
    class: ConnectFailure,
    attempts: usize,
    elapsed: Duration,
}

impl fmt::Display for DiscoveryUnreachable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "could not reach {} ({}; {} {} over {:.1} s)",
            self.origin,
            self.class,
            self.attempts,
            if self.attempts == 1 { "try" } else { "tries" },
            self.elapsed.as_secs_f64()
        )
    }
}

impl Error for DiscoveryUnreachable {}

pub(crate) enum DiscoveryAttempts {
    Once,
    WithinRecoveryWindow,
}

enum Clock {
    Tokio,
    #[cfg(any(test, feature = "test-support"))]
    Manual(Arc<super::mock_gateway::ManualClock>),
}

impl Clock {
    fn now(&self) -> Instant {
        match self {
            Self::Tokio => Instant::now(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Manual(clock) => clock.now(),
        }
    }

    async fn pause(&self, delay: Duration) {
        match self {
            Self::Tokio => tokio::time::sleep(delay).await,
            #[cfg(any(test, feature = "test-support"))]
            Self::Manual(clock) => clock.pause(delay).await,
        }
    }

    async fn until(&self, deadline: Instant) {
        match self {
            Self::Tokio => tokio::time::sleep_until(deadline).await,
            #[cfg(any(test, feature = "test-support"))]
            Self::Manual(clock) => clock.until(deadline).await,
        }
    }
}

pub(crate) struct DiscoveryTransport {
    client: reqwest::Client,
    clock: Clock,
}

impl Default for DiscoveryTransport {
    fn default() -> Self {
        static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
            gateway_client_builder()
                .dns_resolver(Arc::new(SystemResolver))
                .build()
                .expect("Claude gateway discovery client builder")
        });
        Self {
            client: CLIENT.clone(),
            clock: Clock::Tokio,
        }
    }
}

impl DiscoveryTransport {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn with_clock(
        client: reqwest::Client,
        clock: Arc<super::mock_gateway::ManualClock>,
    ) -> Self {
        Self {
            client,
            clock: Clock::Manual(clock),
        }
    }

    pub(super) fn now(&self) -> Instant {
        self.clock.now()
    }

    pub(crate) async fn discover(
        &self,
        origin: &GatewayOrigin,
        mode: DiscoveryAttempts,
    ) -> Result<GatewayEndpoints, BoxError> {
        let url = format!("{origin}{DISCOVERY_PATH}");
        let error = match attempt(&self.client, origin, &url).await {
            Ok(endpoints) => return Ok(endpoints),
            Err(error) => error,
        };
        let start = self.now();
        if matches!(mode, DiscoveryAttempts::Once) || crate::llm::metered::call_deadline().is_some()
        {
            return Err(error.report(&url));
        }
        let Some(mut class) = error.retryable() else {
            return Err(error.report(&url));
        };
        let deadline = start + RECOVERY_WINDOW;
        let mut attempts = 1;
        for delay in RETRY_DELAYS {
            if self.now() + delay >= deadline {
                break;
            }
            self.clock.pause(delay).await;
            if self.now() >= deadline {
                break;
            }
            attempts += 1;
            // INVARIANT: The deadline bounds headers, body and validation, not just connect.
            let result = tokio::select! {
                biased;
                _ = self.clock.until(deadline) => break,
                result = attempt(&self.client, origin, &url) => result,
            };
            if self.now() >= deadline {
                break;
            }
            match result {
                Ok(endpoints) => {
                    crate::log_legacy!("[ClaudeGateway] Discovery for {origin} recovered on attempt {attempts} after {class}");
                    return Ok(endpoints);
                }
                Err(error) => match error.retryable() {
                    Some(next) => class = next,
                    None => return Err(error.report(&url)),
                },
            }
        }
        Err(DiscoveryUnreachable {
            origin: origin.clone(),
            class,
            attempts,
            elapsed: self.now() - start,
        }
        .into())
    }
}

pub(crate) async fn discover(
    origin: &GatewayOrigin,
    mode: DiscoveryAttempts,
) -> Result<GatewayEndpoints, BoxError> {
    DiscoveryTransport::default().discover(origin, mode).await
}

enum AttemptError {
    Send(reqwest::Error),
    Response(BoxError),
}

impl AttemptError {
    fn report(self, url: &str) -> BoxError {
        match self {
            Self::Send(error) => format!("could not reach {url}: {error}").into(),
            Self::Response(error) => error,
        }
    }

    fn retryable(&self) -> Option<ConnectFailure> {
        let Self::Send(error) = self else { return None };
        classify(
            error.is_connect(),
            error.is_timeout(),
            std::iter::successors(error.source(), |&cause| cause.source()),
        )
    }
}

async fn attempt(
    client: &reqwest::Client,
    origin: &GatewayOrigin,
    url: &str,
) -> Result<GatewayEndpoints, AttemptError> {
    let resp = send(client, url).await.map_err(AttemptError::Send)?;
    let status = resp.status();
    if !status.is_success() {
        return Err(AttemptError::Response(
            format!("{url} answered {status}, so {origin} is not a Claude gateway").into(),
        ));
    }
    let document: DiscoveryDocument = resp.json().await.map_err(|e| {
        AttemptError::Response(format!("{url} is not an OAuth discovery document: {e}").into())
    })?;
    check(origin, document).map_err(|e| AttemptError::Response(e.into()))
}

async fn send(client: &reqwest::Client, url: &str) -> reqwest::Result<reqwest::Response> {
    client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
}

fn check(origin: &GatewayOrigin, document: DiscoveryDocument) -> Result<GatewayEndpoints, String> {
    let issuer = GatewayOrigin::parse(&document.issuer).ok();
    if issuer.as_ref() != Some(origin) {
        return Err(format!(
            "{origin} names its issuer '{}', so it cannot vouch for its own tokens",
            document.issuer
        ));
    }
    let version = document
        .gateway_protocol_version
        .as_ref()
        .and_then(serde_json::Value::as_u64);
    if version != Some(GATEWAY_PROTOCOL_VERSION) {
        let shown = document
            .gateway_protocol_version
            .map_or_else(|| "none".to_string(), |v| v.to_string());
        return Err(format!(
            "{origin} speaks Claude gateway protocol {shown}; Lucidos speaks \
             {GATEWAY_PROTOCOL_VERSION}"
        ));
    }
    let endpoint = |name: &str, value: Option<String>| match value {
        Some(url) if origin.owns(&url) => Ok(url),
        Some(url) => Err(format!("{origin} puts its {name} on another origin: {url}")),
        None => Err(format!("{origin} names no {name}")),
    };
    Ok(GatewayEndpoints {
        device_authorization: endpoint(
            "device_authorization_endpoint",
            document.device_authorization_endpoint,
        )?,
        token: endpoint("token_endpoint", document.token_endpoint)?,
        revocation: same_origin_revocation(origin, document.revocation_endpoint),
    })
}

fn same_origin_revocation(origin: &GatewayOrigin, endpoint: Option<String>) -> Option<String> {
    let url = endpoint?;
    if origin.owns(&url) {
        return Some(url);
    }
    crate::log_legacy!("[ClaudeGateway] {origin} puts its revocation_endpoint on another origin, so sign-out will not revoke: {url}");
    None
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn document(origin: &str) -> serde_json::Value {
    serde_json::json!({
        "issuer": origin,
        "device_authorization_endpoint": format!("{origin}/oauth/device_authorization"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "revocation_endpoint": format!("{origin}/oauth/revoke"),
        "grant_types_supported": [
            "urn:ietf:params:oauth:grant-type:device_code",
            "refresh_token"
        ],
        "token_endpoint_auth_methods_supported": ["none"],
        "gateway_protocol_version": 1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::claude_gateway::mock_gateway::{ManualClock, MockGateway, ScriptedResolver};
    use axum::http::StatusCode;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    fn checked(
        origin: &str,
        edit: impl FnOnce(&mut serde_json::Value),
    ) -> Result<GatewayEndpoints, String> {
        let origin_value = GatewayOrigin::parse(origin).unwrap();
        let mut value = document(origin);
        edit(&mut value);
        check(&origin_value, serde_json::from_value(value).unwrap())
    }

    #[test]
    fn a_well_formed_document_gives_both_endpoints() {
        let endpoints = checked("https://gateway.example", |_| {}).unwrap();
        assert_eq!(
            endpoints,
            GatewayEndpoints {
                device_authorization: "https://gateway.example/oauth/device_authorization".into(),
                token: "https://gateway.example/oauth/token".into(),
                revocation: Some("https://gateway.example/oauth/revoke".into()),
            }
        );
    }

    #[test]
    fn a_revocation_endpoint_on_another_origin_is_ignored() {
        let endpoints = checked("https://gateway.example", |d| {
            d["revocation_endpoint"] = "https://idp.example/oauth/revoke".into()
        })
        .unwrap();
        assert_eq!(endpoints.revocation, None);
        let none = checked("https://gateway.example", |d| {
            d.as_object_mut().unwrap().remove("revocation_endpoint");
        })
        .unwrap();
        assert_eq!(none.revocation, None);
    }

    #[test]
    fn the_issuer_must_be_the_configured_origin() {
        assert!(checked("https://gateway.example", |d| d["issuer"] =
            "https://GATEWAY.example/".into())
        .is_ok());
        let err = checked("https://gateway.example", |d| {
            d["issuer"] = "https://other.example".into()
        })
        .unwrap_err();
        assert!(err.contains("issuer"), "{err}");
    }

    #[test]
    fn only_protocol_version_1_is_spoken() {
        for version in [
            serde_json::json!(2),
            serde_json::json!("1"),
            serde_json::Value::Null,
        ] {
            let err = checked("https://gateway.example", |d| {
                d["gateway_protocol_version"] = version.clone()
            })
            .unwrap_err();
            assert!(err.contains("protocol"), "{version}: {err}");
        }
    }

    #[test]
    fn an_endpoint_on_another_origin_is_refused() {
        let err = checked("https://gateway.example", |d| {
            d["token_endpoint"] = "https://idp.example/oauth/token".into()
        })
        .unwrap_err();
        assert!(err.contains("another origin"), "{err}");
        let err = checked("https://gateway.example", |d| {
            d.as_object_mut()
                .unwrap()
                .remove("device_authorization_endpoint");
        })
        .unwrap_err();
        assert!(
            err.contains("names no device_authorization_endpoint"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn discover_reads_the_well_known_path() {
        let gateway = MockGateway::start_with_dns().await;
        let endpoints = discover(&gateway.origin, DiscoveryAttempts::WithinRecoveryWindow)
            .await
            .unwrap();
        assert_eq!(endpoints.token, format!("{}/oauth/token", gateway.origin));
        let requests = gateway.seen();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, DISCOVERY_PATH);
        assert_eq!(
            requests[0].user_agent.as_deref(),
            Some(crate::llm::lucidos_user_agent().as_str())
        );
    }

    #[tokio::test]
    async fn discovery_responses_are_terminal_when_invalid() {
        let gateway = MockGateway::start_with_dns().await;
        let mut wrong_issuer = document(gateway.origin.as_str());
        wrong_issuer["issuer"] = "https://other.example".into();
        let mut wrong_version = document(gateway.origin.as_str());
        wrong_version["gateway_protocol_version"] = 2.into();
        for (status, body, diagnostic) in [
            (StatusCode::NOT_FOUND, String::new(), "answered 404"),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                String::new(),
                "answered 503",
            ),
            (
                StatusCode::OK,
                "not JSON".into(),
                "not an OAuth discovery document",
            ),
            (StatusCode::OK, wrong_issuer.to_string(), "cannot vouch"),
            (
                StatusCode::OK,
                wrong_version.to_string(),
                "speaks Claude gateway protocol 2",
            ),
        ] {
            let before = gateway.discovery_gets();
            gateway.reply_to_discovery(status, body);
            let resolver = ScriptedResolver::new(0);
            let clock = ManualClock::new(true);
            let err = DiscoveryTransport::with_clock(resolver.client(), clock.clone())
                .discover(&gateway.origin, DiscoveryAttempts::WithinRecoveryWindow)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(diagnostic), "{err}");
            assert!(clock.pauses().is_empty());
            assert_eq!(resolver.lookups(), 1);
            assert_eq!(gateway.discovery_gets() - before, 1);
        }
    }

    #[test]
    fn discovery_classification_requires_a_known_connect_cause_and_no_timeout() {
        let dns = NameLookupFailed(io::Error::other("lookup failure"));
        let dns_chain = || [&dns as &dyn Error, &dns.0];
        assert_eq!(
            classify(true, false, dns_chain()),
            Some(ConnectFailure::Dns)
        );
        assert_eq!(classify(true, true, dns_chain()), None);
        assert_eq!(classify(false, false, dns_chain()), None);
        for (kind, expected) in [
            (
                ErrorKind::NetworkUnreachable,
                Some(ConnectFailure::NetworkUnreachable),
            ),
            (
                ErrorKind::HostUnreachable,
                Some(ConnectFailure::HostUnreachable),
            ),
            (ErrorKind::NetworkDown, Some(ConnectFailure::NetworkDown)),
            (
                ErrorKind::ConnectionRefused,
                Some(ConnectFailure::ConnectionRefused),
            ),
            (ErrorKind::ConnectionReset, None),
            (ErrorKind::UnexpectedEof, None),
            (ErrorKind::TimedOut, None),
            (ErrorKind::Other, None),
        ] {
            let cause = io::Error::new(kind, "DNS lookup failed");
            assert_eq!(
                classify(true, false, [&cause as &dyn Error]),
                expected,
                "{kind:?}"
            );
        }
    }

    #[tokio::test]
    async fn discovery_cuts_off_a_stalled_retry_body_at_six_seconds() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = GatewayOrigin::parse(&format!(
            "http://localhost:{}",
            listener.local_addr().unwrap().port()
        ))
        .unwrap();
        let clock = ManualClock::new(true);
        let resolver = ScriptedResolver::new(1);
        let transport = DiscoveryTransport::with_clock(resolver.client(), clock.clone());
        let mut discovery =
            std::pin::pin!(transport.discover(&origin, DiscoveryAttempts::WithinRecoveryWindow));
        let response_started = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 8_192];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
                .await
                .unwrap();
            socket
        };
        let _socket = tokio::select! {
            socket = response_started => socket,
            result = &mut discovery => panic!("discovery ended before the response: {result:?}"),
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("retry did not reach the server"),
        };
        assert!(futures::poll!(&mut discovery).is_pending());
        assert_eq!(clock.pauses(), [Duration::from_secs(1)]);
        assert_eq!(resolver.lookups(), 2);
        clock.advance(Duration::from_secs(4));
        assert!(futures::poll!(&mut discovery).is_pending());
        clock.advance(Duration::from_secs(1));
        let error = tokio::time::timeout(Duration::from_secs(5), discovery)
            .await
            .unwrap()
            .unwrap_err();
        let failure = error.downcast::<DiscoveryUnreachable>().unwrap();
        assert_eq!(
            (failure.class, failure.attempts, failure.elapsed),
            (ConnectFailure::Dns, 2, Duration::from_secs(6))
        );
        assert_eq!(resolver.lookups(), 2);
    }

    #[tokio::test]
    async fn discovery_does_not_start_a_retry_when_backoff_wakes_at_the_cutoff() {
        let origin = GatewayOrigin::parse("http://localhost").unwrap();
        let clock = ManualClock::new(false);
        let resolver = ScriptedResolver::new(usize::MAX);
        let transport = DiscoveryTransport::with_clock(resolver.client(), clock.clone());
        let mut discovery =
            std::pin::pin!(transport.discover(&origin, DiscoveryAttempts::WithinRecoveryWindow));
        tokio::select! {
            _ = clock.next_pause() => {},
            result = &mut discovery => panic!("discovery ended before the pause: {result:?}"),
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("retry did not pause"),
        }
        clock.advance(Duration::from_secs(6));
        let failure = discovery
            .await
            .unwrap_err()
            .downcast::<DiscoveryUnreachable>()
            .unwrap();
        assert_eq!((failure.attempts, resolver.lookups()), (1, 1));
    }

    fn connect_error(error: &reqwest::Error) -> Vec<&(dyn Error + 'static)> {
        assert!(error.is_connect() && !error.is_timeout(), "{error:?}");
        let mut chain = Vec::new();
        let mut source = error.source();
        while let Some(cause) = source {
            chain.push(cause);
            source = cause.source();
        }
        chain
    }

    #[tokio::test]
    async fn reqwest_connect_flags_include_dns_and_a_refused_socket() {
        let resolver = ScriptedResolver::new(1);
        let dns = send(&resolver.client(), "http://localhost")
            .await
            .unwrap_err();
        let chain = connect_error(&dns);
        assert!(
            chain
                .iter()
                .any(|cause| cause.to_string() == "scripted lookup failure"),
            "{chain:?}"
        );
        assert_eq!(classify(true, false, chain), Some(ConnectFailure::Dns));
        assert_eq!(resolver.lookups(), 1);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let client = gateway_client_builder().no_proxy().build().unwrap();
        let refused = send(&client, &format!("http://{addr}")).await.unwrap_err();
        let chain = connect_error(&refused);
        assert_eq!(
            classify(true, false, chain),
            Some(ConnectFailure::ConnectionRefused)
        );
    }

    async fn reply_to_connections(
        reply: &'static [u8],
        count: usize,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..count {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 8_192];
                assert!(socket.read(&mut request).await.unwrap() > 0);
                socket.write_all(reply).await.unwrap();
                socket.shutdown().await.unwrap();
            }
        });
        (addr, server)
    }

    #[tokio::test]
    async fn discovery_does_not_follow_redirects() {
        let (addr, server) = reply_to_connections(
            b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /redirected\r\nContent-Length: 0\r\n\r\n", 1,
        ).await;
        let origin = GatewayOrigin::parse(&format!("http://{addr}")).unwrap();
        let error = discover(&origin, DiscoveryAttempts::WithinRecoveryWindow)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("answered 307"), "{error}");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn reqwest_connect_flags_also_cover_tls_and_proxy_failures() {
        for (reply, proxy) in [
            (b"".as_slice(), false),
            (b"HTTP/1.1 400 Bad Request\r\n\r\n", false),
            (b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n", true),
            (b"HTTP/1.1 502 Bad Gateway\r\n\r\n", true),
        ] {
            let (addr, server) = reply_to_connections(reply, 2).await;
            let builder = gateway_client_builder();
            let (builder, url) = if proxy {
                (
                    builder.proxy(reqwest::Proxy::all(format!("http://{addr}")).unwrap()),
                    "https://gateway.example".into(),
                )
            } else {
                (builder.no_proxy(), format!("https://{addr}"))
            };
            let client = builder.build().unwrap();
            let err = send(&client, &url).await.unwrap_err();
            let chain = connect_error(&err);
            assert_eq!(classify(true, false, chain), None, "{err:?}");

            let origin = GatewayOrigin::parse(&url).unwrap();
            let clock = ManualClock::new(true);
            let error = DiscoveryTransport::with_clock(client, clock.clone())
                .discover(&origin, DiscoveryAttempts::WithinRecoveryWindow)
                .await
                .unwrap_err();
            assert!(clock.pauses().is_empty(), "{error}");
            assert!(!error.is::<DiscoveryUnreachable>(), "{error}");
            server.await.unwrap();
        }
    }
}
