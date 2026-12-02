//! Code for running a reader/writer on another thread while driving it through `polling`.

use std::io::prelude::*;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};
use std::{io, thread};

use piper::{Reader, pipe};
use polling::os::iocp::{CompletionPacket, PollerIocpExt};
use polling::{Event, PollMode, Poller};

use crate::thread::spawn_named;

struct Registration {
    interest: Mutex<Option<Interest>>,
    end: PipeEnd,
}

#[derive(Copy, Clone)]
enum PipeEnd {
    Reader,
    Writer,
}

struct Interest {
    /// The event to send about completion.
    event: Event,

    /// The poller to send the event to.
    poller: Arc<Poller>,

    /// The mode that we are in.
    mode: PollMode,
}

/// Poll a reader in another thread.
pub struct UnblockedReader<R> {
    /// The event to send about completion.
    interest: Arc<Registration>,

    /// The pipe that we are reading from.
    pipe: Reader,

    /// Is this the first time registering?
    first_register: bool,

    /// We logically own the reader, but we don't actually use it.
    _reader: PhantomData<R>,
}

impl<R: Read + Send + 'static> UnblockedReader<R> {
    /// Spawn a new unblocked reader.
    pub fn new(mut source: R, pipe_capacity: usize) -> Self {
        // Create a new pipe.
        let (reader, mut writer) = pipe(pipe_capacity);
        let interest = Arc::new(Registration {
            interest: Mutex::<Option<Interest>>::new(None),
            end: PipeEnd::Reader,
        });

        // Spawn the reader thread.
        spawn_named("alacritty-tty-reader-thread", move || {
            let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
            let mut context = Context::from_waker(&waker);

            loop {
                // Read from the reader into the pipe.
                match writer.poll_fill(&mut context, &mut source) {
                    Poll::Ready(Ok(0)) => {
                        // Either the pipe is closed or the reader is at its EOF.
                        // In any case, we are done.
                        return;
                    },

                    Poll::Ready(Ok(_)) => {
                        // Keep reading.
                        continue;
                    },

                    Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {
                        // We were interrupted; continue.
                        continue;
                    },

                    Poll::Ready(Err(e)) => {
                        log::error!("error writing to pipe: {}", e);
                        return;
                    },

                    Poll::Pending => {
                        // We are now waiting on the other end to advance. Park the
                        // thread until they do.
                        thread::park();
                    },
                }
            }
        });

        Self { interest, pipe: reader, first_register: true, _reader: PhantomData }
    }

    /// Register interest in the reader.
    pub fn register(&mut self, poller: &Arc<Poller>, event: Event, mode: PollMode) {
        let mut interest = self.interest.interest.lock().unwrap();
        *interest = Some(Interest { event, poller: poller.clone(), mode });

        // Send the event to start off with if we have any data.
        if (!self.pipe.is_empty() && event.readable) || self.first_register {
            self.first_register = false;
            poller.post(CompletionPacket::new(event)).ok();
        }
    }

    /// Deregister interest in the reader.
    pub fn deregister(&self) {
        let mut interest = self.interest.interest.lock().unwrap();
        *interest = None;
    }

    /// Try to read from the reader.
    pub fn try_read(&mut self, buf: &mut [u8]) -> usize {
        let waker = Waker::from(self.interest.clone());

        match self.pipe.poll_drain_bytes(&mut Context::from_waker(&waker), buf) {
            Poll::Pending => 0,
            Poll::Ready(n) => n,
        }
    }
}

impl<R: Read + Send + 'static> Read for UnblockedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        Ok(self.try_read(buf))
    }
}

/// Poll a writer in another thread.
///
/// Every buffer accepted by [`UnblockedWriter::try_write`] reaches the sink in a single
/// contiguous `write_all`. A ring buffer (the previous `piper` pipe) drains up to its wrap
/// point, which can split an escape sequence across two pipe writes. ConPTY flushes a lone ESC
/// at the end of a read as an Esc key press, so the tail (`[I`, `[O`, `[5~`, `[6~`, ...) would be
/// typed into the child as text.
///
/// ConPTY also reads its input pipe in 4 KiB chunks, so a single write larger than that (e.g. a
/// burst of coalesced mouse reports) is cut at an arbitrary byte and leaks the same way; this is
/// how a cursor position report ended up in jcode's prompt as `[40;5R`. Writes are therefore
/// capped at [`MAX_PIPE_WRITE`] and oversized buffers are cut right before an ESC.
pub struct UnblockedWriter<W> {
    /// The interest to send about completion.
    interest: Arc<Registration>,

    /// Buffers queued for the writer thread.
    sender: mpsc::Sender<Vec<u8>>,

    /// Bytes queued but not yet written.
    pending: Arc<AtomicUsize>,

