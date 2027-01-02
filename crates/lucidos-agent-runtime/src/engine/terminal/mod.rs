//! Thread terminals (ADRs 0356 and 0820).
//!
//! The registry owns each shell. A socket is an attachment that comes and
//! goes, and the shell outlives every attachment until it exits, times out or
//! is ended.
//!
//! INVARIANT: No byte of terminal input or output reaches an event, a row, a
//! file or the log. Output lives only in each terminal's in-memory ring.

pub mod environment;
pub mod input;
pub mod ring;
pub mod sidecar;
pub mod suggestion;

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::future::Future;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::FutureExt;
use tokio::sync::{broadcast, Mutex, Notify};
use uuid::Uuid;

use crate::engine::event_bus::{BusEvent, EventEmitter};
use crate::engine::thread_events::{EventMeta, MessageOrigin, TerminalExitCause, ThreadEvent};
use crate::runtime::pty::{self, Size, TerminalKey};
use input::{Input, InputQueue, InputRefusal, PtyPort};
use ring::Ring;

pub const WORKSPACE_CAP: usize = 8;
pub const DETACHED_AT_PROMPT_LIMIT: Duration = Duration::from_secs(30 * 60);
pub const DETACHED_LIMIT: Duration = Duration::from_secs(12 * 60 * 60);
const RING_BYTES: usize = 1 << 20;
const READ_CHUNK: usize = 16 * 1024;
const BROADCAST_CHUNKS: usize = 128;
const END_GRACE: Duration = crate::runtime::GROUP_TEARDOWN_GRACE;

/// What every attachment of one terminal receives, in order.
#[derive(Clone, Debug)]
pub enum Output {
    Bytes { offset: u64, data: Arc<[u8]> },
    Resized { size: Size },
    Attachments { count: usize },
    Exited(Exit),
}

/// How a shell ended, as every attachment hears it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    pub cause: TerminalExitCause,
    pub exit_code: Option<i32>,
}

/// How an attachment comes current when it joins.
#[derive(Debug, PartialEq, Eq)]
pub enum CatchUp {
    /// The bytes after the client's offset, from that offset.
    Bytes { offset: u64, data: Vec<u8> },
    /// The client's offset was outside the ring: redraw from scratch.
    Reset { offset: u64, data: Vec<u8> },
}

pub struct OpenSpec {
    pub thread_id: Uuid,
    /// The shell to start, which is the user's login shell outside tests.
    pub program: PathBuf,
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    pub size: Size,
    pub actor: Option<MessageOrigin>,
}

#[derive(Debug)]
pub enum OpenError {
    CapReached,
    Disabled,
    EngineStopping,
    Spawn(std::io::Error),
}

#[derive(Debug, PartialEq, Eq)]
pub enum TypeError {
    /// A program other than the shell holds the foreground, or input waits.
    Busy,
    Refused(suggestion::Refusal),
}

pub struct Terminal {
    pub id: Uuid,
    pub thread_id: Uuid,
    pid: u32,
    master: Arc<OwnedFd>,
    input: Arc<InputQueue<PtyPort>>,
    ring: std::sync::Mutex<Ring>,
    output: broadcast::Sender<Output>,
    attachments: AtomicUsize,
    size: std::sync::Mutex<Size>,
    detached_since: std::sync::Mutex<Option<Instant>>,
    bracketed_paste: AtomicBool,
    ending: std::sync::Mutex<Option<TerminalExitCause>>,
    exit: std::sync::Mutex<Option<Exit>>,
    opened: Instant,
}

/// One client socket's view of a terminal. Dropping it detaches.
pub struct Attachment {
    pub terminal: Arc<Terminal>,
    pub catch_up: CatchUp,
    pub output: broadcast::Receiver<Output>,
    /// Set when the shell had already ended as this attachment joined, so
    /// its exit never reaches `output`.
    pub exited: Option<Exit>,
}

