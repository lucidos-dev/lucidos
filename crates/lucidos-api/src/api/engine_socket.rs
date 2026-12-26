use std::path::PathBuf;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use axum::Router;
use hyper::body::Incoming;
use lucidos_engine_socket::CREDENTIAL_HEADER;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tower::ServiceExt as _;

pub async fn serve(
    listener: UnixListener,
    socket: PathBuf,
    app: Router,
    draining: watch::Receiver<bool>,
    drain_for: Duration,
) {
    serve_checked(
        listener,
        socket,
        app,
        draining,
        drain_for,
        lucidos_engine_socket::peer_is_owner,
    )
    .await;
}

async fn serve_checked(
    listener: UnixListener,
    socket: PathBuf,
    app: Router,
    mut draining: watch::Receiver<bool>,
    drain_for: Duration,
    is_owner: fn(&UnixStream) -> bool,
) {
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = drain_begins(&mut draining) => break,
        };
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(e) if is_connection_error(&e) => continue,
            Err(e) => {
                crate::log_legacy!("[API] engine socket accept failed: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        if !is_owner(&stream) {
            crate::log_legacy!("[API] engine socket refused a peer that is not this user");
            continue;
        }
        let credential = match lucidos_engine_socket::credential_for(&socket) {
            Ok(credential) => credential,
            Err(e) => {
                crate::log_legacy!("[API] engine socket refused a connection it cannot check: {e}");
                continue;
            }
        };
        connections.spawn(serve_connection(
            stream,
            credential,
            app.clone(),
            draining.clone(),
        ));
    }
    drop(listener);
    if let Err(e) = std::fs::remove_file(&socket) {
        if e.kind() != std::io::ErrorKind::NotFound {
            crate::log_legacy!(
                "[API] engine socket {} could not be removed on drain: {e}",
                socket.display()
            );
        }
    }
    let drained = tokio::time::timeout(drain_for, async {
        while connections.join_next().await.is_some() {}
    });
    if drained.await.is_err() {
        crate::log_legacy!(
            "[API] engine socket closed {} connection(s) still open after {}s",
            connections.len(),
            drain_for.as_secs()
        );
    }
}

async fn serve_connection(
    stream: UnixStream,
    credential: String,
    app: Router,
    mut draining: watch::Receiver<bool>,
) {
    let service = hyper::service::service_fn(move |req: Request<Incoming>| {
        let app = app.clone();
        let admitted = admit(req, &credential);
        async move {
            let Some(req) = admitted else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    UNCREDENTIALED,
                ));
            };
            match app.oneshot(req.map(Body::new)).await {
                Ok(response) => Ok(response),
                Err(never) => match never {},
            }
        }
    });
    let conn = hyper::server::conn::http1::Builder::new()
        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
        .with_upgrades();
    tokio::pin!(conn);
    let served = tokio::select! {
        served = conn.as_mut() => served,
        () = drain_begins(&mut draining) => {
            conn.as_mut().graceful_shutdown();
            conn.await
        }
    };
    if let Err(e) = served {
        if !e.is_incomplete_message() {
            crate::log_legacy!("[API] engine socket connection ended: {e}");
        }
    }
}

const UNCREDENTIALED: &str = "a request without the engine socket credential was refused";

/// Marker extension inserted by [`admit`] after the per-socket credential
/// verifies. Only the gateway connects over the engine Unix socket.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ViaEngineSocket;

/// INVARIANT: `req` with its credential removed, or `None` when it presents none. The
/// header never reaches the router, so no handler can log or forward it.
fn admit(mut req: Request<Incoming>, credential: &str) -> Option<Request<Incoming>> {
    let presented = req
        .headers()
        .get(CREDENTIAL_HEADER)
        .and_then(|v| v.to_str().ok());
    if !lucidos_engine_socket::presents_credential(presented, credential) {
        return None;
    }
    req.headers_mut().remove(CREDENTIAL_HEADER);
    req.extensions_mut().insert(ViaEngineSocket);
    Some(req)
}

async fn drain_begins(draining: &mut watch::Receiver<bool>) {
    if draining.wait_for(|d| *d).await.is_err() {
        crate::log_legacy!("[API] engine socket lost its drain signal; draining now");
    }
}

