//! What waits to be typed into one shell.
//!
//! INVARIANT: Only the terminal's writer thread waits for the shell. Every
//! other caller adds to the queue and returns.
//!
//! INVARIANT: Outside a bracketed paste, a burst goes in one line at a time.
//! A shell's line editor reads ahead past the line it runs, then discards
//! that read-ahead. So the writer holds the next line until the terminal has
//! no input a program could read now
//! (`docs/plans/2026-12-31-terminal-paste-pacing.md`).

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::runtime::pty;

/// The most input that waits for one shell, and so the largest paste.
pub const INPUT_QUEUE_BYTES: usize = 1 << 20;
/// The largest input frame a client sends. A longer paste is announced and
/// split.
pub const INPUT_FRAME_BYTES: usize = 64 * 1024;
/// INVARIANT: Smaller than what an emptied terminal takes, so one flush always
/// lets the write in progress return.
const WRITE_BYTES: usize = 1024;
const IDLE_CAPACITY: usize = 4096;
/// The most keys that wait to jump the queue. A user presses each one.
const AHEAD_KEYS: usize = 16;
const CR: u8 = b'\r';
const LF: u8 = b'\n';
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const FIRST_LEVEL_POLL: Duration = Duration::from_micros(200);
const LAST_LEVEL_POLL: Duration = Duration::from_millis(10);

/// Where the written stream stands against bracketed paste markers.
#[derive(Clone, Copy, Default)]
struct PasteBrackets {
    inside: bool,
    matched: usize,
}

impl PasteBrackets {
    /// Step over `byte`. True when it ends a line outside a bracketed paste.
    fn ends_line(&mut self, byte: u8) -> bool {
        let marker = if self.inside { PASTE_END } else { PASTE_START };
        if byte == marker[self.matched] {
            self.matched += 1;
            if self.matched == marker.len() {
                self.inside = !self.inside;
                self.matched = 0;
            }
        } else {
            self.matched = usize::from(byte == marker[0]);
        }
        !self.inside && (byte == CR || byte == LF)
    }
}

/// The next bytes to write: up to `WRITE_BYTES`, cut after the first line end
/// outside a bracketed paste. A CR LF pair stays together.
fn next_chunk(waiting: &VecDeque<u8>, mut brackets: PasteBrackets, chunk: &mut Vec<u8>) {
    chunk.clear();
    let mut bytes = waiting.iter().copied().take(WRITE_BYTES).peekable();
    while let Some(byte) = bytes.next() {
        chunk.push(byte);
        if brackets.ends_line(byte) {
            if byte == CR && bytes.peek() == Some(&LF) {
                chunk.push(LF);
            }
            return;
        }
    }
}

/// Why input was not queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputRefusal {
    /// Too much input already waits, or a Ctrl-C still does.
    Busy,
    TooLarge,
}

/// Input as one socket received it.
#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Typed(Vec<u8>),
    /// A whole announced paste, and the queue's interrupt count when it was
    /// announced.
    Pasted {
        bytes: Vec<u8>,
        interrupts: u64,
    },
}

/// Gathers announced input until it is whole, so the queue takes all of a
/// paste or none of it. Unannounced input passes straight through.
#[derive(Default)]
pub struct InputBatch {
    missing: usize,
    gathered: Vec<u8>,
    refused: bool,
    interrupts: u64,
}

impl InputBatch {
    /// `interrupts` is the queue's interrupt count now. A Ctrl-C from any
    /// attachment before the paste is whole cancels it.
    pub fn announce(&mut self, bytes: usize, interrupts: u64) -> Result<(), InputRefusal> {
        *self = InputBatch {
            missing: bytes,
            gathered: Vec::new(),
            refused: bytes > INPUT_QUEUE_BYTES,
            interrupts,
        };
        if self.refused {
            return Err(InputRefusal::TooLarge);
        }
        Ok(())
    }

