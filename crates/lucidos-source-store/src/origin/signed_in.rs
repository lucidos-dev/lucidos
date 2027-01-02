//! Asking the confirmed origin over HTTPS, inside this process. The secret goes
//! into the TLS request and nowhere else.

use std::time::Duration;

use base64::Engine as _;
use reqwest::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::StatusCode;

use super::address::HttpsAddress;
use crate::{AccessFinding, SourceStore, StoreError};

const CONNECT: Duration = Duration::from_secs(20);
const ANSWER: Duration = Duration::from_secs(30);
/// Some Git hosts answer only a client that names itself Git.
const AGENT: &str = "git/2.0 (lucidos)";
#[cfg(any(test, feature = "test-support"))]
pub(crate) const TEST_CA: &str = "test-ca.pem";

/// What `info/refs` said. Only the HTTP status decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    Open,
    AsksToSignIn,
    NoRepository,
    /// An outage, a redirect or a broken TLS connection tells nothing.
    Unclear,
}

pub(super) struct OriginClient {
    pub(super) http: reqwest::Client,
    pub(super) address: HttpsAddress,
}

impl OriginClient {
    pub(super) fn new(store: &SourceStore, address: HttpsAddress) -> Result<Self, StoreError> {
        // INVARIANT: No redirect, so no other address receives the secret. Bodies
        // pass as they came, whichever features other crates turn on.
        let builder = reqwest::Client::builder()
            .use_rustls_tls()
            .https_only(true)
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .no_gzip()
            .no_brotli()
            .no_zstd()
            .no_deflate()
            .connect_timeout(CONNECT);
        #[cfg(any(test, feature = "test-support"))]
        let builder = trust_test_ca(builder, store);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = store;
        let http = builder.build().map_err(|_| {
            StoreError::Unavailable("Lucidos could not set up an HTTPS client".into())
        })?;
        Ok(Self { http, address })
    }

    pub(super) async fn ask(&self, authorization: Option<&HeaderValue>) -> Answer {
        let url = format!(
            "{}/info/refs?service=git-upload-pack",
            self.address.as_str()
        );
        let mut request = self.http.get(url).header(USER_AGENT, AGENT).timeout(ANSWER);
        if let Some(value) = authorization {
            request = request.header(AUTHORIZATION, value);
        }
        let Ok(response) = request.send().await else {
            return Answer::Unclear;
        };
        match response.status() {
            StatusCode::OK if !is_web_page(&response) => Answer::Open,
            StatusCode::UNAUTHORIZED => Answer::AsksToSignIn,
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => Answer::NoRepository,
            _ => Answer::Unclear,
        }
    }

    /// The header that opens the repository, `Err(None)` when nothing was learned.
    pub(super) async fn sign_in(
        &self,
        forms: &[(String, String)],
    ) -> Result<HeaderValue, Option<AccessFinding>> {
        for value in forms.iter().filter_map(basic).take(2) {
            match self.ask(Some(&value)).await {
                Answer::Open => return Ok(value),
                Answer::AsksToSignIn => (),
                Answer::NoRepository => return Err(Some(AccessFinding::NoRepository)),
                Answer::Unclear => return Err(None),
            }
        }
        Err(Some(AccessFinding::Refused))
    }
}

/// A login page answers 200 too.
fn is_web_page(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .is_some_and(|kind| kind.trim_start().starts_with("text/html"))
}

fn basic((user, password): &(String, String)) -> Option<HeaderValue> {
    if user.contains(':') || user.chars().chain(password.chars()).any(char::is_control) {
        return None;
    }
    let pair = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
    let mut value = HeaderValue::from_str(&format!("Basic {pair}")).ok()?;
    value.set_sensitive(true);
    Some(value)
}

#[cfg(any(test, feature = "test-support"))]
fn trust_test_ca(builder: reqwest::ClientBuilder, store: &SourceStore) -> reqwest::ClientBuilder {
    match std::fs::read(store.root().join(TEST_CA)) {
        Ok(pem) => builder
            .no_proxy()
            .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap()),
        Err(_) => builder,
    }
}
