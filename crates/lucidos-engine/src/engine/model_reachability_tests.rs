use super::*;

fn typed(code: &str, status: Option<u16>) -> Option<ProviderError> {
    Some(ProviderError {
        code: code.to_string(),
        detail: None,
        status,
    })
}

const REFUSED: &str =
    "API Error: Connection refused — a firewall or proxy may be blocking it (ECONNREFUSED)";
const SELF_SIGNED: &str =
    "API Error: Unable to connect to API: Self-signed certificate detected (DEPTH_ZERO_SELF_SIGNED_CERT).";
const RENEWAL_UNREACHABLE: &str = "Could not renew the Claude gateway sign-in: could not reach \
    https://gateway.example (DNS lookup failed; 3 tries over 3.0 s). If the gateway is on a \
    private network, check that you are connected to it, then try again.";
const RENEWAL_FAILED: &str = "Could not renew the Claude gateway sign-in: \
    https://gateway.example names no token endpoint. If the gateway is on a private network, \
    check that you are connected to it.";

fn assert_class(
    unreachable: bool,
    rows: impl IntoIterator<Item = (String, Option<ProviderError>)>,
) {
    for (error, provider_error) in rows {
        assert_eq!(
            model_is_unreachable(&error, provider_error.as_ref()),
            unreachable,
            "{error} / {provider_error:?}"
        );
    }
}

#[test]
fn the_http_status_decides_first() {
    for status in [408, 500, 502, 503, 504, 529] {
        assert_class(
            true,
            [
                ("anything".into(), typed("api_error", Some(status))),
                (format!("API Error: {status} msg"), None),
            ],
        );
    }
    for status in [400, 401, 403, 404, 413, 429, 501] {
        assert_class(
            false,
            [
                (REFUSED.into(), typed("connection_failed", Some(status))),
                (
                    "unexpected status".into(),
                    typed("http_connection_failed", Some(status)),
                ),
                (format!("API Error: {status} msg"), None),
            ],
        );
    }
}

#[test]
fn a_success_status_names_no_class() {
    assert_class(true, [("x".into(), typed("connection_failed", Some(200)))]);
    assert_class(false, [("x".into(), typed("other", Some(200)))]);
}

#[test]
fn a_connection_code_decides_over_unfamiliar_text() {
    assert_class(
        true,
        UNREACHABLE_CODES.map(|code| ("brand new wording".to_string(), typed(code, None))),
    );
}

#[test]
fn a_permanent_or_unknown_code_decides_over_transient_text() {
    assert_class(
        false,
        [
            "tls_untrusted_ca",
            "rate_limit",
            "model_not_found",
            "usage_limit_exceeded",
            "unauthorized",
            "context_window_exceeded",
            "brand_new_failure",
        ]
        .map(|code| (REFUSED.to_string(), typed(code, None))),
    );
}

#[test]
fn recorded_connection_texts_are_unreachable() {
    let texts = [
        REFUSED,
        "API Error: Can't reach the API server — check your internet or DNS (ENOTFOUND)",
        "API Error: Connection to the API was lost (ECONNRESET). This is usually temporary — try again.",
        "API Error: Connection dropped (ECONNRESET). Check the gateway set in ANTHROPIC_BASE_URL, then try again.",
        "API Error: Connection lost mid-response. The response above may be incomplete.",
        "API Error: Connection closed mid-response.",
        "API Error: Server error mid-response. The response above may be incomplete.",
        "API Error: Stream idle timeout - no chunks received",
        "Request timed out. If the API is slow to answer, or a proxy or gateway holds responses, set API_TIMEOUT_MS above 4000.",
        "stream disconnected before completion: Transport error: network error: error decoding response body",
        "stream disconnected before completion: stream closed before response.completed",
        "stream disconnected before completion: idle timeout waiting for SSE",
        "Couldn't load settings from Cloud gateway https://gateway.example. Check your network connection, or sign in again with /login.",
        RENEWAL_UNREACHABLE,
    ];
    for code in [None, typed("server_error", None), typed("other", None)] {
        assert_class(true, texts.map(|text| (text.to_string(), code.clone())));
    }
}

#[test]
fn a_failed_call_on_the_pi_model_route_is_unreachable() {
    for (status, words) in [(502, PI_ROUTE_UNREACHABLE), (504, PI_ROUTE_TIMED_OUT)] {
        let body = format!("{words} (Anthropic)");
        assert_class(
            true,
            [
                (format!("{status} {{\"error\":\"{body}\"}}"), None),
                (format!("{status}: {body}"), None),
                (body, None),
            ],
        );
    }
}

#[test]
fn every_other_text_is_not_unreachable() {
    let texts = [
        "",
        "error_max_turns",
        "The agent returned an empty response.",
        "No conversation found with session ID: x",
        "Failed to authenticate. API Error: 401 msg",
        "Invalid API key · Fix external API key",
        "API Error: Request rejected (429) · msg",
        "API Error: API returned an empty or malformed response (HTTP 200) — check for a proxy",
        SELF_SIGNED,
        "exceeded retry limit, last status: 429 Too Many Requests",
        "stream disconnected before completion: Rate limit reached for gpt-5",
        "the log shows an API Error: Connection refused further down",
        "502 tests failed",
        "Cloud gateway https://gateway.example no longer accepts this session. Start `claude` and sign in again with /login.",
        "Couldn't load settings from Cloud gateway https://gateway.example. None of the settings it served could be applied as written; ask your administrator to fix them.",
        "Couldn't load settings from Cloud gateway https://gateway.example. Could not verify the gateway's TLS certificate. Check your connection, and join your organization's network if the gateway needs it.",
    ];
    for code in [None, typed("server_error", None), typed("other", None)] {
        assert_class(false, texts.map(|text| (text.to_string(), code.clone())));
    }
}

#[test]
fn a_gateway_sign_in_failure_counts_only_when_the_gateway_was_unreachable() {
    let signed_out = concat!(
        "The Claude gateway sign-in has expired. Sign in to the Claude gateway again in ",
        crate::providers_settings!(),
        "."
    );
    let refused = concat!(
        "The Claude gateway refused to renew the sign-in (invalid_client). Sign in again in ",
        crate::providers_settings!(),
        "."
    );
    for status in [502, 503] {
        let framed = |text: &str| {
            [
                (format!("API Error: {status} {text}"), None),
                (
                    format!("API Error: {status} {text}"),
                    typed("server_error", Some(status)),
                ),
                (
                    format!("{status} Claude gateway sign-in is unavailable: {text}"),
                    None,
                ),
            ]
        };
        assert_class(true, framed(RENEWAL_UNREACHABLE));
        for text in [RENEWAL_FAILED, signed_out, refused] {
            assert_class(false, framed(text));
        }
    }
}
