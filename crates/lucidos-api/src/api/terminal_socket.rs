//! The thread terminal's socket: one attachment per open view (ADR 0356
//! section 2). Frames are in [`ClientFrame`] and [`ServerFrame`].
//!
//! INVARIANT: The socket never waits for the shell, and the shell never waits
//! for a socket. A client that falls behind the live stream is redrawn from
//! the ring.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use uuid::Uuid;

use super::error::ApiError;
use super::socket_ticket::{self, SocketTarget};
use super::AppState;
use crate::engine::terminal::{
    input::{InputBatch, InputRefusal, INPUT_FRAME_BYTES},
    lifecycle, Attachment, CatchUp, Exit, Output, Terminal,
};
use crate::engine::thread_events::TerminalExitCause;
use crate::runtime::pty::Size;

/// Output bytes gathered into one frame, at most.
const MAX_OUTPUT_FRAME: usize = 32 * 1024;
const HELLO_LIMIT: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(25);
const NO_LIVE_TICKET: &str =
    "A terminal socket needs a live ticket for this terminal. Mint one at \
     POST /api/v1/threads/:thread_id/terminal/:terminal_id/ticket and dial before it expires.";

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub(super) enum ClientFrame {
    /// First and once: the offset the client already holds, and its size.
    Hello {
        #[serde(default)]
        resume_from: Option<u64>,
        cols: u16,
        rows: u16,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    /// The client became the active view, so its size wins.
    Focus,
    /// The next binary frames, `bytes` in all, are one input.
    InputBatch {
        bytes: usize,
    },
    Ping,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub(super) enum ServerFrame {
    /// Output bytes that follow start at `offset`. `reset` clears the screen.
    Sync {
        terminal_id: Uuid,
        offset: u64,
        reset: bool,
    },
    Size {
        cols: u16,
        rows: u16,
    },
    Attachments {
        count: usize,
    },
    Pong,
    /// Input that was not queued, all of it. The view stays attached.
    InputRefused {
        reason: InputRefusal,
    },
    Exit {
        cause: TerminalExitCause,
        status: Option<i32>,
    },
}

impl ServerFrame {
    fn size(size: Size) -> ServerFrame {
        ServerFrame::Size {
            cols: size.cols,
            rows: size.rows,
        }
    }

    fn exit(exit: Exit) -> ServerFrame {
        ServerFrame::Exit {
            cause: exit.cause,
            status: exit.exit_code,
        }
    }
}

async fn socket(
    State(state): State<AppState>,
    Path((thread_id, terminal_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    uri: Uri,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let terminal = admit(&state, &headers, &uri, thread_id, terminal_id).await?;
    Ok(attach(upgrade, terminal))
}

fn attach(upgrade: WebSocketUpgrade, terminal: Arc<Terminal>) -> Response {
    upgrade
        // INVARIANT: Enforced on the socket, so an oversized frame is refused
        // as it arrives.
        .max_message_size(INPUT_FRAME_BYTES)
        .on_upgrade(move |socket| serve(socket, terminal))
}

/// Every check the handshake makes, in order, before any upgrade.
pub(super) async fn admit(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
    thread_id: Uuid,
    terminal_id: Uuid,
) -> Result<Arc<Terminal>, ApiError> {
    if !lifecycle::switch_is_on(&state.pool).await {
        return Err(super::terminal::disabled());
    }
    let generation = crate::core::snapshot::boundary::read(&state.pool)
        .await
        .map_err(ApiError::db)?
        .map(|boundary| boundary.restore_id);
    let target = SocketTarget::Terminal {
        thread_id,
        terminal_id,
    };
    let device_id = socket_ticket::ticket_in(uri)
        .and_then(|ticket| state.socket_tickets.redeem(&ticket, target, generation))
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, NO_LIVE_TICKET))?;
    if !socket_ticket::header_agrees(headers, &device_id) {
        crate::log!(
            "[Terminal] Refusing a socket: the ticket names another device than the header"
        );
        return Err(ApiError::new(StatusCode::FORBIDDEN, NO_LIVE_TICKET));
    }
    super::terminal::named_terminal(state, thread_id, terminal_id).await
}

async fn serve(mut socket: WebSocket, terminal: Arc<Terminal>) {
    let Some((resume_from, size)) = hello(&mut socket).await else {
        return;
    };
    let attachment = terminal.attach(resume_from);
    if let Err(e) = terminal.resize(size) {
        crate::log!(
            "[Terminal] Could not resize a terminal: {}",
            lucidos_diagnostic_log::private(e.to_string())
        );
    }
    if let Err(e) = relay(&mut socket, attachment, size).await {
        crate::log!(
            "[Terminal] A terminal socket ended: {}",
            lucidos_diagnostic_log::private(e.to_string())
        );
    }
}

async fn hello(socket: &mut WebSocket) -> Option<(Option<u64>, Size)> {
    let frame = tokio::time::timeout(HELLO_LIMIT, socket.recv())
        .await
        .ok()??;
    let Ok(Message::Text(text)) = frame else {
        return None;
    };
    match serde_json::from_str(&text) {
        Ok(ClientFrame::Hello {
            resume_from,
            cols,
            rows,
        }) => Some((resume_from, Size::clamped(cols, rows))),
        _ => None,
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn send_frame(socket: &mut WebSocket, frame: &ServerFrame) -> Result<(), BoxError> {
    socket
        .send(Message::Text(serde_json::to_string(frame)?))
        .await?;
    Ok(())
}

async fn send_catch_up(
    socket: &mut WebSocket,
    terminal_id: Uuid,
    catch_up: &CatchUp,
) -> Result<u64, BoxError> {
    let (offset, data, reset) = match catch_up {
        CatchUp::Bytes { offset, data } => (*offset, data, false),
        CatchUp::Reset { offset, data } => (*offset, data, true),
    };
    send_frame(
        socket,
        &ServerFrame::Sync {
            terminal_id,
            offset,
            reset,
        },
    )
    .await?;
    if !data.is_empty() {
        socket.send(Message::Binary(data.clone())).await?;
    }
    Ok(offset + data.len() as u64)
}

/// What the relay does with one item from the live stream.
enum Step {
    Bytes(Vec<u8>),
    Frame(ServerFrame),
    Redraw,
    Ended(Option<Exit>),
}

/// One attachment's read side. `pending` holds an item that arrived while
/// output was being gathered, so it goes out next, in order.
struct Stream {
    attachment: Attachment,
    pending: Option<Output>,
    expected: u64,
}

impl Stream {
    async fn next_step(&mut self) -> Step {
        let first = match self.pending.take() {
            Some(output) => output,
            None => match self.attachment.output.recv().await {
                Ok(output) => output,
                Err(RecvError::Lagged(_)) => return Step::Redraw,
                Err(RecvError::Closed) => return Step::Ended(None),
            },
        };
        let Output::Bytes { offset, data } = first else {
            return step_for(first);
        };
        if offset != self.expected {
            return Step::Redraw;
        }
        let mut bytes = data.to_vec();
        while bytes.len() < MAX_OUTPUT_FRAME {
            match self.attachment.output.try_recv() {
                Ok(Output::Bytes { data, .. }) => bytes.extend_from_slice(&data),
                Ok(other) => {
                    self.pending = Some(other);
                    break;
                }
                Err(TryRecvError::Lagged(_)) => return Step::Redraw,
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
        self.expected += bytes.len() as u64;
        Step::Bytes(bytes)
    }
}

fn step_for(output: Output) -> Step {
    match output {
        Output::Bytes { data, .. } => Step::Bytes(data.to_vec()),
        Output::Resized { size } => Step::Frame(ServerFrame::size(size)),
        Output::Attachments { count } => Step::Frame(ServerFrame::Attachments { count }),
        Output::Exited(exit) => Step::Ended(Some(exit)),
    }
}

async fn relay(
    socket: &mut WebSocket,
    attachment: Attachment,
    mut own_size: Size,
) -> Result<(), BoxError> {
    let terminal = attachment.terminal.clone();
    let expected = send_catch_up(socket, terminal.id, &attachment.catch_up).await?;
    send_frame(socket, &ServerFrame::size(terminal.size())).await?;
    send_frame(
        socket,
        &ServerFrame::Attachments {
            count: terminal.attachment_count(),
        },
    )
    .await?;
    if let Some(exit) = attachment.exited {
        return finish(socket, Some(exit)).await;
    }
    let mut stream = Stream {
        attachment,
        pending: None,
        expected,
    };
    let mut batch = InputBatch::default();
    let mut keepalive = tokio::time::interval_at(
        tokio::time::Instant::now() + KEEPALIVE_INTERVAL,
        KEEPALIVE_INTERVAL,
    );
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = keepalive.tick() => socket.send(Message::Ping(Vec::new())).await?,
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Binary(input))) => {
                        if let Some(whole) = batch.receive(input) {
                            report(socket, terminal.write_input(whole)).await?;
                        }
                    }
                    Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
                        Ok(ClientFrame::Ping) => send_frame(socket, &ServerFrame::Pong).await?,
                        Ok(ClientFrame::InputBatch { bytes }) => {
                            report(socket, batch.announce(bytes, terminal.interrupts())).await?
                        }
                        Ok(frame) => {
                            if let Some(size) = client_size(frame, own_size) {
                                own_size = size;
                                if let Err(e) = terminal.resize(size) {
                                    crate::log!(
                                        "[Terminal] Could not resize a terminal: {}",
                                        lucidos_diagnostic_log::private(e.to_string())
                                    );
                                }
                            }
                        }
                        Err(_) => {}
                    },
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => return Ok(()),
                    Some(Err(e)) => return Err(e.into()),
                }
            }
            step = stream.next_step() => match step {
                Step::Bytes(bytes) => socket.send(Message::Binary(bytes)).await?,
                Step::Frame(frame) => send_frame(socket, &frame).await?,
                Step::Redraw => {
                    stream.pending = None;
                    let catch_up = stream.attachment.redraw();
                    stream.expected = send_catch_up(socket, terminal.id, &catch_up).await?;
                    if let Some(exit) = stream.attachment.exited {
                        return finish(socket, Some(exit)).await;
                    }
                }
                Step::Ended(exit) => return finish(socket, exit).await,
            }
        }
    }
}

