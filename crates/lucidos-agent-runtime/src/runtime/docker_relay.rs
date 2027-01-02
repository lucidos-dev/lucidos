//! The *Docker relay*: what a sandboxed process finds in place of the owner's
//! Docker daemon. It passes bytes on while a `use-docker` permission lasts.
//!
//! INVARIANT: Who asks is known by the socket alone. The sandbox opens to each
//! process the one socket of its own thread, or the workspace's.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use lucidos_agent_sandbox::docker::{daemon_at, Address, Daemon, OwnerDaemon, Tls};
use sqlx::PgPool;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::sync::{broadcast, watch};
use tokio::task::AbortHandle;
use uuid::Uuid;

use super::agent_sandbox::{set_workspace_docker, Sandbox};
use crate::engine::event_bus::{BusEvent, EmittedEvent, SystemEvent};
use crate::engine::thread_events::permission::{
    live_permission, Action, PermissionUser, DOCKER_BREADTH,
};
use crate::engine::thread_events::ThreadEvent;
use lucidos_events::engine::switch_recovery_sql::THREAD_START_EVENTS_SQL;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const THREAD_REFUSAL: &str = "Docker is blocked for agents. Ask the owner with: \
     lucidos ask-permission use-docker --reason \"<why>\"";
const WORKSPACE_REFUSAL: &str =
    "Docker is blocked for agents. Ask Lucidos in chat to allow it always.";

const WORKSPACE_SOCKET: &str = "workspace";
/// Hex digits of a thread id that name its socket, which keeps the path short.
const THREAD_DIGITS: usize = LONGEST_NAME.len();

/// How long a refused client may take to send its request and read the answer.
const REFUSAL_TIME: Duration = Duration::from_secs(10);
const LONGEST_HEAD: usize = 64 * 1024;

/// How many threads may have an open socket at once. Each costs a descriptor.
const MOST_OPEN: usize = if cfg!(test) { 4 } else { 256 };

static RELAY: OnceLock<Arc<Relay>> = OnceLock::new();

/// Binds a socket that only this user can reach.
pub type Bind = fn(&Path) -> io::Result<UnixListener>;

/// The longest name of a socket in the relay's folder.
pub const LONGEST_NAME: &str = "0000000000000000";

/// Opens the workspace's socket in `folder`, for work that belongs to no thread.
///
/// The caller holds the engine owner lock, so any socket left here is dead.
pub fn start(
    pool: PgPool,
    folder: PathBuf,
    bind: Bind,
    events: broadcast::Receiver<EmittedEvent>,
) -> io::Result<()> {
    let relay = Relay::new(folder, bind, Arc::new(Permissions(pool)), Saved);
    for dead in std::fs::read_dir(&relay.folder)?.flatten() {
        std::fs::remove_file(dead.path())?;
    }
    set_workspace_docker(&relay.socket_for(None)?);
    tokio::spawn(relay.clone().watch_always(events.resubscribe()));
    tokio::spawn(relay.clone().follow(events));
    RELAY.get_or_init(|| relay);
    Ok(())
}

/// `sandbox` for a process of `thread_id`, which asks for Docker as that thread.
pub fn for_thread(sandbox: Sandbox, thread_id: Uuid) -> Sandbox {
    let Some(relay) = RELAY.get().filter(|_| sandbox.takes_docker_relay()) else {
        return sandbox;
    };
    match relay.socket_for(Some(thread_id)) {
        Ok(socket) => sandbox.reaching_docker_through(&socket),
        Err(e) => {
            crate::log_legacy!("[DockerRelay] No socket for thread {thread_id}: {e}");
            sandbox
        }
    }
}

/// Whether the owner lets every agent use Docker, as far as the relay last
/// read. It never waits for the database.
pub fn is_always_allowed() -> bool {
    RELAY
        .get()
        .is_some_and(|relay| relay.always.load(Ordering::Relaxed))
}

