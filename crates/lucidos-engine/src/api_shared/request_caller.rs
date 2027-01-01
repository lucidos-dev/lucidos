//! Classify each inbound HTTP request into a coarse caller class for `[API]`
//! diagnostic request logs.
//!
//! INVARIANT: `CallerClass` is strictly for diagnostic logging. It is never
//! stored in request extensions and never consulted by authentication,
//! authorization, routing, or actor attribution.

use std::fmt;

use axum::http::{header, HeaderMap, Method};

use crate::core::subprocess_origin::{subprocess_origin, SubprocessOrigin};

pub const CALLER_KIND: &str = "x-lucidos-caller-kind";

pub fn browser_shaped(headers: &HeaderMap) -> bool {
    headers.contains_key(crate::core::subprocess_origin::HEADER_DEVICE_ID)
        || headers.contains_key("origin")
        || headers
            .keys()
            .any(|name| name.as_str().starts_with("sec-fetch-"))
}

const HEADER_FORWARDED_PREFIX: &str = "x-forwarded-prefix";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerClass {
    Gateway,
    AppClient,
    CodingAgentOrCli,
    Trigger,
    Other,
}

impl CallerClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gateway => "gateway",
            Self::AppClient => "app-client",
            Self::CodingAgentOrCli => "agent-cli",
            Self::Trigger => "trigger",
            Self::Other => "other",
        }
    }
}

impl fmt::Display for CallerClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl lucidos_diagnostic_log::LogValue for CallerClass {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareableMethod(&'static str);

impl ShareableMethod {
    pub fn from_method(method: &Method) -> Self {
        Self(match *method {
            Method::GET => "GET",
            Method::POST => "POST",
            Method::PUT => "PUT",
            Method::PATCH => "PATCH",
            Method::DELETE => "DELETE",
            Method::HEAD => "HEAD",
            Method::OPTIONS => "OPTIONS",
            _ => "OTHER",
        })
    }
}

impl fmt::Display for ShareableMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl lucidos_diagnostic_log::LogValue for ShareableMethod {}

pub fn classify_caller(headers: &HeaderMap, via_engine_socket: bool) -> CallerClass {
    if let SubprocessOrigin::Subprocess {
        emitting_trigger_id,
        event_hook,
        ..
    } = subprocess_origin(headers)
    {
        if emitting_trigger_id.is_some() || event_hook.is_some() {
            return CallerClass::Trigger;
        }
        return CallerClass::CodingAgentOrCli;
    }

    if via_engine_socket {
        return classify_via_engine_socket(headers);
    }

    if super::local_auth::is_local_process(headers) {
        return CallerClass::CodingAgentOrCli;
    }

    if has_direct_client_headers(headers) {
        return CallerClass::AppClient;
    }

    CallerClass::Other
}

fn classify_via_engine_socket(headers: &HeaderMap) -> CallerClass {
    if headers.contains_key(lucidos_local_token::HEADER_HOOK_SOCKET_TOKEN) {
        return CallerClass::Other;
    }

    let proxied =
        headers.contains_key(HEADER_FORWARDED_PREFIX) || headers.contains_key(CALLER_KIND);
    if !proxied {
        return CallerClass::Gateway;
    }

    let kind = headers.get(CALLER_KIND).and_then(|v| v.to_str().ok());
    match kind {
        Some("browser") => {
            if has_proxied_client_headers(headers) {
                CallerClass::AppClient
            } else {
                // Gateway's synthetic `device_unread` request through `serve_workspace`
                // carries no browser headers (`user-agent`, `origin`, `referer`,
                // `x-lucidos-app-id`, or `sec-fetch-*`).
                CallerClass::Gateway
            }
        }
        Some("local-process") => {
            if headers.contains_key(lucidos_gateway_stamp::HEADER_DIAGNOSTIC_ORIGIN) {
                CallerClass::Gateway
            } else if headers.contains_key(lucidos_gateway_stamp::HEADER_CALLER_WORKSPACE) {
                CallerClass::Other
            } else {
                CallerClass::CodingAgentOrCli
            }
        }
        _ => CallerClass::Other,
    }
}

fn has_proxied_client_headers(headers: &HeaderMap) -> bool {
    headers.contains_key(header::USER_AGENT)
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::REFERER)
        || headers.contains_key(crate::app_reach_policy::APP_ID_HEADER)
        || headers
            .keys()
            .any(|name| name.as_str().starts_with("sec-fetch-"))
}

fn has_direct_client_headers(headers: &HeaderMap) -> bool {
    headers.contains_key(crate::app_reach_policy::APP_ID_HEADER) || browser_shaped(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::subprocess_origin::{init_agent_origin_secret, HEADER_AGENT_ORIGIN_TOKEN};
    use axum::http::header::HeaderName;

    fn headers_with(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        map
    }

    #[test]
    fn direct_tcp_cannot_spoof_gateway_trigger_or_agent_cli() {
        init_agent_origin_secret("request-caller-test-secret".to_string());
        let _ = super::super::local_auth::publish_test_local_token();

        let spoofed_gateway = headers_with(&[
            (CALLER_KIND, "local-process"),
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (lucidos_gateway_stamp::HEADER_DIAGNOSTIC_ORIGIN, "gateway"),
        ]);
        assert_eq!(classify_caller(&spoofed_gateway, false), CallerClass::Other);

        let forged_origin =
            headers_with(&[(HEADER_AGENT_ORIGIN_TOKEN, "-@1@-@fake-trigger.deadbeef")]);
        assert_eq!(classify_caller(&forged_origin, false), CallerClass::Other);

        let wrong_local_token =
            headers_with(&[(lucidos_local_token::HEADER_LOCAL_TOKEN, "not-the-token")]);
        assert_eq!(
            classify_caller(&wrong_local_token, false),
            CallerClass::Other
        );
    }

    #[test]
    fn direct_tcp_local_token_and_browser_headers_classify_correctly() {
        let token = super::super::local_auth::publish_test_local_token();
        let cli = headers_with(&[(lucidos_local_token::HEADER_LOCAL_TOKEN, token)]);
        assert_eq!(classify_caller(&cli, false), CallerClass::CodingAgentOrCli);

        let browser = headers_with(&[("sec-fetch-site", "same-origin")]);
        assert_eq!(classify_caller(&browser, false), CallerClass::AppClient);

        let app = headers_with(&[(crate::app_reach_policy::APP_ID_HEADER, "notes")]);
        assert_eq!(classify_caller(&app, false), CallerClass::AppClient);

        assert_eq!(
            classify_caller(&HeaderMap::new(), false),
            CallerClass::Other
        );
    }
}