fn is_connection_error(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{ConnectionAborted, ConnectionRefused, ConnectionReset};
    matches!(
        e.kind(),
        ConnectionAborted | ConnectionRefused | ConnectionReset
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    fn scratch() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("les-engine-")
            .tempdir_in("/tmp")
            .expect("scratch dir")
    }

    fn health_router() -> Router {
        Router::new().fallback(|req: axum::extract::Request| async move {
            if req.headers().contains_key(CREDENTIAL_HEADER) {
                "leaked"
            } else if req.extensions().get::<ViaEngineSocket>().is_none() {
                "missing-marker"
            } else {
                "ok"
            }
        })
    }

    fn health_request(credential: Option<&str>, keep_alive: bool) -> Vec<u8> {
        let mut head = String::from("GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1:5173\r\n");
        if let Some(credential) = credential {
            head.push_str(&format!("{CREDENTIAL_HEADER}: {credential}\r\n"));
        }
        if !keep_alive {
            head.push_str("Connection: close\r\n");
        }
        head.push_str("\r\n");
        head.into_bytes()
    }

    async fn get_health(socket: &std::path::Path) -> String {
        let mut stream = lucidos_engine_socket::connect(socket)
            .await
            .expect("this user's engine socket");
        let request = health_request(Some(stream.credential()), false);
        stream.write_all(&request).await.expect("write");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.expect("read");
        answer
    }

    async fn answer_to(socket: &std::path::Path, credential: Option<&str>) -> Vec<u8> {
        use std::io::ErrorKind::{BrokenPipe, ConnectionReset};
        let mut stream = lucidos_engine_socket::connect(socket)
            .await
            .expect("this user's engine socket");
        let mut answer = Vec::new();
        let exchange = async {
            stream.write_all(&health_request(credential, false)).await?;
            stream.read_to_end(&mut answer).await
        };
        match exchange.await {
            Ok(_) => {}
            Err(e) if matches!(e.kind(), BrokenPipe | ConnectionReset) => {}
            Err(e) => panic!("the refusal was not a close: {e}"),
        }
        answer
    }

    fn bound(dir: &tempfile::TempDir) -> (std::path::PathBuf, UnixListener) {
        let socket = dir.path().join("run").join("engine");
        let listener = lucidos_engine_socket::bind(&socket).expect("bind");
        (socket, listener)
    }

    fn assert_unanswered(answer: &[u8]) {
        assert!(
            answer.is_empty(),
            "a refused caller was answered: {}",
            String::from_utf8_lossy(answer)
        );
    }

    const DRAIN: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn the_socket_serves_the_engines_router() {
        let dir = scratch();
        let (socket, listener) = bound(&dir);
        let (_drain, draining) = watch::channel(false);
        tokio::spawn(serve(
            listener,
            socket.clone(),
            health_router(),
            draining,
            DRAIN,
        ));
        let answer = get_health(&socket).await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(
            answer.ends_with("ok"),
            "the router saw the credential: {answer}"
        );
    }

    #[tokio::test]
    async fn a_peer_that_is_not_this_user_gets_nothing() {
        let dir = scratch();
        let (socket, listener) = bound(&dir);
        let (_drain, draining) = watch::channel(false);
        tokio::spawn(serve_checked(
            listener,
            socket.clone(),
            health_router(),
            draining,
            DRAIN,
            |_| false,
        ));
        let credential = lucidos_engine_socket::credential_for(&socket).expect("credential");
        assert_unanswered(&answer_to(&socket, Some(&credential)).await);
    }

    #[tokio::test]
    async fn a_request_without_the_credential_gets_nothing() {
        let dir = scratch();
        let (socket, listener) = bound(&dir);
        let (_drain, draining) = watch::channel(false);
        tokio::spawn(serve(
            listener,
            socket.clone(),
            health_router(),
            draining,
            DRAIN,
        ));
        assert_unanswered(&answer_to(&socket, None).await);
        let wrong = "0".repeat(lucidos_local_token::TOKEN_BYTES * 2);
        assert_unanswered(&answer_to(&socket, Some(&wrong)).await);
        let answer = get_health(&socket).await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }

    #[tokio::test]
    async fn draining_closes_idle_connections_and_ends_the_server() {
        let dir = scratch();
        let (socket, listener) = bound(&dir);
        let (drain, draining) = watch::channel(false);
        let server = tokio::spawn(serve(
            listener,
            socket.clone(),
            health_router(),
            draining,
            DRAIN,
        ));
        let mut idle = lucidos_engine_socket::connect(&socket)
            .await
            .expect("an idle gateway connection");
        let request = health_request(Some(idle.credential()), true);
        idle.write_all(&request).await.expect("write");
        let mut answered = Vec::new();
        while !answered.ends_with(b"\r\n\r\nok") {
            let mut chunk = [0u8; 512];
            let n = idle.read(&mut chunk).await.expect("read");
            assert!(n > 0, "closed before answering");
            answered.extend_from_slice(&chunk[..n]);
        }
        drain.send_replace(true);
        tokio::time::timeout(DRAIN, server)
            .await
            .expect("the server returns once drained")
            .expect("the server task");
        let mut rest = Vec::new();
        idle.read_to_end(&mut rest)
            .await
            .expect("the idle connection closes");
        assert!(
            lucidos_engine_socket::connect(&socket).await.is_err(),
            "a drained socket accepts nothing"
        );
    }

    #[tokio::test]
    async fn draining_unlinks_the_socket_even_if_another_fd_survives() {
        use std::os::fd::AsFd as _;

        let dir = scratch();
        let (socket, listener) = bound(&dir);
        let inherited_fd = listener
            .as_fd()
            .try_clone_to_owned()
            .expect("dup listener fd");
        let (drain, draining) = watch::channel(false);
        let server = tokio::spawn(serve(
            listener,
            socket.clone(),
            health_router(),
            draining,
            DRAIN,
        ));
        drain.send_replace(true);
        tokio::time::timeout(DRAIN, server)
            .await
            .expect("the server returns once drained")
            .expect("the server task");
        assert!(
            lucidos_engine_socket::connect(&socket).await.is_err(),
            "a drained socket must be unreachable even while a forked child still holds the fd"
        );
        drop(inherited_fd);
    }

    #[tokio::test]
    async fn connection_close_request_ends_engine_socket_cleanly_without_error() {
        let dir = scratch();
        let (socket, listener) = bound(&dir);
        let client_socket = socket.clone();
        let accept = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let cred = lucidos_engine_socket::credential_for(&socket).expect("cred");
            let service = hyper::service::service_fn(move |req: Request<Incoming>| {
                let app = health_router();
                let admitted = admit(req, &cred);
                async move {
                    let req = admitted.expect("admitted");
                    match app.oneshot(req.map(Body::new)).await {
                        Ok(response) => Ok::<_, std::io::Error>(response),
                        Err(never) => match never {},
                    }
                }
            });
            hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .with_upgrades()
                .await
        });

        let resp = get_health(&client_socket).await;

        let served = accept.await.expect("server task");
        assert!(
            served.is_ok(),
            "Connection: close must end hyper serve_connection cleanly, got: {served:?}"
        );
        assert!(resp.starts_with("HTTP/1.1 200"));
    }
}