impl Attachment {
    /// Rejoin the live stream after falling behind. The ring and a fresh
    /// place in the stream are read under one lock, as in `attach`.
    pub fn redraw(&mut self) -> CatchUp {
        let ring = self.terminal.ring.lock().unwrap();
        self.output = self.terminal.output.subscribe();
        self.exited = *self.terminal.exit.lock().unwrap();
        let (offset, data) = ring.snapshot();
        CatchUp::Reset { offset, data }
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let count = self.terminal.attachments.fetch_sub(1, Ordering::SeqCst) - 1;
        if count == 0 {
            *self.terminal.detached_since.lock().unwrap() = Some(Instant::now());
        }
        let _ = self.terminal.output.send(Output::Attachments { count });
    }
}

impl Terminal {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn attachment_count(&self) -> usize {
        self.attachments.load(Ordering::SeqCst)
    }

    /// Attach a client. `resume_from` is the offset it already holds.
    pub fn attach(self: &Arc<Self>, resume_from: Option<u64>) -> Attachment {
        // INVARIANT: Subscribe and read the ring under the ring lock. The
        // reader appends and broadcasts under the same lock, so no byte is
        // missed or doubled between the catch-up and the live stream.
        let ring = self.ring.lock().unwrap();
        let output = self.output.subscribe();
        let exited = *self.exit.lock().unwrap();
        let catch_up =
            match resume_from.and_then(|offset| ring.since(offset).map(|data| (offset, data))) {
                Some((offset, data)) => CatchUp::Bytes { offset, data },
                None => {
                    let (offset, data) = ring.snapshot();
                    CatchUp::Reset { offset, data }
                }
            };
        drop(ring);
        let count = self.attachments.fetch_add(1, Ordering::SeqCst) + 1;
        *self.detached_since.lock().unwrap() = None;
        let _ = self.output.send(Output::Attachments { count });
        Attachment {
            terminal: self.clone(),
            catch_up,
            output,
            exited,
        }
    }

    /// Queue input for the shell, all of it or none. Never waits for the shell.
    ///
    /// A key the terminal acts on itself never waits behind other input. When
    /// the terminal drops unread input for it, as for Ctrl-C, the queue drops
    /// its waiting input too.
    pub fn write(&self, bytes: &[u8]) -> Result<(), InputRefusal> {
        let &[key] = bytes else {
            return self.input.push(bytes);
        };
        match pty::terminal_key(&self.master, key) {
            Some(TerminalKey::DropsInput) => {
                self.input.interrupt(key);
                Ok(())
            }
            Some(TerminalKey::JumpsQueue) => self.input.send_ahead(key),
            None => self.input.push(bytes),
        }
    }

    /// Queue what one socket received. A paste a Ctrl-C came after is
    /// refused, whichever attachment sent the Ctrl-C.
    pub fn write_input(&self, input: Input) -> Result<(), InputRefusal> {
        match input {
            Input::Typed(bytes) => self.write(&bytes),
            Input::Pasted { bytes, interrupts } => {
                self.input.push_unless_interrupted(&bytes, interrupts)
            }
        }
    }

    /// How many Ctrl-Cs the terminal has taken as an interrupt.
    pub fn interrupts(&self) -> u64 {
        self.input.interrupts()
    }

    pub fn size(&self) -> Size {
        *self.size.lock().unwrap()
    }

    /// Resize to the most recently active client's view, and tell every
    /// attachment the new size.
    pub fn resize(&self, size: Size) -> std::io::Result<()> {
        let mut current = self.size.lock().unwrap();
        if *current == size {
            return Ok(());
        }
        pty::resize(&self.master, size)?;
        *current = size;
        let _ = self.output.send(Output::Resized { size });
        Ok(())
    }

    pub fn shell_in_foreground(&self) -> bool {
        pty::shell_in_foreground(&self.master, self.pid)
    }

    /// Wait, up to `limit`, until the shell has printed something. A fresh
    /// shell's first output is its prompt, and text typed before it would echo
    /// ahead of the prompt.
    pub async fn await_first_output(&self, limit: Duration) {
        let mut output = self.output.subscribe();
        if self.ring.lock().unwrap().end() > 0 {
            return;
        }
        let _ = tokio::time::timeout(limit, async {
            while let Ok(frame) = output.recv().await {
                if matches!(frame, Output::Bytes { .. } | Output::Exited(_)) {
                    return;
                }
            }
        })
        .await;
    }

