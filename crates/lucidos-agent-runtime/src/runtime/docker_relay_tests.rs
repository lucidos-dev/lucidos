use super::*;
use std::collections::HashSet;
use std::sync::atomic::AtomicUsize;

const PING: &str = "GET /_ping HTTP/1.1\r\nHost: docker\r\n\r\n";
const SOON: Duration = Duration::from_secs(10);

/// Whom the owner allows. A test that holds `asking` keeps each answer back.
#[derive(Default)]
struct Allowed {
    users: Mutex<HashSet<Option<Uuid>>>,
    asking: tokio::sync::Mutex<()>,
}

impl Allowed {
    fn set(&self, thread_id: Option<Uuid>, allowed: bool) {
        let mut all = self.users.lock().unwrap();
        if allowed {
            all.insert(thread_id);
        } else {
            all.remove(&thread_id);
        }
    }
}

#[async_trait::async_trait]
impl Gate for Allowed {
    async fn allows(&self, thread_id: Option<Uuid>) -> Result<bool, BoxError> {
        let _answering = self.asking.lock().await;
        Ok(self.users.lock().unwrap().contains(&thread_id))
    }
}

#[async_trait::async_trait]
impl FindDaemon for OwnerDaemon {
    async fn find(&self) -> Result<OwnerDaemon, BoxError> {
        Ok(self.clone())
    }
}

struct Fixture {
    relay: Arc<Relay>,
    allowed: Arc<Allowed>,
    seen: Arc<AtomicUsize>,
    _home: tempfile::TempDir,
}

/// Sends each byte back, and ends its own half after the client's.
async fn echo(stream: impl AsyncRead + AsyncWrite) {
    let (mut from, mut to) = tokio::io::split(stream);
    let _ = tokio::io::copy(&mut from, &mut to).await;
    let _ = to.shutdown().await;
}

fn with_daemon(daemon: impl FnOnce(&Path) -> OwnerDaemon) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join("relay");
    std::fs::create_dir(&folder).unwrap();
    let allowed = Arc::new(Allowed::default());
    Fixture {
        relay: Relay::new(
            folder,
            |path| UnixListener::bind(path),
            allowed.clone(),
            daemon(home.path()),
        ),
        allowed,
        seen: Arc::default(),
        _home: home,
    }
}

fn fixture() -> Fixture {
    let mut server = None;
    let fixture = with_daemon(|home| {
        let path = home.join("docker.sock");
        server = Some(UnixListener::bind(&path).unwrap());
        let address = Address::Socket(path);
        OwnerDaemon::Here(Daemon { address, tls: None })
    });
    let (server, seen) = (server.unwrap(), fixture.seen.clone());
    tokio::spawn(async move {
        while let Ok((client, _)) = server.accept().await {
            seen.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(echo(client));
        }
    });
    fixture
}

async fn dial(fixture: &Fixture, thread_id: Option<Uuid>) -> UnixStream {
    let socket = fixture.relay.socket_for(thread_id).unwrap();
    UnixStream::connect(socket).await.unwrap()
}

/// What comes back for `request` once both sides are done.
async fn exchange(fixture: &Fixture, thread_id: Option<Uuid>, request: &str) -> String {
    let mut client = dial(fixture, thread_id).await;
    client.write_all(request.as_bytes()).await.unwrap();
    client.shutdown().await.unwrap();
    let mut answer = String::new();
    let read = client.read_to_string(&mut answer);
    tokio::time::timeout(SOON, read).await.unwrap().unwrap();
    answer
}

