//! Tells systemd that the logger isn't stuck, so that it restarts one that is.
//!
//! The thread that writes the log sends the signals, but only if polling has moved on since the
//! last one. So they stop if either of the two is stuck. What counts is that the program moves,
//! not that there is data: a car that is off is no reason to restart.

use std::io;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use evoke_obd::poll::Clock;
use evoke_obd::transport::Transport;

/// Longest wait without marking progress. Far shorter than systemd's limit.
const MAX_WAIT: Duration = Duration::from_secs(1);

/// Whether polling has moved on. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct Progress(Arc<AtomicBool>);

impl Progress {
    pub fn mark(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether it was marked since the last call.
    fn take(&self) -> bool {
        self.0.swap(false, Ordering::Relaxed)
    }
}

/// Marks progress whenever the adapter's connection returns, even without data. This covers
/// the setup and waiting for replies, which can take longer than systemd does.
pub struct Watched<T> {
    transport: T,
    progress: Progress,
}

impl<T> Watched<T> {
    pub fn new(transport: T, progress: Progress) -> Self {
        Self {
            transport,
            progress,
        }
    }
}

impl<T: Transport> Transport for Watched<T> {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let result = self.transport.write_all(data);
        self.progress.mark();
        result
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let result = self.transport.read(buf);
        self.progress.mark();
        result
    }

    fn clear_input(&mut self) -> io::Result<()> {
        let result = self.transport.clear_input();
        self.progress.mark();
        result
    }

    fn timed_out(&mut self) {
        self.transport.timed_out();
    }
}

/// Marks progress while waiting on purpose, which can take longer than systemd does.
#[derive(Clone)]
pub struct WatchedClock<C> {
    clock: C,
    progress: Progress,
}

impl<C> WatchedClock<C> {
    pub fn new(clock: C, progress: Progress) -> Self {
        Self { clock, progress }
    }
}

impl<C: Clock> Clock for WatchedClock<C> {
    fn now(&self) -> Instant {
        self.clock.now()
    }

    fn sleep(&self, mut duration: Duration) {
        while !duration.is_zero() {
            let wait = duration.min(MAX_WAIT);
            self.clock.sleep(wait);
            self.progress.mark();
            duration -= wait;
        }
    }
}

/// Sends the signals.
pub struct Watchdog {
    socket: UnixDatagram,
    /// Where systemd listens.
    path: PathBuf,
    progress: Progress,
    /// An error was mentioned.
    warned: bool,
}

impl Watchdog {
    /// `path` is what systemd passes as `NOTIFY_SOCKET`.
    pub fn new(path: PathBuf, progress: Progress) -> io::Result<Self> {
        let socket = UnixDatagram::unbound()?;
        // Sending must never hold up the log.
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            path,
            progress,
            warned: false,
        })
    }

    /// Send a signal if polling has moved on since the last one. Call this often.
    pub fn update(&mut self) {
        if !self.progress.take() {
            return;
        }
        // After an error, the next call tries again.
        if let Err(e) = self.socket.send_to(b"WATCHDOG=1", &self.path)
            && !self.warned
        {
            eprintln!("can't signal systemd, which may restart the logger: {e}");
            self.warned = true;
        }
    }
}