    /// Type a terminal suggestion at the prompt, without Enter.
    pub fn type_suggestion(&self, command: &str) -> Result<(), TypeError> {
        suggestion::validate(command).map_err(TypeError::Refused)?;
        if !self.shell_in_foreground() {
            return Err(TypeError::Busy);
        }
        let bytes = suggestion::typed_bytes(command, self.bracketed_paste.load(Ordering::SeqCst));
        self.input
            .push_when_idle(&bytes)
            .map_err(|_| TypeError::Busy)
    }

    fn detached_for(&self) -> Option<Duration> {
        (self.attachment_count() == 0)
            .then(|| {
                self.detached_since
                    .lock()
                    .unwrap()
                    .map(|since| since.elapsed())
            })
            .flatten()
    }

    fn mark_ending(&self, cause: TerminalExitCause) -> bool {
        let mut ending = self.ending.lock().unwrap();
        if ending.is_some() {
            return false;
        }
        *ending = Some(cause);
        true
    }

    /// Hang up: SIGHUP the shell and the foreground job, as closing a
    /// terminal always has. The shell passes it on to its own jobs.
    fn hang_up(&self) {
        if let Some(group) = pty::foreground_group(&self.master) {
            pty::signal_group(group, libc::SIGHUP);
        }
        pty::signal_group(self.pid, libc::SIGHUP);
    }

    /// Under the ring lock, as `attach` reads it, so every attachment hears
    /// the exit exactly once.
    fn record_exit(&self, exit: Exit) {
        let _ring = self.ring.lock().unwrap();
        *self.exit.lock().unwrap() = Some(exit);
        let _ = self.output.send(Output::Exited(exit));
    }

    fn is_ending(&self) -> bool {
        self.ending.lock().unwrap().is_some()
    }

    fn has_exited(&self) -> bool {
        self.exit.lock().unwrap().is_some()
    }

    fn record_output(&self, data: &[u8], paste_tail: &mut Vec<u8>) {
        let mut ring = self.ring.lock().unwrap();
        let offset = ring.end();
        ring.push(data);
        if let Some(on) = sidecar::bracketed_paste_change(paste_tail, data) {
            self.bracketed_paste.store(on, Ordering::SeqCst);
        }
        let _ = self.output.send(Output::Bytes {
            offset,
            data: Arc::from(data),
        });
    }
}

enum Slot {
    Opening(Opening),
    Live(Arc<Terminal>),
}

impl Slot {
    fn shell(&self) -> Option<&Arc<Terminal>> {
        match self {
            Slot::Opening(opening) => opening.shell.as_ref(),
            Slot::Live(terminal) => Some(terminal),
        }
    }
}

/// A terminal that is not published yet.
#[derive(Default)]
struct Opening {
    settled: Arc<Notify>,
    /// Set as soon as the shell runs, so every end reaches it from then on.
    shell: Option<Arc<Terminal>>,
    /// An end requested before the shell ran.
    requested_end: Option<TerminalExitCause>,
}

#[derive(Default)]
struct Slots {
    by_thread: HashMap<Uuid, Slot>,
    /// Set by an engine stop: no shell starts from then on.
    closed: bool,
}

#[derive(Clone)]
pub struct TerminalRegistry {
    slots: Arc<Mutex<Slots>>,
    /// Sessions whose sweep waits out the end grace. Teardown sweeps them at
    /// once, since an engine stop cancels the wait.
    graced: Arc<std::sync::Mutex<HashSet<u32>>>,
}

/// Sweep a session on a blocking thread, since the sweep can block.
fn sweep_session(session: u32) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_blocking(move || pty::kill_session(session))
}

fn log_failed_sweep(swept: Result<(), tokio::task::JoinError>) {
    if let Err(e) = swept {
        crate::log!(
            "[Terminal] a session sweep failed: {}",
            lucidos_diagnostic_log::private(e.to_string())
        );
    }
}

impl Default for TerminalRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalRegistry {
    pub fn new() -> TerminalRegistry {
        TerminalRegistry {
            slots: Arc::default(),
            graced: Arc::default(),
        }
    }