/// Whether the owner lets `thread_id` use Docker. `None` asks for work that
/// belongs to no thread, which only an Always permission covers.
pub async fn is_allowed(pool: &PgPool, thread_id: Option<Uuid>) -> Result<bool, BoxError> {
    let user = PermissionUser {
        thread_id,
        trigger_id: None,
    };
    let live = live_permission(pool, &user, Action::UseDocker, Some(DOCKER_BREADTH));
    Ok(live.await?.is_some())
}

#[async_trait::async_trait]
trait Gate: Send + Sync {
    async fn allows(&self, thread_id: Option<Uuid>) -> Result<bool, BoxError>;
}

struct Permissions(PgPool);

#[async_trait::async_trait]
impl Gate for Permissions {
    async fn allows(&self, thread_id: Option<Uuid>) -> Result<bool, BoxError> {
        is_allowed(&self.0, thread_id).await
    }
}

#[async_trait::async_trait]
trait FindDaemon: Send + Sync {
    async fn find(&self) -> Result<OwnerDaemon, BoxError>;
}

/// The daemon that Lucidos saved. Agents can write the owner's own setup.
struct Saved;

#[async_trait::async_trait]
impl FindDaemon for Saved {
    async fn find(&self) -> Result<OwnerDaemon, BoxError> {
        let find = || {
            let saved = lucidos_installs::docker_setup::saved_or_first()?;
            let tls = saved.tls.map(|tls| Tls {
                folder: tls.folder,
                verified: tls.verified,
            });
            Ok::<_, io::Error>(daemon_at(&saved.host, tls))
        };
        Ok(tokio::task::spawn_blocking(find).await??)
    }
}

struct Relay {
    folder: PathBuf,
    bind: Bind,
    gate: Arc<dyn Gate>,
    owner: Box<dyn FindDaemon>,
    sockets: Mutex<Sockets>,
    /// Changes whenever a permission may have ended.
    ends: watch::Sender<()>,
    /// Whether an Always permission was in force at the last look.
    always: AtomicBool,
}

/// Every socket ever given out. A closed one keeps its entry, since a process
/// that knows its path may live on.
#[derive(Default)]
struct Sockets {
    of: HashMap<Option<Uuid>, Socket>,
    /// Counts the uses, so the least recently used socket is known.
    clock: u64,
}

struct Socket {
    path: PathBuf,
    /// The task that accepts connections. `None` while the socket is closed.
    accepting: Option<AbortHandle>,
    used: u64,
}

impl Sockets {
    /// Closes the least recently used sockets of threads beyond [`MOST_OPEN`].
    /// Connections that are already open stay so.
    fn close_unused(&mut self) {
        let is_open = |(thread_id, socket): &(&Option<Uuid>, &mut Socket)| {
            thread_id.is_some() && socket.accepting.is_some()
        };
        let mut open: Vec<_> = self.of.iter_mut().filter(is_open).collect();
        open.sort_by_key(|(_, socket)| socket.used);
        let excess = open.len().saturating_sub(MOST_OPEN);
        for (_, socket) in open.into_iter().take(excess) {
            if let Some(accepting) = socket.accepting.take() {
                accepting.abort();
            }
        }
    }
}

trait Bytes: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Bytes for T {}

impl Relay {
    fn new(
        folder: PathBuf,
        bind: Bind,
        gate: Arc<dyn Gate>,
        owner: impl FindDaemon + 'static,
    ) -> Arc<Relay> {
        Arc::new(Relay {
            folder,
            bind,
            gate,
            owner: Box::new(owner),
            sockets: Mutex::default(),
            ends: watch::Sender::new(()),
            always: AtomicBool::new(false),
        })
    }