    /// The whole input this frame completes, when it completes one.
    pub fn receive(&mut self, frame: Vec<u8>) -> Option<Input> {
        if self.missing == 0 {
            return Some(Input::Typed(frame));
        }
        self.missing = self.missing.saturating_sub(frame.len());
        if self.refused {
            return None;
        }
        self.gathered.extend(frame);
        (self.missing == 0).then(|| Input::Pasted {
            bytes: std::mem::take(&mut self.gathered),
            interrupts: self.interrupts,
        })
    }
}

/// The shell's terminal, as the queue needs it.
pub trait Port: Send + Sync + 'static {
    fn write(&self, bytes: &[u8]) -> std::io::Result<usize>;
    /// Drop the input the terminal holds and no program has read.
    fn flush(&self) -> std::io::Result<()>;
    /// How many unread input bytes a program can read now. Bytes short of
    /// a noncanonical reader's `VMIN` do not count.
    fn readable_input(&self) -> std::io::Result<usize>;
    /// Whether a write would not wait for room now.
    fn has_room(&self) -> bool;
}

#[derive(Default)]
struct State {
    /// Includes the bytes of a write in progress, until it returns.
    waiting: VecDeque<u8>,
    writing: bool,
    /// Keys that go in ahead of `waiting`, once the write in progress returns.
    ahead: VecDeque<u8>,
    /// An interrupting key that waits for the write in progress to return.
    interrupt: Option<u8>,
    /// How many interrupting keys, such as Ctrl-C, the queue has taken.
    interrupts: u64,
    /// The line just written waits to be read before `waiting` goes on.
    holding: bool,
    /// What the written stream has said about bracketed paste. An interrupt
    /// or a close resets it, since either can drop the closing marker.
    brackets: PasteBrackets,
    closed: bool,
}

pub struct InputQueue<P> {
    state: Mutex<State>,
    wake: Condvar,
    level_unreadable: AtomicBool,
    port: P,
}

impl<P: Port> InputQueue<P> {
    pub fn new(port: P) -> Arc<InputQueue<P>> {
        Arc::new(InputQueue {
            state: Mutex::default(),
            wake: Condvar::new(),
            level_unreadable: AtomicBool::new(false),
            port,
        })
    }

    pub fn start_writer(self: &Arc<Self>) -> std::io::Result<()> {
        let writer = self.clone();
        std::thread::Builder::new()
            .name("terminal-writer".into())
            .stack_size(256 * 1024)
            .spawn(move || writer.write_until_closed())?;
        Ok(())
    }

    /// Queue all of `bytes`, or none.
    pub fn push(&self, bytes: &[u8]) -> Result<(), InputRefusal> {
        self.push_behind(bytes, INPUT_QUEUE_BYTES, None)
    }

    /// Queue all of `bytes`, or none, unless a Ctrl-C came after the
    /// `interrupts` count was read.
    pub fn push_unless_interrupted(
        &self,
        bytes: &[u8],
        interrupts: u64,
    ) -> Result<(), InputRefusal> {
        self.push_behind(bytes, INPUT_QUEUE_BYTES, Some(interrupts))
    }

    /// Queue `bytes` only when no other input waits.
    pub fn push_when_idle(&self, bytes: &[u8]) -> Result<(), InputRefusal> {
        self.push_behind(bytes, bytes.len(), None)
    }

    pub fn interrupts(&self) -> u64 {
        self.state().interrupts
    }

    fn push_behind(
        &self,
        bytes: &[u8],
        limit: usize,
        since: Option<u64>,
    ) -> Result<(), InputRefusal> {
        if bytes.len() > INPUT_QUEUE_BYTES {
            return Err(InputRefusal::TooLarge);
        }
        let mut state = self.state();
        if state.closed {
            return Ok(());
        }
        let interrupted = since.is_some_and(|count| count != state.interrupts);
        let pending_interrupt = state.interrupt.is_some();
        if interrupted || pending_interrupt || state.waiting.len() + bytes.len() > limit {
            return Err(InputRefusal::Busy);
        }
        state.waiting.extend(bytes);
        self.wake.notify_all();
        Ok(())
    }

