use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use crate::http::{client_with_timeout, format_request_error, is_boot_rejection, ConnectRetry};
use crate::workspace::{BoxError, Workspace};

const CLIENT_WAIT_SECS: u64 = 660;

/// The engine's response header naming a single-attempt call's outcome.
const SINGLE_ATTEMPT_HEADER: &str = "x-lucidos-single-attempt";
const SINGLE_ATTEMPT_ROUTE: &str = "/api/v1/proxy-single-attempt";
const SINGLE_ATTEMPT_URL_ROUTE: &str = "/api/v1/proxy-url-single-attempt";

/// Exit codes under `--single-attempt`. Every pre-send failure returns an
/// error, which `main` maps to 1: nothing was sent.
const EXIT_ANSWERED: u8 = 0;
const EXIT_NOT_SENT: u8 = 1;
const EXIT_UNKNOWN: u8 = 3;
const EXIT_FAIL: u8 = 22;

#[derive(Debug, Clone)]
pub(crate) struct ProxyArgs {
    pub(crate) target: ProxyTarget,
    pub(crate) method: String,
    pub(crate) headers: Vec<String>,
    pub(crate) body: BodySource,
    pub(crate) include: bool,
    pub(crate) fail: bool,
    pub(crate) single_attempt: bool,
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
    if args.single_attempt {
        return run_single_attempt(ws, args);
    }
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
        write_head(&mut out, status, &resp_headers)?;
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

/// What the engine says became of a single-attempt request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Answered,
    NotSent(&'static str),
    Unknown,
}

/// INVARIANT: Only the engine's marker, a 404 from an engine without the
/// route, or a marked boot refusal reads as not sent. Any other reply, such as
/// a gateway 502, may follow a send.
fn classify(status: reqwest::StatusCode, headers: &reqwest::header::HeaderMap) -> Outcome {
    match headers.get(SINGLE_ATTEMPT_HEADER).map(|v| v.as_bytes()) {
        Some(b"answered") => Outcome::Answered,
        Some(b"not-sent") => Outcome::NotSent("the engine refused the request"),
        Some(_) => Outcome::Unknown,
        None if status == reqwest::StatusCode::NOT_FOUND => {
            Outcome::NotSent("the engine has no single-attempt support. Update Lucidos")
        }
        None if is_boot_rejection(status, headers) => Outcome::NotSent("the engine is starting"),
        None => Outcome::Unknown,
    }
}

/// INVARIANT: One request to the engine, with no connect or boot wait, so the
/// engine sees the call at most once.
fn run_single_attempt(ws: &Workspace, args: ProxyArgs) -> Result<u8, BoxError> {
    let method = parse_method(&args.method)?;
    if method != reqwest::Method::POST {
        return Err(
            format!("--single-attempt sends only POST, not {method}. Nothing was sent").into(),
        );
    }
    let url = single_attempt_url(&ws.base_url(), &args.target)?;
    let headers = parse_headers(&args.headers)?;
    let body_bytes = read_body(&args.body)?;

    let client = client_with_timeout(Duration::from_secs(CLIENT_WAIT_SECS))?;
    let mut req = client.request(method, url.as_str());
    for (name, value) in &headers {
        req = req.header(name, value);
    }
    if let Some(body) = body_bytes {
        req = req.body(body);
    }
    let (sender, request) = req.build_split();
    let request =
        request.map_err(|e| format!("could not build the request: {e}. Nothing was sent"))?;

    let start = Instant::now();
    let mut stderr = io::stderr();
    let resp = match sender.execute(request) {
        Ok(resp) => resp,
        Err(e) => {
            let message = format_request_error("POST", url.as_str(), &e, start.elapsed());
            if e.is_connect() {
                return Err(format!("{message} Nothing was sent").into());
            }
            let _ = writeln!(stderr, "lucidos proxy: {message}");
            let _ = writeln!(stderr, "{UNKNOWN_ADVICE}");
            return Ok(EXIT_UNKNOWN);
        }
    };
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let body = resp.bytes().map(|b| b.to_vec()).map_err(|e| e.to_string());
    Ok(report_single_attempt(
        &mut io::stdout().lock(),
        &mut stderr,
        Reply {
            status,
            headers: &resp_headers,
            body,
        },
        args.include,
        args.fail,
    ))
}

const UNKNOWN_ADVICE: &str = "lucidos proxy: the outcome is unknown. The request may have \
     reached the upstream, so check there before repeating it";

struct Reply<'a> {
    status: reqwest::StatusCode,
    headers: &'a reqwest::header::HeaderMap,
    body: Result<Vec<u8>, String>,
}

