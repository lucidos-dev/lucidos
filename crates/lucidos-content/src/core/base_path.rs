pub use lucidos_events::core::base_path::*;

use axum::http::HeaderMap;

pub fn forwarded_prefix(headers: &HeaderMap) -> String {
    let raw = headers
        .get("x-forwarded-prefix")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match raw {
        None => "/".to_string(),
        Some(p) => {
            let mut s = String::with_capacity(p.len() + 2);
            if !p.starts_with('/') {
                s.push('/');
            }
            s.push_str(p);
            if !s.ends_with('/') {
                s.push('/');
            }
            s
        }
    }
}

/// INVARIANT: Reports whether this request passed through the workspace gateway proxy
/// instead of hitting the engine port directly. It reads `X-Forwarded-Prefix`,
/// like [`forwarded_prefix`], but answers provenance rather than a value.
/// The `/` default suits base hrefs, not caller identity.
///
/// **This is a trust boundary enforced by the gateway.**
/// `lucidos-gateway` strips any client-supplied `x-forwarded-prefix` and injects
/// its own, so proxied requests always carry it and cannot forge it. A caller
/// with the header is behind the gateway (for example, a browser or app).
/// A caller without it reached this loopback engine port directly.
///
/// Engine-internal routes use this to reject browser pages. A peer-address
/// check fails here because the gateway proxies browser traffic over loopback.
/// Hostile pages and gateway control calls therefore both arrive from `127.0.0.1`.
pub fn arrived_through_gateway_proxy(headers: &HeaderMap) -> bool {
    headers.contains_key("x-forwarded-prefix")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers_with(prefix: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-prefix", HeaderValue::from_str(prefix).unwrap());
        h
    }

    #[test]
    fn forwarded_prefix_defaults_to_root() {
        assert_eq!(forwarded_prefix(&HeaderMap::new()), "/");
        assert_eq!(forwarded_prefix(&headers_with("")), "/");
    }

    #[test]
    fn forwarded_prefix_normalizes_slashes() {
        assert_eq!(forwarded_prefix(&headers_with("/dev/")), "/dev/");
        assert_eq!(forwarded_prefix(&headers_with("/dev")), "/dev/");
        assert_eq!(forwarded_prefix(&headers_with("dev")), "/dev/");
    }

    #[test]
    fn a_proxied_request_is_told_apart_from_a_direct_one() {
        assert!(arrived_through_gateway_proxy(&headers_with("/dev/")));
        assert!(!arrived_through_gateway_proxy(&HeaderMap::new()));
    }

    #[test]
    fn an_empty_forwarded_prefix_still_marks_the_request_as_proxied() {
        assert_eq!(forwarded_prefix(&headers_with("")), "/");
        assert!(arrived_through_gateway_proxy(&headers_with("")));
    }
}