    pub async fn get(&self, thread_id: Uuid) -> Option<Arc<Terminal>> {
        match self.slots.lock().await.by_thread.get(&thread_id) {
            Some(Slot::Live(terminal)) => Some(terminal.clone()),
            _ => None,
        }
    }

    pub async fn has_live(&self, thread_id: Uuid) -> bool {
        self.slots.lock().await.by_thread.contains_key(&thread_id)
    }

    /// Whether no terminal is live or opening.
    pub async fn is_empty(&self) -> bool {
        self.slots.lock().await.by_thread.is_empty()
    }

    /// Open the thread's terminal, or return the one it already has.
    ///
    /// The open runs as its own task, so a caller that goes away never stops
    /// it halfway. `switch_on` is re-read after the spawn, so a flip during
    /// the spawn ends the new shell instead of leaving it live.
    pub async fn open<F, Fut>(
        &self,
        bus: &(impl EventEmitter + Clone + 'static),
        workspace: &Path,
        spec: OpenSpec,
        switch_on: F,
    ) -> Result<Arc<Terminal>, OpenError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        loop {
            let mut slots = self.slots.lock().await;
            if slots.closed {
                return Err(OpenError::EngineStopping);
            }
            match slots.by_thread.get(&spec.thread_id) {
                Some(Slot::Live(terminal)) => return Ok(terminal.clone()),
                Some(Slot::Opening(opening)) => {
                    let settled = opening.settled.clone().notified_owned();
                    drop(slots);
                    settled.await;
                    continue;
                }
                None => {}
            }
            if slots.by_thread.len() >= WORKSPACE_CAP {
                return Err(OpenError::CapReached);
            }
            slots
                .by_thread
                .insert(spec.thread_id, Slot::Opening(Opening::default()));
            // INVARIANT: No await between the insert and this spawn. The task
            // is what settles the slot, whatever happens to the caller.
            let open = tokio::spawn(self.clone().run_open(
                bus.clone(),
                workspace.to_owned(),
                spec,
                switch_on,
            ));
            drop(slots);
            return open
                .await
                .unwrap_or_else(|e| Err(OpenError::Spawn(std::io::Error::other(e))));
        }
    }

