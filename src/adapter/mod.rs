//! ELM327 command layer (with STN extensions detected at runtime).

use std::io;
use std::time::{Duration, Instant};

use crate::transcript::{Exchange, Recorder};
use crate::transport::Transport;

mod response;

pub use response::{AdapterError, Response};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// What [`Elm::init`] sends: reset, then the settings, which must each answer `OK`.
pub const INIT_RESET: &str = "ATZ";
pub const INIT_SETTINGS: [&str; 4] = ["ATE0", "ATL0", "ATS1", "ATH0"];

#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("no prompt from adapter within {timeout:?} (partial response: {partial:?})")]
    Timeout { timeout: Duration, partial: String },
    #[error("unexpected response to {command}: {response:?}")]
    Unexpected { command: String, response: Response },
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
}

impl<T: Transport> Elm<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            timeout: DEFAULT_TIMEOUT,
            recorder: None,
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
    /// Recorded either way: a timeout is recorded with its partial response.
    pub fn send_raw(&mut self, command: &str) -> Result<String, CommandError> {
        let command = command.trim();
        self.transport.clear_input()?;
        let mut line = command.as_bytes().to_vec();
        line.push(b'\r');
        self.transport.write_all(&line)?;

        let deadline = Instant::now() + self.timeout;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 256];
        loop {
            let n = self.transport.read(&mut chunk)?;
            buf.extend_from_slice(&chunk[..n]);
            if let Some(prompt) = buf.iter().position(|&b| b == b'>') {
                buf.truncate(prompt);
                break;
            }
            if Instant::now() >= deadline {
                let partial = String::from_utf8_lossy(&buf).into_owned();
                self.record(command, &partial, true)?;
                return Err(CommandError::Timeout {
                    timeout: self.timeout,
                    partial,
                });
            }
            if n == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        // Some adapters emit stray NULs (notably around resets).
        buf.retain(|&b| b != 0);
        let response = String::from_utf8_lossy(&buf).into_owned();
        self.record(command, &response, false)?;
        Ok(response)
    }

    fn record(&mut self, command: &str, response: &str, timed_out: bool) -> io::Result<()> {
        match &mut self.recorder {
            Some(rec) => rec.record(&Exchange {
                command: command.to_string(),
                response: response.to_string(),
                timed_out,
            }),
            None => Ok(()),
        }
    }

    pub fn command(&mut self, command: &str) -> Result<Response, CommandError> {
        let raw = self.send_raw(command)?;
        Ok(Response::parse(command, &raw))
    }

    /// Send a command that must answer `OK`.
    fn expect_ok(&mut self, command: &str) -> Result<(), CommandError> {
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

    pub fn into_transport(self) -> T {
        self.transport
    }
}
