//! Getting back in step with the adapter after a command went unanswered.
//!
//! Replies carry no request number, so after a timeout the next text to arrive may belong
//! to the old command. Clearing the input only drops what has already arrived. Instead:
//!
//! 1. Wait a little longer for the old reply. One command, one prompt: if it comes, the
//!    adapter is idle again.
//! 2. Otherwise send a single character. An ELM327 abandons what it is doing when it
//!    receives one, and an idle adapter ignores a space.
//! 3. Send a probe whose answer is recognizable and that no unanswered command could have
//!    produced. Replies arrive in order, so once it is answered nothing older is left.
//!
//! The adapter is never reset here: that would silently undo the caller's headers and
//! filters. Callers can do it with [`Elm::init`].

use std::io;
use std::time::{Duration, Instant};

use super::{CommandError, Elm, Received, Response, Timing};
use crate::transcript::escape;
use crate::transport::Transport;

/// Longest wait for a late reply (or the command timeout, if shorter).
const LATE_WAIT: Duration = Duration::from_secs(2);
/// Longest wait for the adapter to acknowledge an interruption (likewise).
const INTERRUPT_WAIT: Duration = Duration::from_secs(1);

/// A command that was sent but whose reply hasn't been seen.
#[derive(Debug)]
pub(super) struct Unanswered {
    pub command: String,
    pub sent: Instant,
    /// What had arrived when we stopped waiting.
    pub partial: String,
    /// The timeout is in the transcript, so a late reply can be added to it.
    pub recorded: bool,
}

/// A reply that arrived after its command had timed out. It is evidence of what went
/// wrong, not a reading: when the value was measured is uncertain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LateReply {
    pub command: String,
    /// The whole reply, including what had arrived before the timeout.
    pub text: String,
    pub sent: Instant,
    pub complete: Instant,
}

impl LateReply {
    pub fn latency(&self) -> Duration {
        self.complete - self.sent
    }
}

/// A read-only command that changes nothing and has a recognizable answer.
struct Probe {
    command: &'static str,
    recognizes: fn(&str) -> bool,
    /// Commands that could produce the same answer.
    same_answer: &'static [&'static str],
}

const PROBES: &[Probe] = &[
    Probe {
        command: "ATI",
        recognizes: |line| line.starts_with("ELM327"),
        same_answer: &["ATI", "ATZ", "ATWS"],
    },
    Probe {
        command: "ATRV",
        recognizes: |line| {
            line.strip_suffix(['V', 'v'])
                .is_some_and(|v| v.trim().parse::<f32>().is_ok())
        },
        same_answer: &["ATRV"],
    },
    Probe {
        // Protocol number, e.g. `6`, or `A6` when chosen automatically.
        command: "ATDPN",
        recognizes: |line| {
            let n = line.strip_prefix('A').filter(|n| !n.is_empty());
            matches!(n.unwrap_or(line).as_bytes(), [b'0'..=b'9' | b'A'..=b'C'])
        },
        same_answer: &["ATDPN"],
    },
];

fn normalized(command: &str) -> String {
    command
        .split_whitespace()
        .collect::<String>()
        .to_ascii_uppercase()
}

impl<T: Transport> Elm<T> {
    /// The most recent late reply, if one arrived since the last call. Late replies are
    /// noticed when the next command is sent.
    pub fn take_late_reply(&mut self) -> Option<LateReply> {
        self.late_reply.take()
    }

    /// Record that we stopped waiting for the last command, with what had arrived.
    pub(super) fn gave_up(&mut self, partial: &str) -> io::Result<()> {
        self.transport.timed_out();
        let Some(mut last) = self.unanswered.pop() else {
            return Ok(());
        };
        last.partial = partial.to_string();
        let result = self.record(&last.command, partial, true);
        last.recorded = result.is_ok();
        self.unanswered.push(last);
        result
    }

    pub(super) fn resync(&mut self) -> Result<(), CommandError> {
        // With several unanswered commands, one prompt doesn't settle anything.
        if self.unanswered.len() == 1 && self.await_late_reply()? {
            return Ok(());
        }

        self.transport.write_all(b" ")?;
        let deadline = Instant::now() + self.timeout.min(INTERRUPT_WAIT);
        match self.read_reply(deadline)? {
            Received::Prompt { text, .. } | Received::Partial(text) => self.discarded(&text)?,
        }

        let probe = PROBES
            .iter()
            .find(|p| {
                !self
                    .unanswered
                    .iter()
                    .any(|u| p.same_answer.contains(&normalized(&u.command).as_str()))
            })
            .ok_or(CommandError::OutOfSync)?;
        let sent = self.write_command(probe.command)?;
        let deadline = sent + self.timeout;
        loop {
            match self.read_reply(deadline)? {
                Received::Prompt {
                    text,
                    first_data,
                    at,
                    continued,
                } => {
                    // The end of a longer reply can look like a probe's answer.
                    let answered = !continued
                        && matches!(
                            Response::parse(probe.command, &text),
                            Response::Text(lines)
                                if matches!(lines.as_slice(), [l] if (probe.recognizes)(l))
                        );
                    if !answered {
                        self.discarded(&text)?;
                        continue;
                    }
                    self.unanswered.clear();
                    self.record(probe.command, &text, false)?;
                    self.annotate_timing(&Timing {
                        sent,
                        first_data,
                        complete: at,
                    })?;
                    self.annotate("back in step with the adapter")?;
                    return Ok(());
                }
                Received::Partial(partial) => {
                    self.gave_up(&partial)?;
                    return Err(CommandError::OutOfSync);
                }
            }
        }
    }

    /// Wait for the reply to the one unanswered command. True if it came.
    fn await_late_reply(&mut self) -> io::Result<bool> {
        let deadline = Instant::now() + self.timeout.min(LATE_WAIT);
        match self.read_reply(deadline)? {
            Received::Prompt { text, at, .. } => {
                let Some(old) = self.unanswered.pop() else {
                    return Ok(true);
                };
                let late = LateReply {
                    command: old.command,
                    text: old.partial + &text,
                    sent: old.sent,
                    complete: at,
                };
                let latency = late.latency().as_millis();
                self.late_reply = Some(late);
                if !old.recorded {
                    // The command failed instead of timing out, so it has no entry.
                    self.discarded(&text)?;
                } else if let Some(rec) = &mut self.recorder {
                    rec.record_late(&text)?;
                    rec.comment(&format!("late reply, complete {latency} ms; not used"))?;
                }
                Ok(true)
            }
            Received::Partial(partial) => {
                self.discarded(&partial)?;
                Ok(false)
            }
        }
    }

    /// Note text that can't be attributed to a command.
    fn discarded(&mut self, text: &str) -> io::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.annotate(&format!("discarded: {}", escape(text)))
    }
}
