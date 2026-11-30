//! Code for running a reader/writer on another thread while driving it through `polling`.

use std::io::prelude::*;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Wake, Waker};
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
    pub fn new(mut sink: W, pipe_capacity: usize) -> Self {
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let pending = Arc::new(AtomicUsize::new(0));
        let interest = Arc::new(Registration {
            interest: Mutex::<Option<Interest>>::new(None),
            end: PipeEnd::Writer,
        });

        let thread_pending = pending.clone();
        let thread_interest = interest.clone();
        spawn_named("alacritty-tty-writer-thread", move || {
            // Ends when the `UnblockedWriter` (and with it the sender) is dropped.
            while let Ok(mut chunk) = receiver.recv() {
                // Coalesce whatever else is queued so bursts go out as one write.
                while let Ok(more) = receiver.try_recv() {
                    chunk.extend_from_slice(&more);
                }

                let len = chunk.len();
                let result = sink.write_all(&chunk).and_then(|_| sink.flush());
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
