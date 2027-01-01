//! What waits to be typed into one shell.
//!
//! INVARIANT: Only the terminal's writer thread waits for the shell. Every
//! other caller adds to the queue and returns.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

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
pub const CTRL_C: u8 = 0x03;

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
}

#[derive(Default)]
struct State {
    /// Includes the bytes of a write in progress, until it returns.
    waiting: VecDeque<u8>,
    writing: bool,
    /// A Ctrl-C that waits for the write in progress to return.
    interrupt: bool,
    /// How many Ctrl-Cs the queue has taken.
    interrupts: u64,
    closed: bool,
}

pub struct InputQueue<P> {
    state: Mutex<State>,
    wake: Condvar,
    port: P,
}

impl<P: Port> InputQueue<P> {
    pub fn new(port: P) -> Arc<InputQueue<P>> {
        Arc::new(InputQueue {
            state: Mutex::default(),
            wake: Condvar::new(),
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
        if interrupted || state.interrupt || state.waiting.len() + bytes.len() > limit {
            return Err(InputRefusal::Busy);
        }
        state.waiting.extend(bytes);
        self.wake.notify_all();
        Ok(())
    }

    /// Drop every waiting byte, then send Ctrl-C. A write in progress must
    /// return first, and the flush lets it.
    ///
    /// INVARIANT: The state stays locked across the flush. A later one could
    /// drop the Ctrl-C the writer thread has just sent.
    pub fn interrupt(&self) {
        let mut state = self.state();
        if state.closed {
            return;
        }
        state.interrupts = state.interrupts.wrapping_add(1);
        state.waiting.clear();
        if state.writing {
            state.interrupt = true;
            self.flush();
        } else {
            self.send_ctrl_c();
        }
    }

    /// Stop the writer once the shell has ended. A job that kept the terminal
    /// open can still hold a write, so flush to free it.
    pub fn close(&self) {
        let mut state = self.state();
        state.closed = true;
        state.waiting = VecDeque::new();
        self.wake.notify_all();
        let writing = state.writing;
        drop(state);
        if writing {
            self.flush();
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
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
    /// no input can land between the flush and the Ctrl-C.
    fn send_ctrl_c(&self) {
        self.flush();
        if let Err(e) = self.port.write(&[CTRL_C]) {
            crate::log!(
                "[Terminal] Could not send Ctrl-C to a terminal: {}",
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
                .wait_while(state, |state| !state.closed && state.waiting.is_empty())
                .unwrap();
            if state.closed {
                return;
            }
            chunk.clear();
            chunk.extend(state.waiting.iter().take(WRITE_BYTES));
            state.writing = true;
            drop(state);
            let written = self.port.write(&chunk);
            state = self.state();
            state.writing = false;
            if state.closed {
                return;
            }
            if std::mem::take(&mut state.interrupt) {
                self.send_ctrl_c();
                continue;
            }
            match written {
                Ok(count) => {
                    state.waiting.drain(..count);
                    if state.waiting.is_empty() {
                        state.waiting.shrink_to(IDLE_CAPACITY);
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const LIMIT: Duration = Duration::from_secs(10);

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
        queue.interrupt();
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
        queue.interrupt();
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
        queue.interrupt();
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
        queue.interrupt();
        assert_eq!(seen.recv_timeout(LIMIT).unwrap(), Call::Flush);
        assert_eq!(seen.recv_timeout(LIMIT).unwrap(), Call::Write(vec![CTRL_C]));
        queue.close();
    }
}
