//! Reads a log file. The format is defined in the logger's `record.rs`.
//!
//! Lines that can't be read are noted, not fatal: a power cut leaves an incomplete last line,
//! and a broken one elsewhere means that the card may be damaged.

use std::fs;
use std::io;
use std::path::Path;

use evoke_obd::decode::{Decoded, Decoder};
use evoke_obd::support::ReadRequest;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;

/// The format this can read, as in the header.
const FORMAT: u32 = 1;
/// The logger treats smaller differences between the clocks as drift.
const CLOCK_CHANGE_MS: i64 = 1000;

#[derive(Debug, thiserror::Error)]
pub enum LogError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("not a log of evoke-obd-logger: it doesn't start with a header")]
    NoHeader,
    #[error("the log has format {0}, but this version can only read format {FORMAT}")]
    Format(u32),
}

/// A decoded log.
#[derive(Debug, Clone, PartialEq)]
pub struct Log {
    pub origin: Origin,
    pub clock: Clock,
    /// In the order they were recorded.
    pub samples: Vec<Sample>,
    pub problems: Problems,
}

/// Where a log comes from, by its header. The number, boot and start together identify it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// Files count up in the order they were created, even if the clock was wrong.
    pub number: u32,
    /// `None` if the car didn't say.
    pub vin: Option<String>,
    pub boot_id: Option<String>,
    /// When the run started, by the clock at that time.
    pub noted_start: Timestamp,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// When the reply was complete, in milliseconds since the run started.
    pub t_ms: u64,
    pub session: u32,
    pub decoded: Decoded,
}

/// Turns times since the start of the run into dates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clock {
    /// When the run started, by what the clock said last. That corrects everything recorded
    /// before the clock was set.
    started: Timestamp,
    /// How far the clock was moved since the run started.
    pub correction: SignedDuration,
    /// Whether the clock was ever set. If not, it probably shows a time from before the
    /// computer was last turned off.
    pub is_set: bool,
}

/// What isn't among the samples.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Problems {
    /// Requests that failed while logging.
    pub rejected: u64,
    pub timeouts: u64,
    /// Records that the logger couldn't keep.
    pub dropped: u64,
    /// Why sessions ended, and errors outside of them.
    pub errors: Vec<String>,
    /// Samples that couldn't be decoded, as `line N: why`.
    pub undecoded: Vec<String>,
    /// Numbers of broken lines, except for an incomplete last one.
    pub broken_lines: Vec<usize>,
    /// The last line is incomplete, which is normal after a power cut.
    pub cut_short: bool,
}

