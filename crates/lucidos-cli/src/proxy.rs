use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use crate::http::{client_with_timeout, format_request_error, ConnectRetry};
use crate::workspace::{BoxError, Workspace};

const CLIENT_WAIT_SECS: u64 = 660;

#[derive(Debug, Clone)]
pub(crate) struct ProxyArgs {
    pub(crate) target: ProxyTarget,
    pub(crate) method: String,
    pub(crate) headers: Vec<String>,
    pub(crate) body: BodySource,
    pub(crate) include: bool,
    pub(crate) fail: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum ProxyTarget {
    Named {
        name: String,
        path: String,
    },
    Url {
        url: String,
        oauth_provider: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum BodySource {
    None,
    Inline(String),
    Stdin,
}

pub(crate) fn run(ws: &Workspace, args: ProxyArgs) -> Result<u8, BoxError> {
    let body_bytes = read_body(&args.body)?;
    let url = match &args.target {
        ProxyTarget::Named { name, path } => build_request_url(&ws.base_url(), name, path)?,
        ProxyTarget::Url {
            url,
            oauth_provider,
        } => build_url_request_url(&ws.base_url(), url, oauth_provider.as_deref())?,
    };
    let method = parse_method(&args.method)?;
    let headers = parse_headers(&args.headers)?;

    let client = client_with_timeout(Duration::from_secs(CLIENT_WAIT_SECS))?;
    let method_str = method.as_str().to_string();
    let mut req = client.request(method, &url);
    for (name, value) in &headers {
        req = req.header(name, value);
    }
    if let Some(body) = body_bytes {
        req = req.body(body);
    }

    let start = Instant::now();
    let resp = req
        .send_with_connect_retry()
        .map_err(|e| format_request_error(&method_str, &url, &e, start.elapsed()))?;
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let body = resp
        .bytes()
        .map_err(|e| format!("Failed to read response body: {}", e))?;

    let stdout = io::stdout();
    let mut out = stdout.lock();

    if args.include {
        writeln!(
            out,
            "HTTP/1.1 {} {}",
            status.as_u16(),
            status.canonical_reason().unwrap_or("")
        )?;
        for (name, value) in &resp_headers {
            if let Ok(v) = value.to_str() {
                writeln!(out, "{}: {}", name, v)?;
            }
        }
        writeln!(out)?;
    }

    if args.fail && (status.is_client_error() || status.is_server_error()) {
        let _ = writeln!(
            io::stderr(),
            "lucidos proxy: HTTP {} {}",
            status.as_u16(),
            status.canonical_reason().unwrap_or("")
        );
        return Ok(22);
    }

    out.write_all(&body)?;
    Ok(0)
}

fn read_body(source: &BodySource) -> Result<Option<Vec<u8>>, BoxError> {
    match source {
        BodySource::None => Ok(None),
        BodySource::Inline(s) => Ok(Some(s.as_bytes().to_vec())),
        BodySource::Stdin => {
            let mut buf = Vec::new();
            io::stdin()
                .read_to_end(&mut buf)
                .map_err(|e| format!("Failed to read stdin: {}", e))?;
            Ok(Some(buf))
        }
    }
}

pub(crate) fn build_request_url(
    base_url: &str,
    name: &str,
    path: &str,
) -> Result<String, BoxError> {
    validate_name(name)?;
    let normalized_path = if path.is_empty() {
        String::new()
    } else if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{}", path)
    };
    Ok(format!(
        "{}/api/v1/proxy/{}{}",
        base_url.trim_end_matches('/'),
        name,
        normalized_path
    ))
}

pub(crate) fn build_url_request_url(
    base_url: &str,
    target: &str,
    oauth_provider: Option<&str>,
) -> Result<String, BoxError> {
    let route = format!("{}/api/v1/proxy-url", base_url.trim_end_matches('/'));
    let params =
        std::iter::once(("url", target)).chain(oauth_provider.map(|name| ("oauth_provider", name)));
    let url = reqwest::Url::parse_with_params(&route, params)
        .map_err(|e| format!("Invalid engine URL {:?}: {}", route, e))?;
    Ok(url.to_string())
}

fn validate_name(name: &str) -> Result<(), BoxError> {
    if name.is_empty() {
        return Err("proxy name is empty".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "proxy name {:?} must contain only ASCII letters, digits, '-', or '_'",
            name
        )
        .into());
    }
    Ok(())
}

fn parse_method(s: &str) -> Result<reqwest::Method, BoxError> {
    reqwest::Method::from_bytes(s.to_uppercase().as_bytes())
        .map_err(|e| format!("Invalid HTTP method {:?}: {}", s, e).into())
}

pub(crate) fn parse_headers(raw: &[String]) -> Result<Vec<(String, String)>, BoxError> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let (name, value) = entry
            .split_once(':')
            .ok_or_else(|| format!("Invalid header {:?} (expected 'Name: value')", entry))?;
        let name = name.trim().to_string();
        let value = value.trim().to_string();
        if name.is_empty() {
            return Err(format!("Invalid header {:?} (empty name)", entry).into());
        }
        out.push((name, value));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_url_basic() {
        let url =
            build_request_url("https://localhost:8443", "sonos", "/living-room/play").unwrap();
        assert_eq!(
            url,
            "https://localhost:8443/api/v1/proxy/sonos/living-room/play"
        );
    }