    /// Drop every waiting byte, then send `key`, a key such as Ctrl-C for which
    /// the terminal drops its unread input. A write in progress must return
    /// first, and the flush lets it.
    ///
    /// INVARIANT: The state stays locked across the flush. A later one could
    /// drop the key the writer thread has just sent.
    pub fn interrupt(&self, key: u8) {
        let mut state = self.state();
        if state.closed {
            return;
        }
        state.interrupts = state.interrupts.wrapping_add(1);
        state.waiting.clear();
        state.holding = false;
        state.brackets = PasteBrackets::default();
        if state.writing {
            state.interrupt = Some(key);
            self.flush();
        } else {
            self.send_after_flush(key);
        }
    }

    /// Stop the writer once the shell has ended. A job that kept the terminal
    /// open can still hold a write, so flush to free it.
    pub fn close(&self) {
        let mut state = self.state();
        state.closed = true;
        state.waiting = VecDeque::new();
        state.ahead.clear();
        state.holding = false;
        state.brackets = PasteBrackets::default();
        self.wake.notify_all();
        let writing = state.writing;
        drop(state);
        if writing {
            self.flush();
        }
    }

    /// Send `key` ahead of waiting input, for a key the terminal acts on and
    /// that keeps unread input. While a write is in progress or the terminal
    /// has no room, the writer sends it next, so this never holds the caller.
    pub fn send_ahead(&self, key: u8) -> Result<(), InputRefusal> {
        let mut state = self.state();
        if state.closed {
            return Ok(());
        }
        if state.writing || !state.ahead.is_empty() || !self.port.has_room() {
            if state.ahead.len() >= AHEAD_KEYS {
                return Err(InputRefusal::Busy);
            }
            state.ahead.push_back(key);
            self.wake.notify_all();
            return Ok(());
        }
        if let Err(e) = self.port.write(&[key]) {
            crate::log!(
                "[Terminal] Could not send a key ahead of a terminal's input: {}",
                lucidos_diagnostic_log::private(e.to_string())
            );
        }
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Wait until the terminal holds no readable input, the queue is closed, an
    /// interrupt drops what waits, or a key waits to go ahead. An unreadable
    /// level ends the wait.
    fn hold_until_read<'a>(&'a self, mut state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        let interrupts = state.interrupts;
        let mut pause = FIRST_LEVEL_POLL;
        loop {
            drop(state);
            let level = self.port.readable_input();
            state = self.state();
            if state.closed || state.interrupts != interrupts || !state.ahead.is_empty() {
                return state;
            }
            match level {
                Ok(0) => return state,
                Ok(_) => {}
                Err(e) => {
                    if !self.level_unreadable.swap(true, Ordering::Relaxed) {
                        crate::log!(
                            "[Terminal] Could not read a terminal's unread input, so a paste goes in unpaced: {}",
                            lucidos_diagnostic_log::private(e.to_string())
                        );
                    }
                    return state;
                }
            }
            state = self.wake.wait_timeout(state, pause).unwrap().0;
            pause = (pause * 2).min(LAST_LEVEL_POLL);
        }
    }

    fn flush(&self) {
        if let Err(e) = self.port.flush() {
            crate::log!(
                "[Terminal] Could not flush a terminal's input: {}",
                lucidos_diagnostic_log::private(e.to_string())
            );
        }
    }

    /// INVARIANT: Called with the state locked and no write in progress, so
    /// no input can land between the flush and the key.
    fn send_after_flush(&self, key: u8) {
        self.flush();
        if let Err(e) = self.port.write(&[key]) {
            crate::log!(
                "[Terminal] Could not send an interrupting key to a terminal: {}",
                lucidos_diagnostic_log::private(e.to_string())
            );
        }
    }