#[tokio::test]
async fn without_the_permission_the_daemon_is_never_reached() {
    let fixture = fixture();
    let thread = exchange(&fixture, Some(Uuid::new_v4()), PING).await;
    assert!(thread.starts_with("HTTP/1.1 403 "), "{thread}");
    let body: serde_json::Value =
        serde_json::from_str(thread.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["message"], THREAD_REFUSAL);
    let workspace = exchange(&fixture, None, PING).await;
    assert!(workspace.contains(WORKSPACE_REFUSAL), "{workspace}");
    let head = exchange(&fixture, None, &PING.replace("GET", "HEAD")).await;
    assert!(head.starts_with("HTTP/1.1 403 ") && head.ends_with("\r\n\r\n"));
    assert_eq!(fixture.seen.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_client_that_is_still_sending_gets_the_refusal() {
    let fixture = fixture();
    let mut client = dial(&fixture, None).await;
    let upload = "POST /build HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n";
    client.write_all(upload.as_bytes()).await.unwrap();
    let mut answer = vec![0; 12];
    client.read_exact(&mut answer).await.unwrap();
    assert_eq!(answer, b"HTTP/1.1 403");
    client.write_all(&[7; 100_000]).await.unwrap();
}

#[tokio::test]
async fn a_permission_serves_its_own_thread_alone() {
    let fixture = fixture();
    let (mine, other) = (Some(Uuid::new_v4()), Some(Uuid::new_v4()));
    fixture.allowed.set(mine, true);
    assert_eq!(exchange(&fixture, mine, PING).await, PING);
    assert!(exchange(&fixture, other, PING).await.contains("403"));
    assert!(exchange(&fixture, None, PING).await.contains("403"));
    assert_eq!(fixture.seen.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_open_connection_closes_when_its_permission_ends() {
    let fixture = fixture();
    let (mine, other) = (Some(Uuid::new_v4()), Some(Uuid::new_v4()));
    let mut open = Vec::new();
    for thread_id in [mine, other] {
        fixture.allowed.set(thread_id, true);
        let mut client = dial(&fixture, thread_id).await;
        client.write_all(b"one").await.unwrap();
        client.read_exact(&mut [0; 3]).await.unwrap();
        open.push(client);
    }
    fixture.allowed.set(mine, false);
    fixture.relay.ends.send_replace(());
    let end = tokio::time::timeout(SOON, open[0].read(&mut [0; 1])).await;
    assert!(!matches!(end.expect("it closes"), Ok(1..)));
    open[1].write_all(b"two").await.unwrap();
    open[1].read_exact(&mut [0; 3]).await.unwrap();
}

#[tokio::test]
async fn no_byte_passes_while_a_permission_is_checked_again() {
    let fixture = fixture();
    fixture.allowed.set(None, true);
    let mut client = dial(&fixture, None).await;
    client.write_all(b"one").await.unwrap();
    client.read_exact(&mut [0; 3]).await.unwrap();
    let held = fixture.allowed.asking.lock().await;
    fixture.relay.ends.send_replace(());
    client.write_all(b"two").await.unwrap();
    let early = tokio::time::timeout(Duration::from_millis(300), client.read(&mut [0; 3])).await;
    assert!(early.is_err(), "{early:?}");
    drop(held);
    let echoed = tokio::time::timeout(SOON, client.read_exact(&mut [0; 3])).await;
    echoed.expect("a lasting permission goes on").unwrap();
}

#[tokio::test]
async fn an_end_during_the_connect_sends_the_daemon_nothing() {
    let fixture = fixture();
    let ends = fixture.relay.ends.subscribe();
    let (mut agent, client) = UnixStream::pair().unwrap();
    let (daemon, mut seen) = UnixStream::pair().unwrap();
    agent.write_all(PING.as_bytes()).await.unwrap();
    fixture.relay.ends.send_replace(());
    let relay = &fixture.relay;
    relay.pass(client, Box::new(daemon), ends, None).await;
    let mut sent = Vec::new();
    seen.read_to_end(&mut sent).await.unwrap();
    assert!(sent.is_empty());
}

#[tokio::test]
async fn the_least_recently_used_socket_closes_and_a_new_turn_opens_it_again() {
    let fixture = fixture();
    let first = Uuid::new_v4();
    fixture.allowed.set(Some(first), true);
    let path = fixture.relay.socket_for(Some(first)).unwrap();
    std::fs::remove_file(&path).unwrap();
    fixture.relay.socket_for(None).unwrap();
    for _ in 0..MOST_OPEN {
        fixture.relay.socket_for(Some(Uuid::new_v4())).unwrap();
    }
    let open = |relay: &Relay| {
        let sockets = relay.sockets();
        let open = sockets.of.values().filter(|one| one.accepting.is_some());
        open.count()
    };
    assert_eq!(open(&fixture.relay), MOST_OPEN + 1, "and the workspace's");
    assert!(fixture.relay.sockets().of[&Some(first)].accepting.is_none());

    fixture.relay.reopen(Uuid::new_v4());
    assert_eq!(fixture.relay.sockets().of.len(), MOST_OPEN + 2);
    fixture.relay.reopen(first);
    assert_eq!(open(&fixture.relay), MOST_OPEN + 1);
    let mut client = UnixStream::connect(&path).await.unwrap();
    client.write_all(b"one").await.unwrap();
    client.read_exact(&mut [0; 3]).await.unwrap();
}

#[tokio::test]
async fn an_always_permission_shows_until_it_ends() {
    let fixture = fixture();
    let (events, _) = broadcast::channel(8);
    let relay = fixture.relay.clone();
    tokio::spawn(relay.watch_always(events.subscribe()));
    let shows = |always: bool| {
        let relay = fixture.relay.clone();
        async move {
            let mut left = 200;
            while relay.always.load(Ordering::Relaxed) != always {
                assert!(left > 0, "it should show {always}");
                left -= 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    for always in [true, false] {
        fixture.allowed.set(None, always);
        events.send(emitted(threads_deleted())).unwrap();
        shows(always).await;
    }
}

fn emitted(typed: BusEvent) -> EmittedEvent {
    EmittedEvent {
        event_id: Uuid::new_v4(),
        seq: None,
        created: chrono::Utc::now(),
        typed,
        aggregate: None,
        depth: 0,
        emitting_trigger_id: None,
    }
}

fn threads_deleted() -> BusEvent {
    BusEvent::System(SystemEvent::ThreadsDeleted {
        thread_ids: vec![Uuid::new_v4()],
        event_count: 1,
        memory_count: 0,
        actor: None,
    })
}

#[tokio::test]
async fn a_daemon_that_does_not_answer_is_named() {
    let fixture = with_daemon(|home| {
        let address = Address::Socket(home.join("gone.sock"));
        OwnerDaemon::Here(Daemon { address, tls: None })
    });
    fixture.allowed.set(None, true);
    let answer = exchange(&fixture, None, PING).await;
    assert!(answer.starts_with("HTTP/1.1 502 "), "{answer}");
    assert!(answer.contains("gone.sock"), "{answer}");
}

/// A TLS daemon that asks for the owner's certificate, and the folder of keys.
async fn tls_daemon(folder: &Path) -> u16 {
    let mut authority = rcgen::CertificateParams::new(Vec::new()).unwrap();
    authority.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let authority_key = rcgen::KeyPair::generate().unwrap();
    let authority = authority.self_signed(&authority_key).unwrap();
    let signed = || {
        let key = rcgen::KeyPair::generate().unwrap();
        let names = vec!["localhost".to_string()];
        let params = rcgen::CertificateParams::new(names).unwrap();
        (
            params.signed_by(&key, &authority, &authority_key).unwrap(),
            key,
        )
    };
    let (own, own_key) = signed();
    for (name, text) in [
        ("ca.pem", authority.pem()),
        ("cert.pem", own.pem()),
        ("key.pem", own_key.serialize_pem()),
    ] {
        std::fs::write(folder.join(name), text).unwrap();
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.add(authority.der().clone()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let clients = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    );
    let (server, server_key) = signed();
    let key = rustls::pki_types::PrivateKeyDer::try_from(server_key.serialize_der()).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(clients.build().unwrap())
        .with_single_cert(vec![server.der().clone()], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            if let Ok(client) = acceptor.accept(client).await {
                tokio::spawn(echo(client));
            }
        }
    });
    port
}

#[tokio::test]
async fn the_relay_speaks_tls_with_the_owners_keys() {
    let keys = tempfile::tempdir().unwrap();
    let strangers = tempfile::tempdir().unwrap();
    let port = tls_daemon(keys.path()).await;
    tls_daemon(strangers.path()).await;
    std::fs::copy(
        strangers.path().join("ca.pem"),
        keys.path().join("other-ca.pem"),
    )
    .unwrap();
    let answer = |verified: bool| {
        let folder = keys.path().to_path_buf();
        async move {
            let fixture = with_daemon(|_| {
                let host = "localhost".to_string();
                OwnerDaemon::Here(Daemon {
                    address: Address::Tcp { host, port },
                    tls: Some(Tls { folder, verified }),
                })
            });
            fixture.allowed.set(None, true);
            exchange(&fixture, None, PING).await
        }
    };
    assert_eq!(answer(true).await, PING);
    std::fs::rename(keys.path().join("other-ca.pem"), keys.path().join("ca.pem")).unwrap();
    let refused = answer(true).await;
    assert!(refused.starts_with("HTTP/1.1 502 "), "{refused}");
    assert_eq!(answer(false).await, PING);
}

#[test]
fn a_new_turn_a_revoke_and_a_deleted_thread_check_the_open_connections() {
    use crate::engine::thread_events::EventMeta;
    let thread_id = Uuid::new_v4();
    let of = |event| BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta::NONE,
    };
    let permission_id = Uuid::new_v4();
    let revoked = ThreadEvent::PermissionRevoked { permission_id };
    assert!(may_end_a_permission(&of(revoked)));
    assert!(may_end_a_permission(&threads_deleted()));
    let spent = ThreadEvent::PermissionSpent { permission_id };
    assert!(!may_end_a_permission(&of(spent)));
    assert!(THREAD_START_EVENTS_SQL.contains("'MessageReceived'"));
}
