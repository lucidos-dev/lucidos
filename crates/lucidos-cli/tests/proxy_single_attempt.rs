//! `lucidos proxy --single-attempt` against a stub engine: one request at
//! most, on the new route only, and an exit code a publishing script can act on.

#[path = "support/connect.rs"]
mod connect;

use connect::{listen_anywhere, respond, serve_once, unused_address};
use std::io::ErrorKind;
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

fn command(address: std::net::SocketAddr) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lucidos"));
    command
        .env("LUCIDOS_API_BASE_URL", format!("http://{address}"))
        .env("LUCIDOS_CLI_CONNECT_WAIT_SECS", "5");
    command
}

fn publish(extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "proxy",
        "publish",
        "/v1/posts",
        "-X",
        "POST",
        "--single-attempt",
        "-d",
        "--b--",
        "-H",
        "Content-Type: multipart/form-data; boundary=b",
    ];
    args.extend_from_slice(extra);
    args.into_iter().map(String::from).collect()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Serves `response` to the first request, then proves no second connection
/// arrived. Returns the CLI's output and the one request it sent.
fn run_once(args: &[String], response: &'static [u8]) -> (Output, String) {
    let listener = listen_anywhere();
    let address = listener.local_addr().unwrap();
    let check = listener.try_clone().unwrap();
    let server = thread::spawn(move || serve_once(listener, response));
    let output = command(address).args(args).output().unwrap();
    let request = server.join().unwrap();
    assert_eq!(
        check.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock,
        "the CLI sent a second request"
    );
    (output, request)
}

fn assert_no_request(args: &[String]) -> Output {
    let listener = listen_anywhere();
    listener.set_nonblocking(true).unwrap();
    let output = command(listener.local_addr().unwrap())
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock,
        "the CLI reached the engine"
    );
    output
}

#[test]
fn an_engine_without_the_route_sends_nothing_upstream_and_exits_1() {
    let (output, request) = run_once(
        &publish(&[]),
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found",
    );
    assert!(
        request.starts_with("POST /api/v1/proxy-single-attempt/publish/v1/posts "),
        "{request}"
    );
    assert!(request.ends_with("--b--"), "{request}");
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("no single-attempt support"),
        "{}",
        stderr(&output)
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn a_url_target_takes_the_single_attempt_url_route() {
    let mut args = vec![
        "proxy",
        "--url",
        "https://api.example.com/v1/posts",
        "-X",
        "POST",
    ];
    args.extend(["--single-attempt", "-d", "x"]);
    let args: Vec<String> = args.into_iter().map(String::from).collect();
    let (output, request) = run_once(
        &args,
        b"HTTP/1.1 201 Created\r\nX-Lucidos-Single-Attempt: answered\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    );
    assert!(
        request.starts_with(
            "POST /api/v1/proxy-url-single-attempt?url=https%3A%2F%2Fapi.example.com%2Fv1%2Fposts "
        ),
        "{request}"
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(output.stdout, b"{}");
}

#[test]
fn a_dot_segment_path_never_reaches_the_engine() {
    for path in [
        "/../../proxy/publish/v1/posts",
        "/%2e%2e/%2e%2e/proxy/publish/v1/posts",
        "/.%2E/v1",
    ] {
        let mut args = publish(&[]);
        args[2] = path.to_string();
        let output = assert_no_request(&args);
        assert_eq!(output.status.code(), Some(1), "{path}: {}", stderr(&output));
        assert!(stderr(&output).contains("Nothing was sent"), "{path}");
    }
}

#[test]
fn only_post_is_sent_with_the_flag() {
    let mut args = publish(&[]);
    args[4] = "PUT".into();
    let output = assert_no_request(&args);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("only POST"), "{}", stderr(&output));
}

#[test]
fn an_invalid_header_name_never_reaches_the_engine() {
    let output = assert_no_request(&publish(&["-H", "Bad Name: value"]));
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("Nothing was sent"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_boot_refusal_is_not_retried_and_reads_as_not_sent() {
    let (output, _) = run_once(
        &publish(&[]),
        b"HTTP/1.1 503 Service Unavailable\r\nX-Lucidos-Engine-Booting: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("engine is starting"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_refused_connection_is_not_retried_and_reads_as_not_sent() {
    let output = command(unused_address())
        .args(publish(&[]))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("Nothing was sent"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_dropped_reply_or_a_headerless_gateway_error_reads_as_unknown() {
    for response in [
        &b""[..],
        &b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..],
        &b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nX-Lucidos-Single-Attempt: answered\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{}"[..],
    ] {
        let (output, _) = run_once(&publish(&[]), response);
        assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
        assert!(stderr(&output).contains("before repeating"), "{}", stderr(&output));
    }
}

#[test]
fn include_shows_the_marker_at_every_exit() {
    let cases: [(&[u8], i32, &str); 4] = [
        (
            b"HTTP/1.1 502 Bad Gateway\r\nX-Lucidos-Single-Attempt: not-sent\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            1,
            "x-lucidos-single-attempt: not-sent",
        ),
        (
            b"HTTP/1.1 504 Gateway Timeout\r\nX-Lucidos-Single-Attempt: unknown\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            3,
            "x-lucidos-single-attempt: unknown",
        ),
        (
            b"HTTP/1.1 307 Temporary Redirect\r\nX-Lucidos-Single-Attempt: answered\r\nLocation: /v1/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            22,
            "location: /v1/next",
        ),
        (
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            1,
            "HTTP/1.1 404 Not Found",
        ),
    ];
    for (response, code, expected) in cases {
        let (output, _) = run_once(&publish(&["--include", "--fail"]), response);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{stdout}{}",
            stderr(&output)
        );
        assert!(stdout.contains(expected), "{stdout}");
        if code == 22 {
            assert!(
                stdout.contains("x-lucidos-single-attempt: answered"),
                "{stdout}"
            );
        }
        if !response
            .windows(24)
            .any(|w| w.eq_ignore_ascii_case(b"x-lucidos-single-attempt"))
        {
            assert!(!stdout.contains("x-lucidos-single-attempt"), "{stdout}");
        }
    }
}

#[test]
fn an_answered_reply_on_a_closed_stdout_exits_unknown() {
    for include in [false, true] {
        let listener = listen_anywhere();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let (release, released) = mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let stream = accept(&listener);
            released.recv().unwrap();
            respond(
                stream,
                b"HTTP/1.1 200 OK\r\nX-Lucidos-Single-Attempt: answered\r\nContent-Length: 6\r\nConnection: close\r\n\r\nposted",
            )
        });
        let extra: &[&str] = if include { &["--include"] } else { &[] };
        let mut child = command(address)
            .args(publish(extra))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        release.send(()).unwrap();
        server.join().unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(3),
            "include = {include}: {}",
            stderr(&output)
        );
    }
}

fn accept(listener: &TcpListener) -> std::net::TcpStream {
    for _ in 0..500 {
        match listener.accept() {
            Ok((stream, _)) => return stream,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("accept: {error}"),
        }
    }
    panic!("CLI never connected");
}