    fn write_until_closed(&self) {
        let mut chunk = Vec::with_capacity(WRITE_BYTES);
        let mut state = self.state();
        loop {
            state = self
                .wake
                .wait_while(state, |state| {
                    !state.closed && state.ahead.is_empty() && state.waiting.is_empty()
                })
                .unwrap();
            if state.closed {
                return;
            }
            let ahead = state.ahead.pop_front();
            if let Some(key) = ahead {
                chunk.clear();
                chunk.push(key);
            } else if state.holding {
                state = self.hold_until_read(state);
                state.holding &= !state.ahead.is_empty();
                continue;
            } else {
                next_chunk(&state.waiting, state.brackets, &mut chunk);
            }
            state.writing = true;
            drop(state);
            let written = self.port.write(&chunk);
            state = self.state();
            state.writing = false;
            if state.closed {
                return;
            }
            if let Some(key) = state.interrupt.take() {
                self.send_after_flush(key);
                continue;
            }
            match written {
                Ok(_) if ahead.is_some() => {}
                Ok(count) => {
                    let mut ended_line = false;
                    for &byte in &chunk[..count] {
                        ended_line = state.brackets.ends_line(byte);
                    }
                    state.waiting.drain(..count);
                    if state.waiting.is_empty() {
                        state.waiting.shrink_to(IDLE_CAPACITY);
                    } else if ended_line {
                        state.holding = true;
                    }
                }
                Err(e) => {
                    crate::log!(
                        "[Terminal] Could not write to a terminal: {}",
                        lucidos_diagnostic_log::private(e.to_string())
                    );
                    state.closed = true;
                    state.waiting = VecDeque::new();
                    return;
                }
            }
        }
    }
}

/// The shell's terminal, seen from the engine's side.
pub struct PtyPort(pub Arc<OwnedFd>);

impl Port for PtyPort {
    fn write(&self, bytes: &[u8]) -> std::io::Result<usize> {
        loop {
            match rustix::io::write(&*self.0, bytes) {
                Err(rustix::io::Errno::INTR) => {}
                Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
                written => return Ok(written?),
            }
        }
    }

    fn flush(&self) -> std::io::Result<()> {
        pty::flush_input(&self.0)
    }

    fn readable_input(&self) -> std::io::Result<usize> {
        pty::readable_input(&self.0)
    }

