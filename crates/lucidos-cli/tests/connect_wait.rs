#[path = "support/connect.rs"]
mod connect;

use connect::{listen_anywhere, respond, serve_once, unused_address};
use std::io::ErrorKind;
use std::net::TcpListener;
use std::process::{Command, Output};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

fn command(address: std::net::SocketAddr) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lucidos"));
    command
        .env("LUCIDOS_API_BASE_URL", format!("http://{address}"))
        .env_remove("LUCIDOS_CLI_CONNECT_WAIT_SECS");
    command
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn commands_survive_connection_refused_until_the_engine_returns() {
    for args in [
        vec!["model-prices"],
        vec![
            "events",
            "emit",
            "SnapshotCompleted",
            "--payload",
            "{}",
            "--summary",
            "snapshot ready",
        ],
    ]
    .into_iter()
    .chain(["PUT", "PATCH", "DELETE"].map(|method| {
        vec![
            "proxy",
            "snapshot",
            "-X",
            method,
            "-d",
            "update",
            "-H",
            "X-Retry-Test: preserved",
        ]
    })) {
        let address = unused_address();
        let mut command = command(address);
        command.args(&args);
        let child = thread::spawn(move || command.output().unwrap());
        thread::sleep(Duration::from_millis(600));
        let request = serve_once(
            TcpListener::bind(address).unwrap(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        let output = child.join().unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
        if args[0] == "events" {
            assert_eq!(output.stdout, b"{}\n");
            assert!(request.starts_with("POST /api/v1/events/emit "));
            assert!(request.contains("snapshot ready"));
        } else if args[0] == "proxy" {
            assert_eq!(output.stdout, b"{}");
            assert!(request.starts_with(&format!("{} /api/v1/proxy/snapshot ", args[3])));
            assert!(request.ends_with("update"));
            assert!(request
                .to_ascii_lowercase()
                .contains("x-retry-test: preserved"));
        } else {
            assert_eq!(output.stdout, b"{}\n");
            assert!(request.starts_with("GET /api/v1/model-prices "));
        }
    }
}

#[test]
fn exhausted_window_reports_the_elapsed_wait() {
    let start = Instant::now();
    let output = command(unused_address())
        .env("LUCIDOS_CLI_CONNECT_WAIT_SECS", "1")
        .arg("model-prices")
        .output()
        .unwrap();
    let elapsed = start.elapsed();
    assert!(!output.status.success());
    assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    let error = stderr(&output);
    assert!(error.contains("could not connect after 1."), "{error}");
    assert!(error.contains("Is the engine running?"), "{error}");
}

#[test]
fn zero_disables_the_connect_wait() {
    let start = Instant::now();
    let output = command(unused_address())
        .env("LUCIDOS_CLI_CONNECT_WAIT_SECS", "0")
        .arg("model-prices")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(stderr(&output).contains("could not connect after 0."));
}

#[test]
fn git_refresh_does_not_wait_for_engine_recovery() {
    let repo = tempfile::tempdir().unwrap();
    for args in [
        vec!["init", "--initial-branch=retry-test"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    ] {
        let output = Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
    }
    let start = Instant::now();
    let output = command(unused_address())
        .current_dir(repo.path())
        .env("LUCIDOS_CLI_CONNECT_WAIT_SECS", "10")
        .env("LUCIDOS_THREAD_ID", "00000000-0000-4000-8000-000000000001")
        .arg("coding-agent-diff-hook")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("could not connect"));
    assert!(start.elapsed() < Duration::from_secs(5));
}

fn boot_response(body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 503 Service Unavailable\r\nX-Lucidos-Engine-Booting: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[test]
fn data_write_retries_a_boot_rejection_with_the_same_body() {
    let listener = listen_anywhere();
    let address = listener.local_addr().unwrap();
    let source = tempfile::NamedTempFile::new_in(".").unwrap();
    std::fs::write(source.path(), "snapshot contents").unwrap();
    let server = thread::spawn(move || {
        let refused = serve_once(
            listener.try_clone().unwrap(),
            &boot_response("The engine is starting."),
        );
        let accepted = serve_once(
            listener,
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        assert!(refused.starts_with("PUT /api/v1/data/artifacts/snapshot.json "));
        assert!(refused.ends_with("snapshot contents"));
        assert_eq!(refused, accepted);
    });
    let output = command(address)
        .args(["data", "write", "artifacts/snapshot.json", "--from"])
        .arg(source.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    server.join().unwrap();
}

#[test]
fn snapshot_list_waits_for_the_engine_router() {
    let listener = listen_anywhere();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let refused = serve_once(
            listener.try_clone().unwrap(),
            &boot_response("The engine is starting."),
        );
        let accepted = serve_once(
            listener,
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]",
        );
        assert!(accepted.starts_with("GET /api/v1/snapshots "));
        assert_eq!(refused, accepted);
    });
    let output = command(address)
        .args(["snapshot", "list"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    server.join().unwrap();
}

#[test]
fn exhausted_boot_wait_surfaces_the_first_rejection() {
    let listener = listen_anywhere();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let (finished, stop) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut attempts = 0;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    let body = if attempts == 0 {
                        "The engine is starting."
                    } else {
                        "Still starting."
                    };
                    respond(stream, &boot_response(body));
                    attempts += 1;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    if !matches!(
                        stop.recv_timeout(Duration::from_millis(10)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        return attempts;
                    }
                }
                Err(error) => panic!("accept: {error}"),
            }
        }
    });
    let start = Instant::now();
    let output = command(address)
        .env("LUCIDOS_CLI_CONNECT_WAIT_SECS", "1")
        .arg("model-prices")
        .output()
        .unwrap();
    let elapsed = start.elapsed();
    finished.send(()).unwrap();
    let attempts = server.join().unwrap();
    assert!(
        attempts >= 2,
        "expected a boot retry, got {attempts} request(s)"
    );
    assert!(!output.status.success());
    assert!(
        (Duration::from_secs(1)..Duration::from_secs(5)).contains(&elapsed),
        "{elapsed:?}"
    );
    assert!(
        stderr(&output).contains("503 Service Unavailable: The engine is starting."),
        "{}",
        stderr(&output)
    );
}

#[test]
fn established_connections_and_http_errors_are_never_replayed() {
    for response in [
        &b"HTTP/1.1 503 Unavailable\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"[..],
        &b"HTTP/1.1 409 Conflict\r\nX-Lucidos-Engine-Booting: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..],
        &b"HTTP/1.1 500 Server Error\r\nX-Lucidos-Engine-Booting: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..],
        &b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{}"[..],
        &b""[..],
    ] {
        let listener = listen_anywhere();
        let address = listener.local_addr().unwrap();
        let check = listener.try_clone().unwrap();
        let server = thread::spawn(move || serve_once(listener, response));
        let output = command(address)
            .env("LUCIDOS_CLI_CONNECT_WAIT_SECS", "1")
            .args(["events", "emit", "SnapshotCompleted", "--payload", "{}", "--summary", "snapshot ready"])
            .output()
            .unwrap();
        server.join().unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert_eq!(check.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }
}