    /// Soft limit for `pending`; a single larger buffer is still accepted when the queue is empty.
    capacity: usize,

    /// We logically own the writer, but we don't actually use it.
    _writer: PhantomData<W>,
}

impl<W: Write + Send + 'static> UnblockedWriter<W> {
    /// Spawn a new unblocked writer.
    pub fn new(sink: W, pipe_capacity: usize) -> Self {
        Self::with_backlog(sink, pipe_capacity, || None)
    }

    /// Spawn a new unblocked writer that, before each write, waits (briefly) until `backlog`
    /// (bytes written but not yet read by ConPTY) leaves room for the whole write in one ConPTY
    /// read. Otherwise a backed-up pipe is read across write boundaries and can still cut a
    /// sequence right after its ESC.
    pub fn with_backlog(
        mut sink: W,
        pipe_capacity: usize,
        backlog: impl Fn() -> Option<usize> + Send + 'static,
    ) -> Self {
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let pending = Arc::new(AtomicUsize::new(0));
        let interest = Arc::new(Registration {
            interest: Mutex::<Option<Interest>>::new(None),
            end: PipeEnd::Writer,
        });

        let thread_pending = pending.clone();
        let thread_interest = interest.clone();
        spawn_named("alacritty-tty-writer-thread", move || {
            let mut carry: Option<Vec<u8>> = None;
            let mut gate = BacklogGate::default();
            // Ends when the `UnblockedWriter` (and with it the sender) is dropped.
            while let Some(mut chunk) = carry.take().or_else(|| receiver.recv().ok()) {
                // Coalesce whatever else is queued so bursts go out together, but never past
                // what ConPTY reads in one go.
                while chunk.len() < MAX_PIPE_WRITE {
                    match receiver.try_recv() {
                        Ok(more) if chunk.len() + more.len() <= MAX_PIPE_WRITE => {
                            chunk.extend_from_slice(&more)
                        },
                        Ok(more) => {
                            carry = Some(more);
                            break;
                        },
                        Err(_) => break,
                    }
                }

                let len = chunk.len();
                let mut rest = &chunk[..];
                let mut result = Ok(());
                while !rest.is_empty() && result.is_ok() {
                    let n = pipe_write_len(rest);
                    let waited = Instant::now();
                    let deadline = waited + BACKLOG_WAIT;
                    let mut before = backlog();
                    gate.first_reading(before);
                    while gate.queued(before).is_some_and(|queued| queued + n > MAX_PIPE_WRITE)
                        && Instant::now() < deadline
                    {
                        thread::sleep(Duration::from_millis(1));
                        before = backlog();
                    }
                    crate::perf::record("pty_write_wait", waited.elapsed());
                    result = sink.write_all(&rest[..n]).and_then(|_| sink.flush());
                    let after = backlog();
                    gate.after_write(before, after);
                    rest = &rest[n..];
                }
                thread_pending.fetch_sub(len, Ordering::AcqRel);
                thread_interest.wake_by_ref();

                if let Err(e) = result {
                    log::error!("error writing to pipe: {}", e);
                    return;
                }
            }
        });

        Self { interest, sender, pending, capacity: pipe_capacity.max(1), _writer: PhantomData }
    }

    fn has_room(&self) -> bool {
        self.pending.load(Ordering::Acquire) < self.capacity
    }

    /// Register interest in the writer.
    pub fn register(&self, poller: &Arc<Poller>, event: Event, mode: PollMode) {
        let mut interest = self.interest.interest.lock().unwrap();
        *interest = Some(Interest { event, poller: poller.clone(), mode });

        // Send the event to start off with if we have room for data.
        if self.has_room() && event.writable {
            poller.post(CompletionPacket::new(event)).ok();
        }
    }

    /// Deregister interest in the writer.
    pub fn deregister(&self) {
        let mut interest = self.interest.interest.lock().unwrap();
        *interest = None;
    }

    /// Try to write to the writer. Accepts all of `buf` or nothing.
    pub fn try_write(&mut self, buf: &[u8]) -> usize {
        if buf.is_empty() {
            return 0;
        }

        let pending = self.pending.load(Ordering::Acquire);
        if pending != 0 && pending + buf.len() > self.capacity {
            // The writer thread posts a writable event once it drains.
            return 0;
        }

        self.pending.fetch_add(buf.len(), Ordering::AcqRel);
        if self.sender.send(buf.to_vec()).is_err() {
            // Writer thread is gone (sink error); behave like a closed pipe.
            self.pending.fetch_sub(buf.len(), Ordering::AcqRel);
            return 0;
        }
        buf.len()
    }
}

/// Largest single write to ConPTY's input pipe; conhost reads it in 4 KiB chunks.
const MAX_PIPE_WRITE: usize = 4096;