    fn has_room(&self) -> bool {
        pty::has_room(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const LIMIT: Duration = Duration::from_secs(10);
    const CTRL_C: u8 = 0x03;
    const CTRL_Q: u8 = 0x11;

    #[derive(Debug, PartialEq, Eq)]
    enum Call {
        Write(Vec<u8>),
        Flush,
    }

    /// A terminal whose every write longer than one byte waits for `release`.
    struct Held {
        calls: mpsc::SyncSender<Call>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl Port for Held {
        fn write(&self, bytes: &[u8]) -> std::io::Result<usize> {
            self.calls.send(Call::Write(bytes.to_vec())).unwrap();
            if bytes != [CTRL_C] {
                let _ = self.release.lock().unwrap().recv_timeout(LIMIT);
            }
            Ok(bytes.len())
        }

        fn flush(&self) -> std::io::Result<()> {
            self.calls.send(Call::Flush).unwrap();
            Ok(())
        }

        fn readable_input(&self) -> std::io::Result<usize> {
            Ok(0)
        }

        fn has_room(&self) -> bool {
            true
        }
    }

    fn held() -> (
        Arc<InputQueue<Held>>,
        mpsc::Receiver<Call>,
        mpsc::Sender<()>,
    ) {
        let (calls, seen) = mpsc::sync_channel(4096);
        let (release, held) = mpsc::channel();
        let queue = InputQueue::new(Held {
            calls,
            release: Mutex::new(held),
        });
        queue.start_writer().unwrap();
        (queue, seen, release)
    }

    #[test]
    fn input_reaches_the_terminal_whole_and_in_order() {
        let (queue, seen, release) = held();
        let paste: Vec<u8> = (0..5000u32).map(|n| (n % 251) as u8).collect();
        queue.push(&paste).unwrap();
        queue.push(b"after").unwrap();
        let mut typed = Vec::new();
        while typed.len() < paste.len() + 5 {
            let Call::Write(bytes) = seen.recv_timeout(LIMIT).unwrap() else {
                panic!("nothing asked for a flush");
            };
            assert!(bytes.len() <= WRITE_BYTES);
            typed.extend(bytes);
            release.send(()).unwrap();
        }
        assert_eq!(typed, [paste.as_slice(), b"after"].concat());
        queue.close();
    }

    #[test]
    fn a_full_queue_takes_all_of_an_input_or_none_of_it() {
        let (queue, seen, _release) = held();
        queue.push(&vec![b'a'; INPUT_QUEUE_BYTES - 1]).unwrap();
        seen.recv_timeout(LIMIT).unwrap();
        assert_eq!(queue.push(b"bc"), Err(InputRefusal::Busy));
        assert_eq!(queue.push(b"b"), Ok(()));
        assert_eq!(
            queue.push(&vec![b'a'; INPUT_QUEUE_BYTES + 1]),
            Err(InputRefusal::TooLarge)
        );
        queue.close();
    }

    #[test]
    fn a_batch_comes_out_whole_and_a_refused_one_not_at_all() {
        let typed = |bytes: &[u8]| Some(Input::Typed(bytes.to_vec()));
        let mut batch = InputBatch::default();
        assert_eq!(batch.receive(b"ls".to_vec()), typed(b"ls"));
        assert_eq!(batch.announce(5, 7), Ok(()));
        assert_eq!(batch.receive(b"abc".to_vec()), None);
        assert_eq!(
            batch.receive(b"de".to_vec()),
            Some(Input::Pasted {
                bytes: b"abcde".to_vec(),
                interrupts: 7
            })
        );
        assert_eq!(batch.receive(b"x".to_vec()), typed(b"x"));
        let too_large = INPUT_QUEUE_BYTES + 1;
        assert_eq!(batch.announce(too_large, 7), Err(InputRefusal::TooLarge));
        assert_eq!(batch.receive(vec![b'a'; INPUT_QUEUE_BYTES]), None);
        assert_eq!(batch.receive(vec![b'a']), None);
        assert_eq!(batch.receive(b"y".to_vec()), typed(b"y"));
    }

    #[test]
    fn a_suggestion_waits_behind_nothing() {
        let (queue, seen, release) = held();
        queue.push(b"make").unwrap();
        seen.recv_timeout(LIMIT).unwrap();
        assert_eq!(queue.push_when_idle(b"ls"), Err(InputRefusal::Busy));
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + LIMIT;
        while queue.push_when_idle(b"ls").is_err() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        queue.close();
    }

    #[test]
    fn a_ctrl_c_drops_waiting_input_and_refuses_more_until_the_held_write_returns() {
        let (queue, seen, release) = held();
        queue.push(&[b'a'; WRITE_BYTES * 3]).unwrap();
        assert_eq!(
            seen.recv_timeout(LIMIT).unwrap(),
            Call::Write(vec![b'a'; WRITE_BYTES])
        );
        queue.interrupt(CTRL_C);
        assert_eq!(seen.recv_timeout(LIMIT).unwrap(), Call::Flush);
        assert_eq!(queue.push(b"b"), Err(InputRefusal::Busy));
        release.send(()).unwrap();
        assert_eq!(seen.recv_timeout(LIMIT).unwrap(), Call::Flush);
        assert_eq!(
            seen.recv_timeout(LIMIT).unwrap(),
            Call::Write(vec![CTRL_C]),
            "the rest of the paste is dropped"
        );
        queue.push(b"next").unwrap();
        assert_eq!(
            seen.recv_timeout(LIMIT).unwrap(),
            Call::Write(b"next".to_vec())
        );
        queue.close();
    }

    /// A terminal whose first flush frees the held write, then lingers.
    struct SlowFirstFlush {
        calls: mpsc::SyncSender<Call>,
        free: Mutex<Option<mpsc::Sender<()>>>,
        held: Mutex<mpsc::Receiver<()>>,
    }

    impl Port for SlowFirstFlush {
        fn write(&self, bytes: &[u8]) -> std::io::Result<usize> {
            self.calls.send(Call::Write(bytes.to_vec())).unwrap();
            if bytes != [CTRL_C] {
                let _ = self.held.lock().unwrap().recv_timeout(LIMIT);
            }
            Ok(bytes.len())
        }

        fn flush(&self) -> std::io::Result<()> {
            let first = self.free.lock().unwrap().take();
            if let Some(free) = first {
                free.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(200));
            }
            self.calls.send(Call::Flush).unwrap();
            Ok(())
        }

        fn readable_input(&self) -> std::io::Result<usize> {
            Ok(0)
        }

        fn has_room(&self) -> bool {
            true
        }
    }

    #[test]
    fn no_flush_can_land_after_the_ctrl_c_it_made_room_for() {
        let (calls, seen) = mpsc::sync_channel(16);
        let (free, held) = mpsc::channel();
        let queue = InputQueue::new(SlowFirstFlush {
            calls,
            free: Mutex::new(Some(free)),
            held: Mutex::new(held),
        });
        queue.start_writer().unwrap();
        queue.push(b"paste").unwrap();
        let next = || seen.recv_timeout(LIMIT).unwrap();
        assert_eq!(next(), Call::Write(b"paste".to_vec()));
        queue.interrupt(CTRL_C);
        assert_eq!(
            [next(), next(), next()],
            [Call::Flush, Call::Flush, Call::Write(vec![CTRL_C])]
        );
        queue.close();
    }

    #[test]
    fn a_ctrl_c_cancels_a_paste_announced_before_it() {
        let (queue, seen, _release) = held();
        let announced = queue.interrupts();
        queue.interrupt(CTRL_C);
        assert_eq!(seen.recv_timeout(LIMIT).unwrap(), Call::Flush);
        assert_eq!(seen.recv_timeout(LIMIT).unwrap(), Call::Write(vec![CTRL_C]));
        assert_eq!(
            queue.push_unless_interrupted(b"rm -rf build\n", announced),
            Err(InputRefusal::Busy)
        );
        assert_eq!(
            queue.push_unless_interrupted(b"ls\n", queue.interrupts()),
            Ok(())
        );
        assert_eq!(
            seen.recv_timeout(LIMIT).unwrap(),
            Call::Write(b"ls\n".to_vec())
        );
        queue.close();
    }

    #[test]
    fn a_ctrl_c_with_nothing_waiting_is_sent_at_once() {
        let (queue, seen, _release) = held();
        queue.interrupt(CTRL_C);
        assert_eq!(seen.recv_timeout(LIMIT).unwrap(), Call::Flush);
        assert_eq!(seen.recv_timeout(LIMIT).unwrap(), Call::Write(vec![CTRL_C]));
        queue.close();
    }

    /// A terminal that takes every write at once and reports `unread` bytes,
    /// or an error when it is `None`.
    struct Leveled {
        calls: mpsc::SyncSender<Call>,
        unread: Mutex<Option<usize>>,
    }

    impl Port for Leveled {
        fn write(&self, bytes: &[u8]) -> std::io::Result<usize> {
            self.calls.send(Call::Write(bytes.to_vec())).unwrap();
            Ok(bytes.len())
        }

        fn flush(&self) -> std::io::Result<()> {
            *self.unread.lock().unwrap() = Some(0);
            self.calls.send(Call::Flush).unwrap();
            Ok(())
        }

        fn readable_input(&self) -> std::io::Result<usize> {
            self.unread
                .lock()
                .unwrap()
                .ok_or_else(|| std::io::Error::other("unreadable"))
        }

        fn has_room(&self) -> bool {
            true
        }
    }

    const QUIET: Duration = Duration::from_millis(100);

    fn leveled(unread: Option<usize>) -> (Arc<InputQueue<Leveled>>, mpsc::Receiver<Call>) {
        let (calls, seen) = mpsc::sync_channel(4096);
        let queue = InputQueue::new(Leveled {
            calls,
            unread: Mutex::new(unread),
        });
        queue.start_writer().unwrap();
        (queue, seen)
    }

    fn set_unread(queue: &InputQueue<Leveled>, unread: usize) {
        *queue.port.unread.lock().unwrap() = Some(unread);
        queue.wake.notify_all();
    }

    fn await_writer(queue: &InputQueue<Leveled>, reached: fn(&State) -> bool, never: &str) {
        let deadline = std::time::Instant::now() + LIMIT;
        while !reached(&queue.state()) {
            assert!(std::time::Instant::now() < deadline, "{never}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wait until the writer's write has returned and it holds the burst.
    fn await_hold(queue: &InputQueue<Leveled>) {
        await_writer(queue, |state| state.holding, "the writer never held");
    }

    /// Wait until the writer's write has returned. Input sent before then
    /// lands behind the line in flight, and an interrupt flushes twice.
    fn await_write_returned(queue: &InputQueue<Leveled>) {
        await_writer(queue, |state| !state.writing, "the write never returned");
    }

    fn next_write(seen: &mpsc::Receiver<Call>) -> Vec<u8> {
        match seen.recv_timeout(LIMIT).unwrap() {
            Call::Write(bytes) => bytes,
            other => panic!("expected a write, got {other:?}"),
        }
    }

    #[test]
    fn a_burst_goes_in_one_line_at_a_time_once_the_last_is_read() {
        let (queue, seen) = leveled(Some(1));
        queue.push(b"echo a\recho b\r\necho c\necho d").unwrap();
        assert_eq!(next_write(&seen), b"echo a\r");
        assert!(seen.recv_timeout(QUIET).is_err(), "a line went in unread");
        set_unread(&queue, 0);
        assert_eq!(next_write(&seen), b"echo b\r\n", "CR LF ends one line");
        set_unread(&queue, 1);
        set_unread(&queue, 0);
        assert_eq!(next_write(&seen), b"echo c\n");
        assert_eq!(next_write(&seen), b"echo d");
        queue.close();
    }

    #[test]
    fn typing_with_nothing_held_goes_in_at_once_and_behind_a_held_burst_keeps_its_order() {
        let (queue, seen) = leveled(Some(1));
        queue.push(b"sleep 9\r").unwrap();
        assert_eq!(next_write(&seen), b"sleep 9\r");
        await_write_returned(&queue);
        queue.push(b"l").unwrap();
        assert_eq!(
            next_write(&seen),
            b"l",
            "a typed key waited with nothing held"
        );
        queue.push(b"s\rpwd\r").unwrap();
        assert_eq!(next_write(&seen), b"s\r");
        queue.push(b"x").unwrap();
        assert!(
            seen.recv_timeout(QUIET).is_err(),
            "a key overtook a held line"
        );
        set_unread(&queue, 0);
        assert_eq!(next_write(&seen), b"pwd\r");
        assert_eq!(next_write(&seen), b"x");
        queue.close();
    }

    #[test]
    fn a_bracketed_paste_goes_in_unpaced() {
        let (queue, seen) = leveled(Some(1));
        let paste = b"\x1b[200~echo a\recho b\r\x1b[201~";
        queue.push(&[paste.as_slice(), b"\rnext"].concat()).unwrap();
        assert_eq!(next_write(&seen), [paste.as_slice(), b"\r"].concat());
        assert!(seen.recv_timeout(QUIET).is_err());
        set_unread(&queue, 0);
        assert_eq!(next_write(&seen), b"next");
        queue.close();
    }

    #[test]
    fn a_ctrl_c_inside_a_bracketed_paste_lets_the_next_raw_paste_be_paced() {
        let (queue, seen) = leveled(Some(1));
        queue.push(b"\x1b[200~half a paste").unwrap();
        assert_eq!(next_write(&seen), b"\x1b[200~half a paste");
        await_write_returned(&queue);
        queue.interrupt(CTRL_C);
        assert_eq!(seen.recv_timeout(LIMIT).unwrap(), Call::Flush);
        assert_eq!(next_write(&seen), [CTRL_C]);
        set_unread(&queue, 1);
        queue.push(b"a\rb\r").unwrap();
        assert_eq!(next_write(&seen), b"a\r");
        assert!(
            seen.recv_timeout(QUIET).is_err(),
            "the canceled bracket stayed open"
        );
        queue.close();
    }

    #[test]
    fn a_ctrl_c_during_the_hold_drops_the_rest_and_goes_in_at_once() {
        let (queue, seen) = leveled(Some(1));
        queue.push(b"a\rrm -rf build\r").unwrap();
        assert_eq!(next_write(&seen), b"a\r");
        await_hold(&queue);
        queue.interrupt(CTRL_C);
        assert_eq!(seen.recv_timeout(LIMIT).unwrap(), Call::Flush);
        assert_eq!(next_write(&seen), [CTRL_C]);
        assert!(seen.recv_timeout(QUIET).is_err(), "a dropped line went in");
        queue.close();
    }

    #[test]
    fn a_key_ahead_goes_in_before_a_held_burst_that_stays_held() {
        let (queue, seen) = leveled(Some(1));
        queue.push(b"a\rb\r").unwrap();
        assert_eq!(next_write(&seen), b"a\r");
        queue.send_ahead(CTRL_Q).unwrap();
        assert_eq!(next_write(&seen), [CTRL_Q]);
        assert!(seen.recv_timeout(QUIET).is_err(), "the hold ended early");
        set_unread(&queue, 0);
        assert_eq!(next_write(&seen), b"b\r");
        queue.close();
    }

    #[test]
    fn a_key_ahead_during_a_write_goes_in_next_and_the_queue_of_them_is_bounded() {
        let (queue, seen, release) = held();
        queue.push(b"a\rb\r").unwrap();
        assert_eq!(next_write(&seen), b"a\r");
        for _ in 0..AHEAD_KEYS {
            queue.send_ahead(CTRL_Q).unwrap();
        }
        assert_eq!(queue.send_ahead(CTRL_Q), Err(InputRefusal::Busy));
        release.send(()).unwrap();
        for _ in 0..AHEAD_KEYS {
            assert_eq!(next_write(&seen), [CTRL_Q]);
            release.send(()).unwrap();
        }
        assert_eq!(next_write(&seen), b"b\r");
        queue.close();
    }

    #[test]
    fn closing_ends_a_writer_that_holds_a_burst() {
        let (queue, seen) = leveled(Some(1));
        queue.push(b"a\rb\r").unwrap();
        assert_eq!(next_write(&seen), b"a\r");
        await_hold(&queue);
        queue.close();
        let deadline = std::time::Instant::now() + LIMIT;
        while Arc::strong_count(&queue) > 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the writer kept running"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            seen.try_recv().is_err(),
            "a held line went in after the close"
        );
    }

    #[test]
    fn an_unreadable_level_lets_the_burst_go_in_as_before() {
        let (queue, seen) = leveled(None);
        queue.push(b"a\rb\rc").unwrap();
        assert_eq!(next_write(&seen), b"a\r");
        assert_eq!(next_write(&seen), b"b\r");
        assert_eq!(next_write(&seen), b"c");
        assert!(queue.level_unreadable.load(Ordering::Relaxed));
        queue.close();
    }
}