/// INVARIANT: `--include` prints the status and headers at every exit, so a
/// caller can read the engine's marker itself. A reply the upstream sent but
/// that cannot be written out exits 3, never 1.
fn report_single_attempt(
    out: &mut impl Write,
    err: &mut impl Write,
    reply: Reply<'_>,
    include: bool,
    fail: bool,
) -> u8 {
    let status = reply.status;
    let outcome = classify(status, reply.headers);
    let header_block = match include {
        true => write_head(out, status, reply.headers),
        false => Ok(()),
    };
    let status_line = format!(
        "HTTP {} {}",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    );
    match outcome {
        Outcome::NotSent(why) => {
            let detail = reply
                .body
                .map(|b| String::from_utf8_lossy(&b).trim().to_string())
                .unwrap_or_default();
            let _ = writeln!(err, "lucidos proxy: {status_line}: {detail}");
            let _ = writeln!(err, "lucidos proxy: {why}. Nothing was sent");
            EXIT_NOT_SENT
        }
        Outcome::Unknown => {
            let detail = reply
                .body
                .map(|b| String::from_utf8_lossy(&b).trim().to_string())
                .unwrap_or_default();
            let _ = writeln!(err, "lucidos proxy: {status_line}: {detail}");
            let _ = writeln!(err, "{UNKNOWN_ADVICE}");
            EXIT_UNKNOWN
        }
        Outcome::Answered => {
            let lost = |err: &mut dyn Write, what: String| {
                let _ = writeln!(
                    err,
                    "lucidos proxy: the upstream answered {status_line}, but {what}. \
                     It may have acted, so check there before repeating the request"
                );
                EXIT_UNKNOWN
            };
            if let Err(e) = header_block {
                return lost(err, format!("its headers could not be written out: {e}"));
            }
            if fail && !status.is_success() {
                let _ = writeln!(err, "lucidos proxy: {status_line}");
                return EXIT_FAIL;
            }
            let body = match reply.body {
                Ok(body) => body,
                Err(e) => return lost(err, format!("its body could not be read: {e}")),
            };
            match out.write_all(&body).and_then(|()| out.flush()) {
                Ok(()) => EXIT_ANSWERED,
                Err(e) => lost(err, format!("its body could not be written out: {e}")),
            }
        }
    }
}