    fn sockets(&self) -> MutexGuard<'_, Sockets> {
        self.sockets.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The socket of `thread_id`, open for new connections.
    fn socket_for(self: &Arc<Self>, thread_id: Option<Uuid>) -> io::Result<PathBuf> {
        let mut sockets = self.sockets();
        let known = sockets.of.get(&thread_id).map(|known| known.path.clone());
        let path = known.unwrap_or_else(|| {
            self.folder.join(match thread_id {
                Some(id) => id.simple().to_string()[..THREAD_DIGITS].to_string(),
                None => WORKSPACE_SOCKET.to_string(),
            })
        });
        // Two ids that share a name would share a permission.
        let is_taken =
            |(other, socket): (&Option<Uuid>, &Socket)| *other != thread_id && socket.path == path;
        if sockets.of.iter().any(is_taken) {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        sockets.clock += 1;
        let used = sockets.clock;
        if let Some(open) = sockets.of.get_mut(&thread_id) {
            open.used = used;
            if open.accepting.is_some() {
                return Ok(path);
            }
        }
        let listener = (self.bind)(&path)?;
        let accepting = tokio::spawn(self.clone().serve(listener, thread_id));
        let socket = Socket {
            path: path.clone(),
            accepting: Some(accepting.abort_handle()),
            used,
        };
        sockets.of.insert(thread_id, socket);
        sockets.close_unused();
        Ok(path)
    }

    /// Opens the socket of `thread_id` again, if it once had one.
    fn reopen(self: &Arc<Self>, thread_id: Uuid) {
        if !self.sockets().of.contains_key(&Some(thread_id)) {
            return;
        }
        if let Err(e) = self.socket_for(Some(thread_id)) {
            crate::log_legacy!("[DockerRelay] No socket for thread {thread_id}: {e}");
        }
    }

    async fn serve(self: Arc<Self>, listener: UnixListener, thread_id: Option<Uuid>) {
        loop {
            match listener.accept().await {
                Ok((client, _)) => {
                    tokio::spawn(self.clone().carry(client, thread_id));
                }
                Err(e) => {
                    crate::log_legacy!("[DockerRelay] Could not accept a connection: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    async fn carry(self: Arc<Self>, client: UnixStream, thread_id: Option<Uuid>) {
        // INVARIANT: Subscribed before the first check, so no end falls between.
        let ends = self.ends.subscribe();
        let refusal = match self.gate.allows(thread_id).await {
            Ok(true) => match self.reach_daemon().await {
                Ok(daemon) => return self.pass(client, daemon, ends, thread_id).await,
                Err(e) => (
                    "502 Bad Gateway",
                    match lucidos_installs::docker_setup::moved_advice() {
                        Some(moved) => moved,
                        None => format!("Lucidos could not reach Docker: {e}. Is it running?"),
                    },
                ),
            },
            Ok(false) => {
                let text = thread_id.map_or(WORKSPACE_REFUSAL, |_| THREAD_REFUSAL);
                ("403 Forbidden", text.to_string())
            }
            Err(e) => {
                crate::log_legacy!("[DockerRelay] Could not read the permission: {e}");
                let text = "Lucidos could not check whether agents may use Docker. Try again.";
                ("503 Service Unavailable", text.to_string())
            }
        };
        let _ = tokio::time::timeout(REFUSAL_TIME, refuse(client, refusal.0, &refusal.1)).await;
    }

    /// Passes bytes both ways until a side closes or the permission ends. An
    /// unreadable permission counts as ended.
    ///
    /// INVARIANT: No byte passes between a possible end and the check of it. So
    /// `ends` comes first, and nothing polls the copy while the check runs.
    async fn pass(
        &self,
        mut client: UnixStream,
        mut daemon: Box<dyn Bytes>,
        mut ends: watch::Receiver<()>,
        thread_id: Option<Uuid>,
    ) {
        let mut copy = std::pin::pin!(tokio::io::copy_bidirectional(&mut client, &mut daemon));
        loop {
            tokio::select! {
                biased;
                changed = ends.changed() => {
                    let lasts = matches!(self.gate.allows(thread_id).await, Ok(true));
                    if changed.is_err() || !lasts {
                        return;
                    }
                }
                _ = &mut copy => return,
            }
        }
    }

    async fn reach_daemon(&self) -> Result<Box<dyn Bytes>, BoxError> {
        match self.owner.find().await? {
            OwnerDaemon::Here(daemon) => connect(daemon).await,
            OwnerDaemon::Elsewhere => {
                Err("it now runs on another machine. Start this agent again to use it.".into())
            }
        }
    }

    async fn follow(self: Arc<Self>, mut events: broadcast::Receiver<EmittedEvent>) {
        loop {
            match events.recv().await {
                Ok(event) => {
                    if may_end_a_permission(&event.typed) {
                        self.ends.send_replace(());
                    }
                    if let Some(thread_id) = started_turn(&event.typed) {
                        self.reopen(thread_id);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    self.ends.send_replace(());
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    /// Keeps `always` current. After a failed look, each event brings another.
    async fn watch_always(self: Arc<Self>, mut events: broadcast::Receiver<EmittedEvent>) {
        let mut is_current = false;
        loop {
            if !is_current {
                match self.gate.allows(None).await {
                    Ok(always) => {
                        self.always.store(always, Ordering::Relaxed);
                        is_current = true;
                    }
                    Err(e) => {
                        crate::log_legacy!("[DockerRelay] Could not read the permission: {e}");
                    }
                }
            }
            match events.recv().await {
                Ok(event) if !changes_permissions(&event.typed) => {}
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => is_current = false,
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }
}

/// A change of the permissions themselves, or the start of a turn, which ends
/// what was allowed once.
fn may_end_a_permission(event: &BusEvent) -> bool {
    changes_permissions(event) || started_turn(event).is_some()
}

/// Deleting a thread ends each permission that was granted in it.
fn changes_permissions(event: &BusEvent) -> bool {
    match event {
        BusEvent::Thread { event, .. } => matches!(
            event,
            ThreadEvent::PermissionGranted { .. } | ThreadEvent::PermissionRevoked { .. }
        ),
        BusEvent::System(event) => matches!(event, SystemEvent::ThreadsDeleted { .. }),
    }
}

fn started_turn(event: &BusEvent) -> Option<Uuid> {
    let BusEvent::Thread {
        thread_id, event, ..
    } = event
    else {
        return None;
    };
    let kind = event.event_type();
    let mut starts = THREAD_START_EVENTS_SQL.split(',');
    let is_start = starts.any(|start| start.trim_matches('\'') == kind);
    is_start.then_some(*thread_id)
}

async fn connect(daemon: Daemon) -> Result<Box<dyn Bytes>, BoxError> {
    Ok(match daemon.address {
        Address::Socket(path) => {
            let named = |e| format!("{}: {e}", path.display());
            Box::new(UnixStream::connect(&path).await.map_err(named)?)
        }
        Address::Abstract(name) => Box::new(connect_abstract(&name)?),
        Address::Tcp { host, port } => {
            let named = |e| format!("{host} port {port}: {e}");
            let stream = TcpStream::connect((host.as_str(), port)).await;
            let stream = stream.map_err(named)?;
            match daemon.tls {
                Some(tls) => Box::new(docker_tls::connect(stream, host, tls).await?),
                None => Box::new(stream),
            }
        }
    })
}

#[cfg(target_os = "linux")]
fn connect_abstract(name: &[u8]) -> io::Result<UnixStream> {
    use std::os::linux::net::SocketAddrExt;
    let address = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
    let stream = std::os::unix::net::UnixStream::connect_addr(&address)?;
    stream.set_nonblocking(true)?;
    UnixStream::from_std(stream)
}

#[cfg(not(target_os = "linux"))]
fn connect_abstract(_name: &[u8]) -> io::Result<UnixStream> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Answers one HTTP request with `why`, in the shape that `docker` prints.
async fn refuse(mut client: UnixStream, status: &str, why: &str) -> io::Result<()> {
    let mut head = Vec::new();
    while !head.windows(4).any(|end| end == b"\r\n\r\n") && head.len() < LONGEST_HEAD {
        if client.read_buf(&mut head).await? == 0 {
            break;
        }
    }
    let body = serde_json::json!({ "message": why }).to_string();
    let mut answer = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    if !head.starts_with(b"HEAD ") {
        answer.push_str(&body);
    }
    client.write_all(answer.as_bytes()).await?;
    client.shutdown().await?;
    // A close with unread bytes would discard the answer.
    tokio::io::copy(&mut client, &mut tokio::io::sink()).await?;
    Ok(())
}

#[path = "docker_tls.rs"]
mod docker_tls;

#[cfg(test)]
#[path = "docker_relay_tests.rs"]
mod tests;