/// Longest a write waits for ConPTY to drain the pipe before going out anyway.
const BACKLOG_WAIT: Duration = Duration::from_millis(250);

/// Separates bytes really queued in ConPTY's input pipe from conhost's own pending read.
///
/// The pipe file system counts a reader's outstanding `ReadFile` against the writer's quota, so
/// an idle conhost blocked in its 4 KiB read makes an empty pipe look full (measured: the quota
/// reads either 0 or exactly 4096 between keystrokes). Without telling the two apart keystrokes
/// waited the full [`BACKLOG_WAIT`] (pty_write_wait p95 251 ms with JCODE_PLUS_PERF).
///
/// A full-quota reading is therefore always treated as idle, not only when the very first reading
/// happened to catch conhost in its read (it often reads 0 then, which left every later write
/// waiting). A pipe genuinely stuffed with 4 KiB of unread input is indistinguishable, but then
/// `write_all` blocks until conhost reads anyway.
#[derive(Debug)]
struct BacklogGate {
    /// Backlog reported while the pipe is empty and conhost is waiting in a read.
    idle: Option<usize>,
    /// Whether a reading was taken before anything was written.
    primed: bool,
}

impl Default for BacklogGate {
    fn default() -> Self {
        Self { idle: Some(MAX_PIPE_WRITE), primed: false }
    }
}

impl BacklogGate {
    /// Nothing has been written yet, so a non-zero first reading is conhost's read.
    fn first_reading(&mut self, raw: Option<usize>) {
        if !self.primed {
            self.primed = true;
            if let Some(q) = raw.filter(|&q| q > 0) {
                self.idle = Some(q);
            }
        }
    }

    /// Bytes written but not yet read by conhost.
    fn queued(&self, raw: Option<usize>) -> Option<usize> {
        raw.map(|q| if q >= MAX_PIPE_WRITE || Some(q) == self.idle { 0 } else { q })
    }

    /// A write that left the reading unchanged went straight into a pending read that conhost
    /// then reposted, so that reading is the idle one (conhost may change its read size).
    fn after_write(&mut self, before: Option<usize>, after: Option<usize>) {
        if let (Some(b), Some(a)) = (before, after) {
            if a == b && a > 0 {
                self.idle = Some(a);
            }
        }
    }
}

/// Length of the next pipe write for `buf`: all of it when it fits, otherwise the longest prefix
/// within [`MAX_PIPE_WRITE`] that ends right before an ESC (or, failing that, on a UTF-8
/// boundary), so a read never ends on a lone ESC.
fn pipe_write_len(buf: &[u8]) -> usize {
    if buf.len() <= MAX_PIPE_WRITE {
        return buf.len();
    }
    let window = &buf[..=MAX_PIPE_WRITE];
    if let Some(esc) = window.iter().rposition(|&b| b == 0x1b).filter(|&i| i > 0) {
        return esc;
    }
    (1..=MAX_PIPE_WRITE).rev().find(|&i| buf[i] & 0xc0 != 0x80).unwrap_or(MAX_PIPE_WRITE)
}

