//! ELM327 command layer (with STN extensions detected at runtime).

use std::io;
use std::time::{Duration, Instant};

use crate::transcript::{Exchange, Recorder};
use crate::transport::Transport;

mod response;
mod sync;

pub use response::{AdapterError, Response};
pub use sync::LateReply;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// What [`Elm::init`] sends: reset, then the settings, which must each answer `OK`.
pub const INIT_RESET: &str = "ATZ";
pub const INIT_SETTINGS: [&str; 4] = ["ATE0", "ATL0", "ATS1", "ATH0"];

/// Address only the engine ECU (7E0) and receive only its replies (7E8).
pub(crate) const ADDRESS_ENGINE: [&str; 2] = ["ATSH 7E0", "ATCRA 7E8"];
/// Undo [`ADDRESS_ENGINE`]: ATAR drops the receive filter; ATSH 7DF restores the
/// functional address.
pub(crate) const RESTORE_ADDRESSING: [&str; 2] = ["ATAR", "ATSH 7DF"];

#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("no prompt from adapter within {timeout:?} (partial response: {partial:?})")]
    Timeout { timeout: Duration, partial: String },
    #[error("unexpected response to {command}: {response:?}")]
    Unexpected { command: String, response: Response },
    /// Not sent: it isn't exactly one command. A bare carriage return repeats the
    /// adapter's last command, and an embedded one sends two.
    #[error("not a single adapter command: {0:?}")]
    InvalidCommand(String),
    /// An earlier command got no answer and the adapter couldn't be brought back in step,
    /// so this command was not sent. Trying again makes another attempt; after a few, only
    /// reopening the connection helps.
    #[error("adapter not responding after an earlier failure; command not sent")]
    OutOfSync,
}

/// When a request was sent and answered, on the monotonic clock.
///
/// A reading was taken between `sent` and `first_data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// Just before the command was written.
    pub sent: Instant,
    /// When the first bytes arrived. Includes the echo, if echo is on. `None` if the
    /// adapter sent only its prompt.
    pub first_data: Option<Instant>,
    /// When the `>` prompt arrived. This includes any time the adapter spent waiting for
    /// further replies from the vehicle.
    pub complete: Instant,
}

impl Timing {
    /// Time from sending the command to the first data.
    pub fn first_data_latency(&self) -> Option<Duration> {
        self.first_data.map(|t| t - self.sent)
    }

    /// Time from sending the command to the prompt.
    pub fn total(&self) -> Duration {
        self.complete - self.sent
    }
}

/// Everything the adapter sent before its `>` prompt, unparsed, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub timing: Timing,
}

#[derive(Debug, Clone)]
pub struct AdapterInfo {
    /// `ATI`, e.g. `ELM327 v1.4b`.
    pub elm_id: String,
    /// `STI`, present only on STN-based adapters (OBDLink family).
    pub stn_id: Option<String>,
}

impl AdapterInfo {
    pub fn is_stn(&self) -> bool {
        self.stn_id.is_some()
    }
}

/// An ELM327-compatible adapter on some transport.
pub struct Elm<T: Transport> {
    transport: T,
    timeout: Duration,
    recorder: Option<Recorder>,
    /// Bytes received after the last prompt that was consumed.
    rx: Vec<u8>,
    /// What had arrived of a reply when we gave up on it. Until the next prompt, any
    /// further text is the rest of that reply.
    unfinished: String,
    /// See [`Elm::take_restarted`].
    restarted: bool,
    /// Commands sent whose replies haven't been accounted for. Empty when in step.
    unanswered: Vec<sync::Unanswered>,
    late_reply: Option<LateReply>,
}

