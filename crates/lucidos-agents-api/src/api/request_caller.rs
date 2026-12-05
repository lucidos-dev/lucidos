//! Classify each inbound HTTP request into a coarse caller class for `[API]`
//! diagnostic request logs.
//!
//! INVARIANT: `CallerClass` is strictly for diagnostic logging. It is never
//! stored in request extensions and never consulted by authentication,
//! authorization, routing, or actor attribution.

use std::fmt;

use axum::http::{header, HeaderMap, Method};

use crate::core::subprocess_origin::{subprocess_origin, SubprocessOrigin};

use super::restore_generation::{browser_shaped, CALLER_KIND};

const HEADER_FORWARDED_PREFIX: &str = "x-forwarded-prefix";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallerClass {
    Gateway,
    AppClient,
    CodingAgentOrCli,
    Trigger,
    Other,
}

impl CallerClass {
    pub(crate) const fn as_str(self) -> &'static str {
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
pub(crate) struct ShareableMethod(&'static str);

impl ShareableMethod {
    pub(crate) fn from_method(method: &Method) -> Self {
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

pub(crate) fn classify_caller(headers: &HeaderMap, via_engine_socket: bool) -> CallerClass {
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
        || headers.contains_key(super::app_reach::APP_ID_HEADER)
        || headers
            .keys()
            .any(|name| name.as_str().starts_with("sec-fetch-"))
}

fn has_direct_client_headers(headers: &HeaderMap) -> bool {
    headers.contains_key(super::app_reach::APP_ID_HEADER) || browser_shaped(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::subprocess_origin::{
        event_hook_origin_env_vars, init_agent_origin_secret, mint_agent_origin_token,
        HEADER_AGENT_ORIGIN_TOKEN, HEADER_DEVICE_ID,
    };
    use axum::http::header::HeaderName;
    use uuid::Uuid;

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

    fn init_origin_secret() {
        init_agent_origin_secret("request-caller-test-secret".to_string());
    }

    #[test]
    fn direct_engine_socket_calls_classify_as_gateway() {
        assert_eq!(
            classify_caller(&HeaderMap::new(), true),
            CallerClass::Gateway
        );

        let restart_intent = headers_with(&[
            (HEADER_DEVICE_ID, "device-1"),
            (lucidos_gateway_stamp::HEADER_GATEWAY_STAMP, "v1.1.sig"),
        ]);
        assert_eq!(classify_caller(&restart_intent, true), CallerClass::Gateway);
    }

    #[test]
    fn gateway_synthetic_device_unread_classifies_as_gateway_not_app_client() {
        let headers = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "browser"),
            (HEADER_DEVICE_ID, "device-1"),
            (lucidos_gateway_stamp::HEADER_GATEWAY_STAMP, "v1.1.sig"),
        ]);
        assert_eq!(classify_caller(&headers, true), CallerClass::Gateway);
    }

    #[test]
    fn gateway_proxied_browser_and_app_iframe_classify_as_app_client() {
        let browser = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "browser"),
            ("user-agent", "Mozilla/5.0"),
        ]);
        assert_eq!(classify_caller(&browser, true), CallerClass::AppClient);

        let iframe = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "browser"),
            (super::super::app_reach::APP_ID_HEADER, "habit-tracker"),
        ]);
        assert_eq!(classify_caller(&iframe, true), CallerClass::AppClient);
    }

    #[test]
    fn gateway_proxied_local_process_distinguishes_cli_diagnostic_and_workspace_calls() {
        let cli = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "local-process"),
        ]);
        assert_eq!(classify_caller(&cli, true), CallerClass::CodingAgentOrCli);

        let diagnostic = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "local-process"),
            (lucidos_gateway_stamp::HEADER_DIAGNOSTIC_ORIGIN, "gateway"),
        ]);
        assert_eq!(classify_caller(&diagnostic, true), CallerClass::Gateway);

        let cross_workspace = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "local-process"),
            (lucidos_gateway_stamp::HEADER_CALLER_WORKSPACE, "other-ws"),
        ]);
        assert_eq!(classify_caller(&cross_workspace, true), CallerClass::Other);
    }

    #[test]
    fn gateway_hook_socket_and_external_proxy_classify_as_other() {
        let webhook = headers_with(&[(
            lucidos_local_token::HEADER_HOOK_SOCKET_TOKEN,
            "hook-secret-token",
        )]);
        assert_eq!(classify_caller(&webhook, true), CallerClass::Other);

        let external = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "external"),
        ]);
        assert_eq!(classify_caller(&external, true), CallerClass::Other);
    }

    #[test]
    fn verified_subprocess_tokens_classify_agent_and_trigger_regardless_of_transport() {
        init_origin_secret();
        let thread_id = Uuid::new_v4();

        let agent_token = mint_agent_origin_token(Some(thread_id), 0, None).expect("agent token");
        let agent_headers = headers_with(&[(HEADER_AGENT_ORIGIN_TOKEN, &agent_token)]);
        assert_eq!(
            classify_caller(&agent_headers, false),
            CallerClass::CodingAgentOrCli
        );
        assert_eq!(
            classify_caller(&agent_headers, true),
            CallerClass::CodingAgentOrCli
        );

        let trigger_token = mint_agent_origin_token(Some(thread_id), 1, Some("daily-digest"))
            .expect("trigger token");
        let trigger_headers = headers_with(&[(HEADER_AGENT_ORIGIN_TOKEN, &trigger_token)]);
        assert_eq!(
            classify_caller(&trigger_headers, false),
            CallerClass::Trigger
        );
        assert_eq!(
            classify_caller(&trigger_headers, true),
            CallerClass::Trigger
        );

        let (_, hook_token) = event_hook_origin_env_vars(1, "on-deploy")
            .into_iter()
            .next()
            .expect("event hook token");
        let hook_headers = headers_with(&[(HEADER_AGENT_ORIGIN_TOKEN, &hook_token)]);
        assert_eq!(classify_caller(&hook_headers, false), CallerClass::Trigger);
    }

    #[test]
    fn direct_tcp_cannot_spoof_gateway_trigger_or_agent_cli() {
        init_origin_secret();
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

        let app = headers_with(&[(super::super::app_reach::APP_ID_HEADER, "notes")]);
        assert_eq!(classify_caller(&app, false), CallerClass::AppClient);

        assert_eq!(
            classify_caller(&HeaderMap::new(), false),
            CallerClass::Other
        );
    }

    #[test]
    fn shareable_method_maps_standard_methods_and_hides_custom_ones() {
        assert_eq!(
            ShareableMethod::from_method(&Method::GET).to_string(),
            "GET"
        );
        assert_eq!(
            ShareableMethod::from_method(&Method::POST).to_string(),
            "POST"
        );
        let custom = Method::from_bytes(b"SECRETVERB").unwrap();
        assert_eq!(ShareableMethod::from_method(&custom).to_string(), "OTHER");
    }
}