impl<W: Write + Send + 'static> Write for UnblockedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(self.try_write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        // Nothing to flush.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Records every `write` call separately.
    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<Vec<u8>>>>);

    impl Write for Recorder {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().push(buf.to_vec());
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn escape_sequences_never_split_across_writes() {
        let rec = Recorder::default();
        // Tiny capacity: the old ring buffer would wrap every few sequences.
        let mut w = UnblockedWriter::new(rec.clone(), 7);
        let seqs: [&[u8]; 4] = [b"\x1b[I", b"\x1b[O", b"\x1b[5~", b"\x1b[6~"];
        let mut sent = Vec::new();
        for i in 0..2000 {
            let s = seqs[i % seqs.len()];
            let deadline = Instant::now() + Duration::from_secs(5);
            while w.try_write(s) == 0 {
                assert!(Instant::now() < deadline, "writer stalled");
                thread::yield_now();
            }
            sent.extend_from_slice(s);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while w.pending.load(Ordering::Acquire) != 0 {
            assert!(Instant::now() < deadline, "writer did not drain");
            thread::yield_now();
        }

        let writes = rec.0.lock().unwrap();
        assert_eq!(writes.concat(), sent);
        for chunk in writes.iter() {
            // Each write starts at a sequence boundary and ends on a complete sequence.
            assert_eq!(chunk.first(), Some(&0x1b), "{chunk:?}");
            assert!(matches!(chunk.last(), Some(b'I' | b'O' | b'~')), "{chunk:?}");
        }
    }

    #[test]
    fn oversized_bursts_are_cut_before_an_escape() {
        let rec = Recorder::default();
        let mut w = UnblockedWriter::new(rec.clone(), usize::MAX);
        // 1000 hover reports plus a CPR: well over ConPTY's 4 KiB read.
        let mut sent: Vec<u8> =
            (0..1000).flat_map(|i| format!("\x1b[<35;{};10M", i % 80 + 1).into_bytes()).collect();
        sent.extend_from_slice(b"\x1b[40;5R");
        assert_eq!(w.try_write(&sent), sent.len());
        // Plus many small buffers queued at once, as mouse_moved produces them.
        for _ in 0..1000 {
            let s = b"\x1b[<35;7;10M";
            assert_eq!(w.try_write(s), s.len());
            sent.extend_from_slice(s);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while w.pending.load(Ordering::Acquire) != 0 {
            assert!(Instant::now() < deadline, "writer did not drain");
            thread::yield_now();
        }

        let writes = rec.0.lock().unwrap();
        assert_eq!(writes.concat(), sent);
        assert!(writes.len() > 1);
        for chunk in writes.iter() {
            assert!(chunk.len() <= MAX_PIPE_WRITE, "{} byte write", chunk.len());
            assert_eq!(chunk.first(), Some(&0x1b));
            assert!(matches!(chunk.last(), Some(b'M' | b'R')), "{:?}", chunk.last());
        }
    }

    #[test]
    fn full_quota_is_idle_even_when_first_reading_was_empty() {
        let mut gate = BacklogGate::default();
        // Conhost had not posted its read yet when the first write went out.
        gate.first_reading(Some(0));
        // Later it sits in its 4 KiB read between keystrokes.
        assert_eq!(gate.queued(Some(4096)), Some(0));
        assert_eq!(gate.queued(Some(0)), Some(0));
        assert_eq!(gate.queued(Some(300)), Some(300));
    }

    #[test]
    fn pending_read_is_not_backlog() {
        let mut gate = BacklogGate::default();
        // Idle conhost: its 4 KiB read shows up as a full pipe.
        gate.first_reading(Some(4096));
        assert_eq!(gate.queued(Some(4096)), Some(0));
        // Real data on top of that (conhost busy, no read posted) still counts.
        assert_eq!(gate.queued(Some(300)), Some(300));
        // Later readings never re-prime.
        gate.first_reading(Some(17));
        assert_eq!(gate.queued(Some(17)), Some(17));
        // A write swallowed by a smaller pending read teaches the new idle value.
        gate.after_write(Some(1024), Some(1024));
        assert_eq!(gate.queued(Some(1024)), Some(0));
        // A write that stayed queued teaches nothing.
        gate.after_write(Some(0), Some(5));
        assert_eq!(gate.queued(Some(5)), Some(5));
    }

    #[test]
    fn idle_pipe_does_not_delay_writes() {
        let rec = Recorder::default();
        // Backlog stuck at a full quota, as an idle conhost reports it.
        let mut w = UnblockedWriter::with_backlog(rec.clone(), 1024, || Some(MAX_PIPE_WRITE));
        let start = Instant::now();
        for b in b"typing" {
            assert_eq!(w.try_write(&[*b]), 1);
            let deadline = Instant::now() + Duration::from_secs(5);
            while w.pending.load(Ordering::Acquire) != 0 {
                assert!(Instant::now() < deadline, "writer did not drain");
                thread::yield_now();
            }
        }
        assert!(start.elapsed() < BACKLOG_WAIT, "{:?}", start.elapsed());
        assert_eq!(rec.0.lock().unwrap().concat(), b"typing");
    }

    #[test]
    fn pipe_write_len_keeps_text_and_utf8_whole() {
        assert_eq!(pipe_write_len(b"abc"), 3);
        let text = "é".repeat(3000);
        let n = pipe_write_len(text.as_bytes());
        assert!(n <= MAX_PIPE_WRITE && text.is_char_boundary(n), "{n}");
        let mut esc = vec![b'a'; 5000];
        esc[100] = 0x1b;
        assert_eq!(pipe_write_len(&esc), 100);
    }
}

struct ThreadWaker(thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

impl Wake for Registration {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let mut interest_lock = self.interest.lock().unwrap();
        if let Some(interest) = interest_lock.as_ref() {
            // Send the event to the poller.
            let send_event = match self.end {
                PipeEnd::Reader => interest.event.readable,
                PipeEnd::Writer => interest.event.writable,
            };

            if send_event {
                interest.poller.post(CompletionPacket::new(interest.event)).ok();

                // Clear the event if we're in oneshot mode.
                if matches!(interest.mode, PollMode::Oneshot | PollMode::EdgeOneshot) {
                    *interest_lock = None;
                }
            }
        }
    }
}
