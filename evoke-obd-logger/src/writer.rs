//! Writes the log on its own thread, so that a slow disk can't delay polling.

use std::cell::Cell;
use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use evoke_obd::poll::Event;

use crate::light::Light;
use crate::log::Log;
use crate::record::Adapter;
use crate::run::Now;
use crate::watchdog::Watchdog;

/// Records that may wait for the disk: a few minutes' worth.
const QUEUE: usize = 1000;
/// How often to check whether data should be forced to the disk, when nothing arrives.
const TICK: Duration = Duration::from_secs(1);

enum Message {
    SessionStart(Adapter),
    Event(Event),
    SessionEnd(Option<String>),
    Error(String),
}

/// Hands records to the thread that writes them, with the time they were handed over.
///
/// Nothing here waits or fails. After a write error, records are lost and [`Writer::failed`]
/// is true; [`Writer::finish`] then returns the error.
pub struct Writer {
    queue: SyncSender<(Message, Now)>,
    thread: JoinHandle<io::Result<()>>,
    /// The queue was full.
    overrun: Cell<bool>,
    /// The thread is gone, which only happens after an error.
    gone: Cell<bool>,
}

impl Writer {
    /// The thread also works the `light`, so that it can't show that data is being saved when
    /// the thread is stuck or gone. The same goes for the `watchdog`.
    pub fn start(log: Log, light: Option<Light>, watchdog: Option<Watchdog>) -> io::Result<Self> {
        let (queue, messages) = sync_channel(QUEUE);
        let thread = thread::Builder::new()
            .name("writer".into())
            .spawn(move || write(log, light, watchdog, &messages))?;
        Ok(Self {
            queue,
            thread,
            overrun: Cell::new(false),
            gone: Cell::new(false),
        })
    }

    /// Whether records are being lost. There is no way back: finish and start over.
    pub fn failed(&self) -> bool {
        self.overrun.get() || self.gone.get() || self.thread.is_finished()
    }

    pub fn start_session(&self, adapter: Adapter) {
        self.send(Message::SessionStart(adapter));
    }

    pub fn event(&self, event: Event) {
        self.send(Message::Event(event));
    }

    /// `error` is why it ended, unless that was on purpose.
    pub fn end_session(&self, error: Option<String>) {
        self.send(Message::SessionEnd(error));
    }

    /// Something that went wrong outside a session.
    pub fn error(&self, message: String) {
        self.send(Message::Error(message));
    }

    /// Wait until everything is safely on the disk.
    pub fn finish(self) -> io::Result<()> {
        drop(self.queue);
        let result = self.thread.join();
        result.unwrap_or_else(|_| Err(io::Error::other("the writer thread panicked")))?;
        if self.overrun.get() {
            return Err(io::Error::other(
                "the disk is too slow, so records were lost",
            ));
        }
        Ok(())
    }

    fn send(&self, message: Message) {
        if self.failed() {
            return; // No gaps that go unnoticed: once a record is lost, none follow.
        }
        match self.queue.try_send((message, Now::read())) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => self.overrun.set(true),
            Err(TrySendError::Disconnected(_)) => self.gone.set(true),
        }
    }
}

fn write(
    mut log: Log,
    mut light: Option<Light>,
    mut watchdog: Option<Watchdog>,
    messages: &Receiver<(Message, Now)>,
) -> io::Result<()> {
    let mut path = None;
    loop {
        match messages.recv_timeout(TICK) {
            Ok((message, now)) => match message {
                Message::SessionStart(adapter) => log.start_session(adapter, now)?,
                Message::Event(event) => log.event(&event, now)?,
                Message::SessionEnd(error) => log.end_session(error, now)?,
                Message::Error(message) => log.error(message, now)?,
            },
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return log.finish(Now::read()),
        }
        let saved = log.sync_if_due(Now::read())?;
        if log.path() != path.as_deref() {
            path = log.path().map(ToOwned::to_owned);
            if let Some(path) = &path {
                eprintln!("logging to {}", path.display());
            }
        }
        if let Some(light) = &mut light {
            light.update(saved, Instant::now());
        }
        if let Some(watchdog) = &mut watchdog {
            watchdog.update();
        }
    }
}