    #[test]
    fn a_url_target_is_encoded_whole_into_one_parameter() {
        let url = build_url_request_url(
            "http://127.0.0.1:5000/",
            "https://api.github.com/search?q=a b&page=2",
            None,
        )
        .unwrap();
        assert_eq!(
            url,
            "http://127.0.0.1:5000/api/v1/proxy-url?url=https%3A%2F%2Fapi.github.com%2Fsearch%3Fq%3Da+b%26page%3D2"
        );
    }

    #[test]
    fn a_named_oauth_account_rides_as_its_own_parameter() {
        let url = build_url_request_url(
            "http://127.0.0.1:5000",
            "https://www.googleapis.com/youtube/v3/channels?mine=true",
            Some("gyoutube"),
        )
        .unwrap();
        assert_eq!(
            url,
            "http://127.0.0.1:5000/api/v1/proxy-url?url=https%3A%2F%2Fwww.googleapis.com%2Fyoutube%2Fv3%2Fchannels%3Fmine%3Dtrue&oauth_provider=gyoutube"
        );
    }

    #[test]
    fn build_url_adds_leading_slash() {
        let url = build_request_url("https://localhost:8443", "sonos", "play").unwrap();
        assert_eq!(url, "https://localhost:8443/api/v1/proxy/sonos/play");
    }

    #[test]
    fn build_url_handles_empty_path() {
        let url = build_request_url("https://localhost:8443", "sonos", "").unwrap();
        assert_eq!(url, "https://localhost:8443/api/v1/proxy/sonos");
    }

    #[test]
    fn build_url_strips_trailing_slash_from_base() {
        let url = build_request_url("https://localhost:8443/", "sonos", "/x").unwrap();
        assert_eq!(url, "https://localhost:8443/api/v1/proxy/sonos/x");
    }

    #[test]
    fn build_url_rejects_empty_name() {
        assert!(build_request_url("https://x", "", "/y").is_err());
    }

    #[test]
    fn build_url_rejects_slash_in_name() {
        assert!(build_request_url("https://x", "foo/bar", "/y").is_err());
    }

    #[test]
    fn build_url_rejects_whitespace_in_name() {
        assert!(build_request_url("https://x", "weird name", "/y").is_err());
    }

    #[test]
    fn build_url_accepts_dashes_and_underscores() {
        let url = build_request_url("https://x", "my-api_v2", "/y").unwrap();
        assert_eq!(url, "https://x/api/v1/proxy/my-api_v2/y");
    }

    #[test]
    fn parse_headers_splits_on_first_colon() {
        let h = parse_headers(&["Authorization: Bearer abc:def".to_string()]).unwrap();
        assert_eq!(
            h,
            vec![("Authorization".to_string(), "Bearer abc:def".to_string())]
        );
    }

    #[test]
    fn parse_headers_trims_whitespace() {
        let h = parse_headers(&["  X-Foo  :  bar  ".to_string()]).unwrap();
        assert_eq!(h, vec![("X-Foo".to_string(), "bar".to_string())]);
    }

    #[test]
    fn parse_headers_rejects_missing_colon() {
        assert!(parse_headers(&["nocolon".to_string()]).is_err());
    }

    #[test]
    fn parse_headers_rejects_empty_name() {
        assert!(parse_headers(&[": value".to_string()]).is_err());
    }

    #[test]
    fn parse_headers_accepts_empty_value() {
        let h = parse_headers(&["X-Empty:".to_string()]).unwrap();
        assert_eq!(h, vec![("X-Empty".to_string(), "".to_string())]);
    }
}