/// What every line has. Other fields are ignored.
#[derive(Deserialize)]
struct Line {
    t_ms: u64,
    at: String,
    session: Option<u32>,
    #[serde(flatten)]
    record: Record,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Record {
    Header {
        format: u32,
        number: u32,
        vin: Option<String>,
        boot_id: Option<String>,
        run_started: String,
        clock: ClockCheck,
    },
    Sample {
        request: String,
        reply: String,
        complete_ms: u64,
    },
    Rejected {},
    Timeout {},
    SessionEnd {
        error: Option<String>,
    },
    Error {
        message: String,
    },
    ClockChange {},
    Dropped {
        count: u64,
    },
    #[serde(other)]
    Other,
}

/// Made while the file was being created, so it can be later than the header's own time.
#[derive(Deserialize)]
struct ClockCheck {
    checked_ms: u64,
    checked_at: String,
    hardware: Option<bool>,
    network: Option<bool>,
}

impl Log {
    pub fn read(path: &Path) -> Result<Self, LogError> {
        Self::parse(&fs::read(path)?)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, LogError> {
        let mut lines = bytes.split(|&b| b == b'\n').enumerate().peekable();
        let first = lines.next().and_then(|(_, line)| parse_line(line));
        let (_, first) = first.ok_or(LogError::NoHeader)?;
        let Record::Header {
            format,
            number,
            vin,
            boot_id,
            run_started,
            clock,
        } = first.record
        else {
            return Err(LogError::NoHeader);
        };
        if format != FORMAT {
            return Err(LogError::Format(format));
        }
        let noted_start: Timestamp = run_started.parse().map_err(|_| LogError::NoHeader)?;

        // By the latest look at the clock. That isn't always the last line: records from before the
        // file was created follow the header.
        let mut started =
            run_start(&clock.checked_at, clock.checked_ms).ok_or(LogError::NoHeader)?;
        let mut latest_ms = clock.checked_ms;
        let mut is_set = clock.hardware == Some(true) || clock.network == Some(true);
        let mut samples = Vec::new();
        let mut problems = Problems::default();
        let mut session = None;
        let mut decoder = Decoder::default();
        while let Some((i, line)) = lines.next() {
            let number = i + 1;
            let is_last = lines.peek().is_none();
            if is_last && line.is_empty() {
                break; // After the final line break.
            }
            let Some((start, line)) = parse_line(line) else {
                if is_last {
                    problems.cut_short = true;
                } else {
                    problems.broken_lines.push(number);
                }
                continue;
            };
            if line.t_ms >= latest_ms {
                (started, latest_ms) = (start, line.t_ms);
            }
            match line.record {
                Record::Sample {
                    request,
                    reply,
                    complete_ms,
                } => {
                    if line.session != session {
                        // The car, or what it supports, may be different.
                        (session, decoder) = (line.session, Decoder::default());
                    }
                    let decoded = ReadRequest::parse(&request)
                        .ok_or_else(|| "unknown request".to_string())
                        .and_then(|r| decoder.decode(&r, &reply).map_err(|e| e.to_string()));
                    match decoded {
                        Ok(decoded) => samples.push(Sample {
                            t_ms: complete_ms,
                            session: line.session.unwrap_or(0),
                            decoded,
                        }),
                        // Without the reply, which may hold the VIN.
                        Err(why) => problems
                            .undecoded
                            .push(format!("line {number}: {request}: {why}")),
                    }
                }
                Record::Rejected {} => problems.rejected += 1,
                Record::Timeout {} => problems.timeouts += 1,
                Record::Dropped { count } => problems.dropped += count,
                Record::SessionEnd { error } => problems.errors.extend(error),
                Record::Error { message } => problems.errors.push(message),
                Record::ClockChange {} => is_set = true,
                Record::Header { .. } | Record::Other => {}
            }
        }
        let correction = started.duration_since(noted_start);
        let moved = correction.as_millis().abs() >= i128::from(CLOCK_CHANGE_MS);
        Ok(Self {
            origin: Origin {
                number,
                vin,
                boot_id,
                noted_start,
            },
            clock: Clock {
                started,
                correction: if moved {
                    correction
                } else {
                    SignedDuration::ZERO
                },
                // It can also have been set before this file of the run began.
                is_set: is_set || moved,
            },
            samples,
            problems,
        })
    }
}

/// The line, and when the run started by the clock at that time. `None` if it's broken.
fn parse_line(line: &[u8]) -> Option<(Timestamp, Line)> {
    let line: Line = serde_json::from_slice(line).ok()?;
    Some((run_start(&line.at, line.t_ms)?, line))
}

/// When the run started, if it was `at` by the clock `t_ms` later.
fn run_start(at: &str, t_ms: u64) -> Option<Timestamp> {
    let at: Timestamp = at.parse().ok()?;
    let passed = SignedDuration::from_millis(t_ms.try_into().ok()?);
    at.checked_sub(passed).ok()
}

impl Clock {
    /// The date and time `t_ms` after the run started.
    pub fn at(&self, t_ms: u64) -> Timestamp {
        let passed = SignedDuration::from_millis(t_ms.try_into().unwrap_or(i64::MAX));
        self.started.saturating_add(passed).unwrap_or(self.started)
    }
}