/// Tell the client about input that was not queued.
async fn report(socket: &mut WebSocket, queued: Result<(), InputRefusal>) -> Result<(), BoxError> {
    match queued {
        Ok(()) => Ok(()),
        Err(reason) => send_frame(socket, &ServerFrame::InputRefused { reason }).await,
    }
}

/// The size a frame asks for: a resize, or this view's own size on focus.
fn client_size(frame: ClientFrame, own_size: Size) -> Option<Size> {
    match frame {
        ClientFrame::Resize { cols, rows } => Some(Size::clamped(cols, rows)),
        ClientFrame::Focus => Some(own_size),
        ClientFrame::Hello { .. } | ClientFrame::InputBatch { .. } | ClientFrame::Ping => None,
    }
}

async fn finish(socket: &mut WebSocket, exit: Option<Exit>) -> Result<(), BoxError> {
    if let Some(exit) = exit {
        send_frame(socket, &ServerFrame::exit(exit)).await?;
    }
    socket.send(Message::Close(None)).await?;
    Ok(())
}

pub(super) fn router() -> Router<AppState> {
    Router::new().route(
        "/threads/:thread_id/terminal/:terminal_id/socket",
        get(socket),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_frames_parse_from_their_wire_shape() {
        assert_eq!(
            serde_json::from_str::<ClientFrame>(
                r#"{"type":"hello","resume_from":42,"cols":120,"rows":40}"#
            )
            .unwrap(),
            ClientFrame::Hello {
                resume_from: Some(42),
                cols: 120,
                rows: 40
            }
        );
        assert_eq!(
            serde_json::from_str::<ClientFrame>(r#"{"type":"hello","cols":80,"rows":24}"#).unwrap(),
            ClientFrame::Hello {
                resume_from: None,
                cols: 80,
                rows: 24
            }
        );
        assert_eq!(
            serde_json::from_str::<ClientFrame>(r#"{"type":"focus"}"#).unwrap(),
            ClientFrame::Focus
        );
        assert_eq!(
            serde_json::from_str::<ClientFrame>(r#"{"type":"input-batch","bytes":70000}"#).unwrap(),
            ClientFrame::InputBatch { bytes: 70000 }
        );
    }

    #[test]
    fn server_frames_serialize_to_their_wire_shape() {
        let exit = ServerFrame::exit(Exit {
            cause: TerminalExitCause::Disabled,
            exit_code: None,
        });
        assert_eq!(
            serde_json::to_value(exit).unwrap(),
            serde_json::json!({"type": "exit", "cause": "disabled", "status": null})
        );
        assert_eq!(
            serde_json::to_value(ServerFrame::Attachments { count: 2 }).unwrap(),
            serde_json::json!({"type": "attachments", "count": 2})
        );
        for (reason, wire) in [
            (InputRefusal::Busy, "busy"),
            (InputRefusal::TooLarge, "too-large"),
        ] {
            assert_eq!(
                serde_json::to_value(ServerFrame::InputRefused { reason }).unwrap(),
                serde_json::json!({"type": "input-refused", "reason": wire})
            );
        }
    }

    #[test]
    fn focus_reclaims_this_views_size_and_resize_clamps() {
        let own = Size { cols: 90, rows: 30 };
        assert_eq!(client_size(ClientFrame::Focus, own), Some(own));
        assert_eq!(
            client_size(
                ClientFrame::Resize {
                    cols: 0,
                    rows: 9999,
                },
                own,
            ),
            Some(Size::clamped(0, 9999))
        );
        assert_eq!(client_size(ClientFrame::Ping, own), None);
    }

    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WireMessage;

    use crate::engine::terminal::{OpenSpec, TerminalRegistry};

    const LIMIT: Duration = Duration::from_secs(20);

    type Wire = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    /// A shell with one client on a real socket.
    struct Attached {
        registry: TerminalRegistry,
        terminal: Arc<Terminal>,
        wire: Wire,
        output: String,
        folder: tempfile::TempDir,
    }

    impl Attached {
        async fn new() -> Attached {
            let folder = tempfile::tempdir().unwrap();
            let registry = TerminalRegistry::new();
            let spec = OpenSpec {
                thread_id: Uuid::new_v4(),
                program: crate::runtime::pty::login_shell(),
                cwd: folder.path().to_owned(),
                env: vec![
                    ("HOME".into(), folder.path().into()),
                    ("ZDOTDIR".into(), folder.path().into()),
                    ("TMPDIR".into(), folder.path().into()),
                    ("TMPPREFIX".into(), folder.path().join("zsh").into()),
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("TERM".into(), "dumb".into()),
                ],
                size: Size::DEFAULT,
                actor: None,
            };
            let terminal = registry
                .open(
                    &crate::test_support::MockEventEmitter::new(),
                    folder.path(),
                    spec,
                    || async { true },
                )
                .await
                .unwrap();
            let served = terminal.clone();
            let app = Router::new().route(
                "/",
                get(move |upgrade: WebSocketUpgrade| async move { attach(upgrade, served) }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}/", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let (wire, _) = tokio_tungstenite::connect_async(url).await.unwrap();
            let mut attached = Attached {
                registry,
                terminal,
                wire,
                output: String::new(),
                folder,
            };
            attached
                .text(r#"{"type":"hello","cols":80,"rows":24}"#)
                .await;
            attached
        }

        async fn text(&mut self, frame: &str) {
            self.wire
                .send(WireMessage::Text(frame.into()))
                .await
                .unwrap();
        }

        async fn input(&mut self, bytes: &[u8]) {
            self.wire
                .send(WireMessage::Binary(bytes.to_vec()))
                .await
                .unwrap();
        }

        /// Read until `done`, which sees each JSON frame and all output so far.
        async fn read_until(&mut self, done: impl Fn(&serde_json::Value, &str) -> bool) {
            tokio::time::timeout(LIMIT, async {
                loop {
                    let frame = match self.wire.next().await.expect("an open socket").unwrap() {
                        WireMessage::Text(text) => serde_json::from_str(&text).unwrap(),
                        WireMessage::Binary(bytes) => {
                            self.output.push_str(&String::from_utf8_lossy(&bytes));
                            serde_json::Value::Null
                        }
                        WireMessage::Close(_) => panic!("the socket closed"),
                        _ => continue,
                    };
                    if done(&frame, &self.output) {
                        return;
                    }
                }
            })
            .await
            .expect("the socket never said what the test waits for");
        }

        async fn start_deaf_program(&mut self) {
            self.input(b"echo go''ing; sleep 60\n").await;
            self.read_until(|_, output| output.contains("going")).await;
        }

        async fn finish(self) {
            self.registry.teardown(Duration::from_secs(5)).await;
        }
    }

    /// INVARIANT: A failed test must still end its shell.
    impl Drop for Attached {
        fn drop(&mut self) {
            if std::thread::panicking() {
                crate::runtime::pty::signal_group(self.terminal.pid(), libc::SIGKILL);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_full_terminal_never_holds_the_socket() {
        let mut client = Attached::new().await;
        client.start_deaf_program().await;
        for _ in 0..4 {
            client.input(&b"a\n".repeat(16 * 1024)).await;
        }
        client.text(r#"{"type":"ping"}"#).await;
        client.read_until(|frame, _| frame["type"] == "pong").await;
        client.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_announced_raw_paste_over_one_frame_arrives_whole() {
        let mut client = Attached::new().await;
        let target = client.folder.path().join("pasted");
        let line = "x".repeat(99);
        let body = format!("{line}\n").repeat(1000);
        let as_pasted = format!("{line}\r").repeat(1000);
        let paste = format!("cat > {} <<'END'\r{as_pasted}END\r", target.display());
        client
            .text(&format!(
                r#"{{"type":"input-batch","bytes":{}}}"#,
                paste.len()
            ))
            .await;
        for slice in paste.as_bytes().chunks(INPUT_FRAME_BYTES) {
            client.input(slice).await;
        }
        client.input(b"echo do''ne\n").await;
        client.read_until(|_, output| output.contains("done")).await;
        assert!(std::fs::read_to_string(&target).unwrap() == body);
        client.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refused_input_is_reported_and_the_view_stays_attached() {
        let mut client = Attached::new().await;
        client.start_deaf_program().await;
        for _ in 0..40 {
            client.input(&b"a\n".repeat(16 * 1024)).await;
        }
        client
            .read_until(|frame, _| {
                frame == &serde_json::json!({"type": "input-refused", "reason": "busy"})
            })
            .await;
        client.text(r#"{"type":"ping"}"#).await;
        client.read_until(|frame, _| frame["type"] == "pong").await;
        client.finish().await;
    }
}