    /// Start the shell, then settle its slot, even when the start panics.
    async fn run_open<F, Fut>(
        self,
        bus: impl EventEmitter + Clone + 'static,
        workspace: PathBuf,
        spec: OpenSpec,
        switch_on: F,
    ) -> Result<Arc<Terminal>, OpenError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        let thread_id = spec.thread_id;
        let start = self.start_shell(bus, workspace, spec, switch_on);
        let started = AssertUnwindSafe(start)
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(OpenError::Spawn(std::io::Error::other("the open panicked"))));
        let mut slots = self.slots.lock().await;
        let opening = match slots.by_thread.remove(&thread_id) {
            Some(Slot::Opening(opening)) => opening,
            _ => unreachable!("only its own open settles an opening slot"),
        };
        match &started {
            Ok(terminal) if !terminal.is_ending() && !terminal.has_exited() => {
                slots
                    .by_thread
                    .insert(thread_id, Slot::Live(terminal.clone()));
            }
            Ok(_) => {}
            Err(_) => {
                if let Some(shell) = &opening.shell {
                    self.end_terminal(shell, TerminalExitCause::Killed, true);
                }
            }
        }
        let closed = slots.closed;
        drop(slots);
        opening.settled.notify_waiters();
        if closed {
            return Err(OpenError::EngineStopping);
        }
        started
    }

    async fn start_shell<F, Fut>(
        &self,
        bus: impl EventEmitter + Clone + 'static,
        workspace: PathBuf,
        spec: OpenSpec,
        switch_on: F,
    ) -> Result<Arc<Terminal>, OpenError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        let id = Uuid::new_v4();
        let mut env = spec.env;
        env.push((environment::TERMINAL_ID_VAR.into(), id.to_string().into()));
        let shell = pty::spawn_shell(pty::ShellSpec {
            program: spec.program,
            cwd: spec.cwd,
            env,
            size: spec.size,
        })
        .map_err(OpenError::Spawn)?;
        let pid = shell.child.id();
        sidecar::write_sidecar(&workspace, id, spec.thread_id, pid);
        let master = Arc::new(shell.master);
        let (output, _) = broadcast::channel(BROADCAST_CHUNKS);
        let terminal = Arc::new(Terminal {
            id,
            thread_id: spec.thread_id,
            pid,
            input: InputQueue::new(PtyPort(master.clone())),
            master,
            ring: std::sync::Mutex::new(Ring::new(RING_BYTES)),
            output,
            attachments: AtomicUsize::new(0),
            size: std::sync::Mutex::new(spec.size),
            detached_since: std::sync::Mutex::new(Some(Instant::now())),
            bracketed_paste: AtomicBool::new(false),
            ending: std::sync::Mutex::new(None),
            exit: std::sync::Mutex::new(None),
            opened: Instant::now(),
        });
        self.watch_exit(bus.clone(), workspace, terminal.clone(), shell.child);
        self.adopt_opening_shell(&terminal).await;
        emit(
            &bus,
            spec.thread_id,
            ThreadEvent::TerminalOpened { terminal_id: id },
            spec.actor,
        )
        .await;
        start_reader(terminal.clone())
            .and_then(|()| terminal.input.start_writer())
            .map_err(OpenError::Spawn)?;
        if !switch_on().await {
            self.end_terminal(&terminal, TerminalExitCause::Disabled, true);
            return Err(OpenError::Disabled);
        }
        Ok(terminal)
    }

    /// Record the running shell in its slot, and carry out an end that was
    /// requested before it ran.
    async fn adopt_opening_shell(&self, terminal: &Arc<Terminal>) {
        let mut slots = self.slots.lock().await;
        let grace = !slots.closed;
        let Some(Slot::Opening(opening)) = slots.by_thread.get_mut(&terminal.thread_id) else {
            unreachable!("an opening slot stays until its own open settles it");
        };
        opening.shell = Some(terminal.clone());
        let sweep = opening
            .requested_end
            .and_then(|cause| self.end_terminal(terminal, cause, grace));
        drop(slots);
        if let Some(sweep) = sweep {
            log_failed_sweep(sweep.await);
        }
    }

    fn watch_exit(
        &self,
        bus: impl EventEmitter + 'static,
        workspace: PathBuf,
        terminal: Arc<Terminal>,
        mut child: std::process::Child,
    ) {
        let slots = self.slots.clone();
        tokio::spawn(async move {
            let status = tokio::task::spawn_blocking(move || child.wait()).await;
            let exit_code = match status {
                Ok(Ok(status)) => {
                    use std::os::unix::process::ExitStatusExt;
                    status
                        .code()
                        .or_else(|| status.signal().map(|signal| 128 + signal))
                }
                _ => None,
            };
            terminal.input.close();
            let cause = terminal
                .ending
                .lock()
                .unwrap()
                .unwrap_or(TerminalExitCause::Exited);
            {
                let mut slots = slots.lock().await;
                terminal.record_exit(Exit { cause, exit_code });
                if matches!(slots.by_thread.get(&terminal.thread_id), Some(Slot::Live(live)) if live.id == terminal.id)
                {
                    slots.by_thread.remove(&terminal.thread_id);
                }
            }
            sidecar::remove_sidecar(&workspace, terminal.id);
            emit(
                &bus,
                terminal.thread_id,
                ThreadEvent::TerminalExited {
                    terminal_id: terminal.id,
                    cause,
                    exit_code,
                    duration_secs: terminal.opened.elapsed().as_secs(),
                },
                None,
            )
            .await;
        });
    }

    /// End one terminal: hang up, wait the grace, then sweep its session.
    /// Without grace it returns the sweep's handle, `None` when it already ends.
    /// A shell that exits by itself never comes through here (ADR 0263).
    fn end_terminal(
        &self,
        terminal: &Arc<Terminal>,
        cause: TerminalExitCause,
        grace: bool,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let session = terminal.pid;
        {
            // Mark and record under one lock, so teardown's drain sees both or neither.
            let mut graced = self.graced.lock().unwrap();
            if !terminal.mark_ending(cause) {
                return None;
            }
            if grace {
                graced.insert(session);
            }
        }
        terminal.hang_up();
        if !grace {
            return Some(sweep_session(session));
        }
        let graced = self.graced.clone();
        tokio::spawn(async move {
            tokio::time::sleep(END_GRACE).await;
            if graced.lock().unwrap().remove(&session) {
                log_failed_sweep(sweep_session(session).await);
            }
        });
        None
    }

    /// End the thread's terminal. One still opening ends once its shell runs.
    pub async fn end(&self, thread_id: Uuid, cause: TerminalExitCause) -> bool {
        match self.slots.lock().await.by_thread.get_mut(&thread_id) {
            Some(slot) => {
                self.end_slot(slot, cause, true);
                true
            }
            None => false,
        }
    }

    pub async fn end_all(&self, cause: TerminalExitCause) {
        for slot in self.slots.lock().await.by_thread.values_mut() {
            self.end_slot(slot, cause, true);
        }
    }

    fn end_slot(
        &self,
        slot: &mut Slot,
        cause: TerminalExitCause,
        grace: bool,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if let Some(shell) = slot.shell() {
            return self.end_terminal(shell, cause, grace);
        }
        if let Slot::Opening(opening) = slot {
            opening.requested_end.get_or_insert(cause);
        }
        None
    }

    /// End every terminal for an engine stop with no grace, waiting up to
    /// `wait` for sweeps to finish and exits to record. No terminal opens
    /// from then on.
    pub async fn teardown(&self, wait: Duration) -> usize {
        let (count, mut sweeps) = {
            let mut slots = self.slots.lock().await;
            slots.closed = true;
            let sweeps: Vec<_> = slots
                .by_thread
                .values_mut()
                .filter_map(|slot| self.end_slot(slot, TerminalExitCause::EngineStopped, false))
                .collect();
            (slots.by_thread.len(), sweeps)
        };
        let graced: Vec<u32> = self.graced.lock().unwrap().drain().collect();
        sweeps.extend(graced.into_iter().map(sweep_session));
        let deadline = Instant::now() + wait;
        for sweep in sweeps {
            match tokio::time::timeout_at(deadline.into(), sweep).await {
                Ok(swept) => log_failed_sweep(swept),
                Err(_) => {
                    crate::log!("[Terminal] a session sweep outlasted the teardown wait");
                    break;
                }
            }
        }
        while Instant::now() < deadline && !self.is_empty().await {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        count
    }

    /// End detached terminals past their idle limits.
    pub async fn reap_idle(&self) -> usize {
        let mut ended = 0;
        for slot in self.slots.lock().await.by_thread.values() {
            let Some(terminal) = slot.shell() else {
                continue;
            };
            let Some(detached) = terminal.detached_for() else {
                continue;
            };
            if detached >= DETACHED_LIMIT
                || (detached >= DETACHED_AT_PROMPT_LIMIT && terminal.shell_in_foreground())
            {
                self.end_terminal(terminal, TerminalExitCause::IdleTimeout, true);
                ended += 1;
            }
        }
        ended
    }
}

fn start_reader(terminal: Arc<Terminal>) -> std::io::Result<()> {
    let master = terminal.master.try_clone()?;
    std::thread::Builder::new()
        .name("terminal-reader".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut master = std::fs::File::from(master);
            let mut buf = vec![0u8; READ_CHUNK];
            let mut paste_tail = Vec::new();
            loop {
                match master.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => terminal.record_output(&buf[..n], &mut paste_tail),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })?;
    Ok(())
}

pub async fn emit(
    bus: &(impl EventEmitter + ?Sized),
    thread_id: Uuid,
    event: ThreadEvent,
    actor: Option<MessageOrigin>,
) {
    let name = event.event_type();
    bus.emit_or_log(
        BusEvent::Thread {
            thread_id,
            event,
            meta: EventMeta::with_actor(actor),
        },
        &format!("[Terminal] {name}"),
    )
    .await;
}

#[cfg(test)]
#[path = "terminal_tests.rs"]
mod tests;