fn write_head(
    out: &mut impl Write,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> io::Result<()> {
    writeln!(
        out,
        "HTTP/1.1 {} {}",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    )?;
    for (name, value) in headers {
        if let Ok(v) = value.to_str() {
            writeln!(out, "{}: {}", name, v)?;
        }
    }
    writeln!(out)?;
    out.flush()
}

/// INVARIANT: URL parsing folds `..` and `%2e%2e`, which could turn the
/// single-attempt route into the ordinary retrying one. Refuse unless the
/// parsed path is still under the chosen route and name.
fn single_attempt_url(base_url: &str, target: &ProxyTarget) -> Result<reqwest::Url, BoxError> {
    let base = base_url.trim_end_matches('/');
    let (raw, route) = match target {
        ProxyTarget::Named { name, path } => {
            validate_name(name)?;
            let route = format!("{SINGLE_ATTEMPT_ROUTE}/{name}");
            (format!("{base}{route}{}", leading_slash(path)), route)
        }
        ProxyTarget::Url {
            url,
            oauth_provider,
        } => {
            let params = std::iter::once(("url", url.as_str())).chain(
                oauth_provider
                    .as_deref()
                    .map(|name| ("oauth_provider", name)),
            );
            let route = format!("{base}{SINGLE_ATTEMPT_URL_ROUTE}");
            let url = reqwest::Url::parse_with_params(&route, params)
                .map_err(|e| format!("Invalid engine URL {:?}: {}", route, e))?;
            (url.to_string(), SINGLE_ATTEMPT_URL_ROUTE.to_string())
        }
    };
    let parsed = reqwest::Url::parse(&raw)
        .map_err(|e| format!("Invalid engine URL {:?}: {}. Nothing was sent", raw, e))?;
    let base_path = reqwest::Url::parse(base)
        .map_err(|e| format!("Invalid engine URL {:?}: {}", base, e))?
        .path()
        .trim_end_matches('/')
        .to_string();
    let expected = format!("{base_path}{route}");
    let path = parsed.path();
    let within = path == expected
        || path
            .strip_prefix(&expected)
            .is_some_and(|rest| rest.starts_with('/'));
    if !within {
        return Err(format!(
            "the path leaves the single-attempt route once '..' segments are resolved \
             ({path}). Nothing was sent"
        )
        .into());
    }
    Ok(parsed)
}

fn leading_slash(path: &str) -> String {
    if path.is_empty() || path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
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
    Ok(format!(
        "{}/api/v1/proxy/{}{}",
        base_url.trim_end_matches('/'),
        name,
        leading_slash(path)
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

    fn named(path: &str) -> ProxyTarget {
        ProxyTarget::Named {
            name: "publish".into(),
            path: path.into(),
        }
    }

    #[test]
    fn single_attempt_url_targets_the_new_routes() {
        let url = single_attempt_url("http://127.0.0.1:5000/", &named("v1/posts")).unwrap();
        assert_eq!(
            url.as_str(),
            "http://127.0.0.1:5000/api/v1/proxy-single-attempt/publish/v1/posts"
        );
        let root = single_attempt_url("http://127.0.0.1:5000", &named("")).unwrap();
        assert_eq!(root.path(), "/api/v1/proxy-single-attempt/publish");
        let target = ProxyTarget::Url {
            url: "https://api.example.com/v1/posts?a=b".into(),
            oauth_provider: Some("example".into()),
        };
        let url = single_attempt_url("http://127.0.0.1:5000", &target).unwrap();
        assert_eq!(
            url.as_str(),
            "http://127.0.0.1:5000/api/v1/proxy-url-single-attempt?url=https%3A%2F%2Fapi.example.com%2Fv1%2Fposts%3Fa%3Db&oauth_provider=example"
        );
    }

    #[test]
    fn single_attempt_url_refuses_a_path_that_leaves_the_route() {
        for path in [
            "/../../proxy/publish/v1/posts",
            "/%2e%2e/%2E%2E/proxy/publish",
            "/.%2e/x",
            "/..",
            "/%2e%2e",
        ] {
            let refused = single_attempt_url("http://127.0.0.1:5000", &named(path));
            let message = refused.expect_err(path).to_string();
            assert!(message.contains("Nothing was sent"), "{path}: {message}");
        }
        assert!(single_attempt_url("http://127.0.0.1:5000", &named("/v1/a..b")).is_ok());
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> reqwest::header::HeaderMap {
        let mut map = reqwest::header::HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, reqwest::header::HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn only_a_marker_a_404_or_a_boot_refusal_reads_as_not_sent() {
        use reqwest::StatusCode as S;
        let marked = |value| headers(&[(SINGLE_ATTEMPT_HEADER, value)]);
        assert_eq!(classify(S::OK, &marked("answered")), Outcome::Answered);
        assert!(matches!(
            classify(S::BAD_GATEWAY, &marked("not-sent")),
            Outcome::NotSent(_)
        ));
        assert_eq!(classify(S::OK, &marked("unknown")), Outcome::Unknown);
        assert_eq!(classify(S::OK, &marked("maybe")), Outcome::Unknown);
        assert!(matches!(
            classify(S::NOT_FOUND, &headers(&[])),
            Outcome::NotSent(_)
        ));
        assert!(matches!(
            classify(
                S::SERVICE_UNAVAILABLE,
                &headers(&[("x-lucidos-engine-booting", "1")])
            ),
            Outcome::NotSent(_)
        ));
        for status in [
            S::OK,
            S::BAD_GATEWAY,
            S::SERVICE_UNAVAILABLE,
            S::UNAUTHORIZED,
        ] {
            assert_eq!(
                classify(status, &headers(&[])),
                Outcome::Unknown,
                "{status}"
            );
        }
    }

    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }
    }

    #[test]
    fn an_answered_reply_that_cannot_be_written_out_exits_unknown() {
        let answered = headers(&[(SINGLE_ATTEMPT_HEADER, "answered")]);
        for include in [false, true] {
            let mut err = Vec::new();
            let reply = Reply {
                status: reqwest::StatusCode::OK,
                headers: &answered,
                body: Ok(b"posted".to_vec()),
            };
            let code = report_single_attempt(&mut Broken, &mut err, reply, include, false);
            assert_eq!(code, EXIT_UNKNOWN, "include = {include}");
            assert!(String::from_utf8_lossy(&err).contains("before repeating"));
        }
        let mut err = Vec::new();
        let lost_body = Reply {
            status: reqwest::StatusCode::OK,
            headers: &answered,
            body: Err("connection reset".into()),
        };
        let code = report_single_attempt(&mut Vec::new(), &mut err, lost_body, false, false);
        assert_eq!(code, EXIT_UNKNOWN);
    }

    #[test]
    fn include_prints_the_head_at_every_exit_and_never_invents_a_marker() {
        type Case = (
            u16,
            &'static [(&'static str, &'static str)],
            u8,
            Option<&'static str>,
        );
        let cases: [Case; 5] = [
            (
                502,
                &[(SINGLE_ATTEMPT_HEADER, "not-sent")],
                EXIT_NOT_SENT,
                Some("not-sent"),
            ),
            (
                504,
                &[(SINGLE_ATTEMPT_HEADER, "unknown")],
                EXIT_UNKNOWN,
                Some("unknown"),
            ),
            (
                307,
                &[
                    (SINGLE_ATTEMPT_HEADER, "answered"),
                    ("location", "/v1/next"),
                ],
                EXIT_FAIL,
                Some("answered"),
            ),
            (
                500,
                &[(SINGLE_ATTEMPT_HEADER, "answered")],
                EXIT_FAIL,
                Some("answered"),
            ),
            (404, &[], EXIT_NOT_SENT, None),
        ];
        for (status, pairs, expected, marker) in cases {
            let mut out = Vec::new();
            let reply = Reply {
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                headers: &headers(pairs),
                body: Ok(b"detail".to_vec()),
            };
            let code = report_single_attempt(&mut out, &mut Vec::new(), reply, true, true);
            assert_eq!(code, expected, "{status}");
            let printed = String::from_utf8(out).unwrap();
            assert!(
                printed.starts_with(&format!("HTTP/1.1 {status} ")),
                "{printed}"
            );
            match marker {
                Some(value) => assert!(
                    printed.contains(&format!("{SINGLE_ATTEMPT_HEADER}: {value}\n")),
                    "{printed}"
                ),
                None => assert!(!printed.contains(SINGLE_ATTEMPT_HEADER), "{printed}"),
            }
            if status == 307 {
                assert!(printed.contains("location: /v1/next\n"), "{printed}");
            }
        }
    }

    #[test]
    fn parse_headers_accepts_empty_value() {
        let h = parse_headers(&["X-Empty:".to_string()]).unwrap();
        assert_eq!(h, vec![("X-Empty".to_string(), "".to_string())]);
    }
}
