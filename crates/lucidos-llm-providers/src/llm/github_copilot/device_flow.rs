use std::time::Duration;

use serde::Deserialize;

use super::{DEFAULT_GITHUB_DOMAIN, GITHUB_CLIENT_ID};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const DEVICE_SCOPE: &str = "read:user";
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
const MAX_CODE_LIFETIME: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone)]
pub struct GitHubDeviceEndpoints {
    pub device_code_url: String,
    pub access_token_url: String,
    pub copilot_token_url: String,
    pub user_url: String,
}

impl GitHubDeviceEndpoints {
    pub fn for_domain(enterprise_domain: Option<&str>) -> Self {
        let domain = enterprise_domain.unwrap_or(DEFAULT_GITHUB_DOMAIN);
        Self {
            device_code_url: format!("https://{domain}/login/device/code"),
            access_token_url: format!("https://{domain}/login/oauth/access_token"),
            copilot_token_url: format!("https://api.{domain}/copilot_internal/v2/token"),
            user_url: format!("https://api.{domain}/user"),
        }
    }
}

#[derive(Clone)]
pub struct DeviceAuthorization {
    device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: Duration,
    pub interval: Duration,
}

impl DeviceAuthorization {
    pub fn device_code(&self) -> &str {
        &self.device_code
    }
}

impl std::fmt::Debug for DeviceAuthorization {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceAuthorization")
            .field("device_code", &"<redacted>")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    Pending,
    SlowDown { interval: Option<Duration> },
    Authorized { access_token: String },
    Expired,
    AccessDenied,
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: Option<u64>,
}

#[derive(Deserialize)]
struct AccessTokenResponse {
    access_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
    interval: Option<u64>,
}

#[derive(Deserialize)]
struct GitHubUserResponse {
    login: Option<String>,
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .use_rustls_tls()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

pub async fn start(endpoints: &GitHubDeviceEndpoints) -> Result<DeviceAuthorization, BoxError> {
    let resp = http_client()
        .post(&endpoints.device_code_url)
        .header("Accept", "application/json")
        .header("User-Agent", "Lucidos")
        .form(&[("client_id", GITHUB_CLIENT_ID), ("scope", DEVICE_SCOPE)])
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "GitHub refused to start device sign-in at {} ({status}): {body}",
            endpoints.device_code_url
        )
        .into());
    }
    let answer: DeviceCodeResponse = resp
        .json()
        .await
        .map_err(|e| format!("GitHub device sign-in response is malformed: {e}"))?;
    if !is_web_link(&answer.verification_uri) {
        return Err(format!(
            "GitHub returned a non-web verification link: {}",
            answer.verification_uri
        )
        .into());
    }
    Ok(DeviceAuthorization {
        device_code: answer.device_code,
        user_code: answer.user_code,
        verification_uri: answer.verification_uri,
        expires_in: Duration::from_secs(answer.expires_in).min(MAX_CODE_LIFETIME),
        interval: answer
            .interval
            .map_or(DEFAULT_INTERVAL, Duration::from_secs)
            .min(MAX_CODE_LIFETIME),
    })
}

pub async fn poll_once(
    endpoints: &GitHubDeviceEndpoints,
    device_code: &str,
) -> Result<PollOutcome, BoxError> {
    let resp = http_client()
        .post(&endpoints.access_token_url)
        .header("Accept", "application/json")
        .header("User-Agent", "Lucidos")
        .form(&[
            ("client_id", GITHUB_CLIENT_ID),
            ("device_code", device_code),
            ("grant_type", DEVICE_CODE_GRANT),
        ])
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("GitHub device token poll failed ({status}): {body}").into());
    }
    let answer: AccessTokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("GitHub device token response is malformed: {e}"))?;
    if let Some(token) = answer.access_token.filter(|t| !t.is_empty()) {
        return Ok(PollOutcome::Authorized {
            access_token: token,
        });
    }
    match answer.error.as_deref() {
        Some("authorization_pending") => Ok(PollOutcome::Pending),
        Some("slow_down") => Ok(PollOutcome::SlowDown {
            interval: answer.interval.map(Duration::from_secs),
        }),
        Some("expired_token") => Ok(PollOutcome::Expired),
        Some("access_denied") => Ok(PollOutcome::AccessDenied),
        Some(other) => {
            let desc = answer.error_description.unwrap_or_default();
            let detail = if desc.is_empty() {
                other.to_string()
            } else {
                format!("{other}: {desc}")
            };
            Err(format!("GitHub device sign-in failed: {detail}").into())
        }
        None => Err("GitHub device token response contained neither a token nor an error".into()),
    }
}

pub async fn fetch_github_login(
    endpoints: &GitHubDeviceEndpoints,
    oauth_token: &str,
) -> Option<String> {
    let resp = http_client()
        .get(&endpoints.user_url)
        .header("Authorization", format!("Bearer {oauth_token}"))
        .header("Accept", "application/json")
        .header("User-Agent", "Lucidos")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<GitHubUserResponse>()
        .await
        .ok()
        .and_then(|u| u.login)
        .filter(|s| !s.is_empty())
}

fn is_web_link(uri: &str) -> bool {
    reqwest::Url::parse(uri).is_ok_and(|u| matches!(u.scheme(), "https" | "http"))
}