impl<T: Transport> Elm<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            timeout: DEFAULT_TIMEOUT,
            recorder: None,
            rx: Vec::new(),
            unfinished: String::new(),
            restarted: false,
            unanswered: Vec::new(),
            late_reply: None,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Append every exchange to a transcript.
    pub fn with_recorder(mut self, recorder: Recorder) -> Self {
        self.recorder = Some(recorder);
        self
    }

    /// Write a `#` comment into the transcript, if recording. No-op otherwise.
    pub fn annotate(&mut self, text: &str) -> io::Result<()> {
        match &mut self.recorder {
            Some(rec) => rec.comment(text),
            None => Ok(()),
        }
    }

    /// Send one command and return everything before the `>` prompt, unparsed.
    ///
    /// See [`Elm::exchange`], which also returns the timing.
    pub fn send_raw(&mut self, command: &str) -> Result<String, CommandError> {
        self.exchange(command).map(|r| r.text)
    }

    /// Send one command and return everything before the `>` prompt, and when it arrived.
    ///
    /// Recorded either way: a timeout is recorded with its partial response.
    ///
    /// Replies don't say which command they answer. So if an earlier command timed out or
    /// failed, this first gets back in step with the adapter, and doesn't send `command`
    /// ([`CommandError::OutOfSync`]) if it can't. A late reply is never returned as the
    /// answer to another command; see [`Elm::take_late_reply`].
    pub fn exchange(&mut self, command: &str) -> Result<Reply, CommandError> {
        let command = command.trim();
        if command.is_empty() || command.contains(char::is_control) {
            return Err(CommandError::InvalidCommand(command.to_string()));
        }
        self.recover()?;
        self.transport.clear_input()?;
        self.rx.clear();
        self.unfinished.clear();

        let sent = self.write_command(command)?;
        match self.read_reply(sent + self.timeout)? {
            Received::Prompt {
                text,
                first_data,
                at,
                ..
            } => {
                self.unanswered.clear();
                let timing = Timing {
                    sent,
                    first_data,
                    complete: at,
                };
                self.record(command, &text, false)?;
                self.annotate_timing(&timing)?;
                Ok(Reply { text, timing })
            }
            Received::Partial(partial) => {
                self.gave_up(&partial)?;
                Err(CommandError::Timeout {
                    timeout: self.timeout,
                    partial,
                })
            }
        }
    }

    /// Get back in step with the adapter if an earlier command timed out or failed.
    ///
    /// [`Elm::exchange`] does this itself. Calling it first separates the time it takes
    /// from the next command.
    pub fn recover(&mut self) -> Result<(), CommandError> {
        if self.unanswered.is_empty() {
            return Ok(());
        }
        self.resync()
    }

    /// Write `command` and note it as unanswered, even if the write fails: the adapter
    /// may have received it.
    fn write_command(&mut self, command: &str) -> io::Result<Instant> {
        let mut line = command.as_bytes().to_vec();
        line.push(b'\r');
        let sent = Instant::now();
        self.unanswered.push(sync::Unanswered {
            command: command.to_string(),
            sent,
            partial: String::new(),
            recorded: false,
        });
        self.transport.write_all(&line)?;
        Ok(sent)
    }

    /// Read up to the next `>` prompt, keeping anything after it for the next call.
    fn read_reply(&mut self, deadline: Instant) -> io::Result<Received> {
        let mut first_data = None;
        let mut chunk = [0u8; 256];
        loop {
            // Some adapters emit stray NULs (notably around resets).
            self.rx.retain(|&b| b != 0);
            let now = Instant::now();
            if let Some(prompt) = self.rx.iter().position(|&b| b == b'>') {
                if prompt > 0 {
                    first_data.get_or_insert(now);
                }
                let text = String::from_utf8_lossy(&self.rx[..prompt]).into_owned();
                self.note_restart(&text);
                self.rx.drain(..=prompt);
                let continued = !std::mem::take(&mut self.unfinished).is_empty();
                return Ok(Received::Prompt {
                    text,
                    first_data,
                    at: now,
                    continued,
                });
            }
            if !self.rx.is_empty() {
                first_data.get_or_insert(now);
            }
            if now >= deadline {
                let partial = String::from_utf8_lossy(&self.rx).into_owned();
                self.note_restart(&partial);
                self.rx.clear();
                self.unfinished += &partial;
                return Ok(Received::Partial(partial));
            }
            let n = self.transport.read(&mut chunk)?;
            self.rx.extend_from_slice(&chunk[..n]);
            if n == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// Look for signs of a restart in `text`, which continues `unfinished`, and in
    /// everything received after it, since that may be cleared without being read.
    fn note_restart(&mut self, text: &str) {
        let reply = format!("{}{text}", self.unfinished);
        let reply = reply.trim_start();
        let received = format!("{}{}", self.unfinished, String::from_utf8_lossy(&self.rx));
        self.restarted |= received.contains("LV RESET")
            || self
                .unanswered
                .iter()
                .any(|u| reply.starts_with(&u.command));
    }

    /// Whether any text read since the last call shows that the adapter restarted, which
    /// undoes everything set up on it: a low-voltage reset, or the echo of a command. This
    /// includes late, partial and discarded text.
    ///
    /// Only meaningful while echo is off. [`Elm::init`] itself causes it, so call this once
    /// afterwards.
    pub(crate) fn take_restarted(&mut self) -> bool {
        std::mem::take(&mut self.restarted)
    }

    fn record(&mut self, command: &str, response: &str, timed_out: bool) -> io::Result<()> {
        match &mut self.recorder {
            Some(rec) => rec.record(&Exchange {
                command: command.to_string(),
                response: response.to_string(),
                timed_out,
                late: None,
            }),
            None => Ok(()),
        }
    }

    fn annotate_timing(&mut self, timing: &Timing) -> io::Result<()> {
        let total = timing.total().as_millis();
        match timing.first_data_latency() {
            Some(first) => self.annotate(&format!(
                "first data {} ms, complete {total} ms",
                first.as_millis()
            )),
            None => self.annotate(&format!("complete {total} ms")),
        }
    }

    pub fn command(&mut self, command: &str) -> Result<Response, CommandError> {
        let raw = self.send_raw(command)?;
        Ok(Response::parse(command, &raw))
    }

    /// Send a command that must answer `OK`.
    pub(crate) fn expect_ok(&mut self, command: &str) -> Result<(), CommandError> {
        match self.command(command)? {
            Response::Ok => Ok(()),
            response => Err(CommandError::Unexpected {
                command: command.into(),
                response,
            }),
        }
    }

    /// Send a command whose answer is a single line of text.
    fn text_line(&mut self, command: &str) -> Result<String, CommandError> {
        match self.command(command)? {
            Response::Text(lines) if lines.len() == 1 => Ok(lines.into_iter().next().unwrap()),
            response => Err(CommandError::Unexpected {
                command: command.into(),
                response,
            }),
        }
    }

    /// Reset and put the adapter in a predictable state:
    /// echo off, linefeeds off, spaces on, headers off.
    ///
    /// Anything else set up on the adapter (headers, filters, protocol) is lost.
    pub fn init(&mut self) -> Result<(), CommandError> {
        self.send_raw(INIT_RESET)?;
        for cmd in INIT_SETTINGS {
            self.expect_ok(cmd)?;
        }
        Ok(())
    }

    pub fn identify(&mut self) -> Result<AdapterInfo, CommandError> {
        let elm_id = self.text_line("ATI")?;
        let stn_id = match self.command("STI")? {
            Response::Text(lines) => lines.into_iter().next(),
            _ => None,
        };
        Ok(AdapterInfo { elm_id, stn_id })
    }

    /// Battery voltage at the OBD port (`ATRV`).
    pub fn voltage(&mut self) -> Result<f32, CommandError> {
        let line = self.text_line("ATRV")?;
        line.trim_end_matches(['V', 'v'])
            .trim()
            .parse()
            .map_err(|_| CommandError::Unexpected {
                command: "ATRV".into(),
                response: Response::Text(vec![line]),
            })
    }

    /// Current protocol description (`ATDP`), e.g. `AUTO` or `ISO 15765-4 (CAN 11/500)`.
    pub fn protocol(&mut self) -> Result<String, CommandError> {
        self.text_line("ATDP")
    }

    /// Best effort after an error: send every command of [`RESTORE_ADDRESSING`] and ignore
    /// the results, so the original error is the one reported. A recorder failure doesn't
    /// stop this: `send_raw` records only after the adapter has answered, so the command
    /// has still been applied.
    pub(crate) fn restore_addressing_after_error(&mut self) {
        let _ = self.annotate("restoring adapter state after the error");
        for command in RESTORE_ADDRESSING {
            let _ = self.command(command);
        }
    }

    pub fn into_transport(self) -> T {
        self.transport
    }
}

enum Received {
    Prompt {
        text: String,
        first_data: Option<Instant>,
        at: Instant,
        /// `text` is only the end of a reply whose start came as [`Received::Partial`].
        continued: bool,
    },
    /// The deadline passed first.
    Partial(String),
}
