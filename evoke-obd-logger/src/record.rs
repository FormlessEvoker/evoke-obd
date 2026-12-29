//! What a line of a log file holds.
//!
//! Each line is one JSON object. `type` says which [`Record`] it is, and every line has:
//! - `t_ms`: when it was noted, in milliseconds since the run started (monotonic).
//! - `at`: the same moment on the wall clock, in UTC.
//! - `session`: the polling session it belongs to, unless it was between sessions.
//!
//! All other `_ms` times count from the start of the run too. Replies are kept as received:
//! decoding comes later, and needs the single replies from the start of the same session to
//! split combined ones.

use evoke_obd::adapter::AdapterInfo;
use evoke_obd::poll::PollConfig;
use serde::Serialize;

/// Raised when a change would make an existing reader misread a file.
pub const FORMAT: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Record {
    /// The first line of every file, and only there. Records from before the file was created
    /// follow it, so their times are earlier than this one's.
    Header {
        format: u32,
        version: &'static str,
        /// Files count up in the order they were created, whatever the wall clock said.
        number: u32,
        /// `None` if the car didn't say. A file never holds two different VINs, and all samples
        /// in a file with a VIN are from sessions in which the car gave that VIN.
        vin: Option<String>,
        adapter: Adapter,
        boot_id: Option<String>,
        /// Wall-clock time at `t_ms` 0, as it was known then.
        run_started: String,
        /// Time since boot at `t_ms` 0.
        uptime_ms: Option<u64>,
        clock: ClockCheck,
        settings: Settings,
    },
    SessionStart {
        adapter: Adapter,
    },
    /// What the car said its VIN is, in this session.
    Vehicle {
        vin: Option<String>,
    },
    SessionEnd {
        /// `None` if it was ended on purpose.
        error: Option<String>,
    },
    /// A reply that passed all checks.
    Sample {
        request: String,
        reply: String,
        sent_ms: u64,
        first_data_ms: Option<u64>,
        complete_ms: u64,
    },
    /// A reply that didn't. Not a reading.
    Rejected {
        request: String,
        reply: String,
        problem: String,
        sent_ms: u64,
        first_data_ms: Option<u64>,
        complete_ms: u64,
    },
    Timeout {
        request: String,
        partial: String,
        sent_ms: u64,
    },
    /// The reply to an earlier request that timed out. Not a reading.
    Late {
        request: String,
        reply: String,
        sent_ms: u64,
        complete_ms: u64,
    },
    /// This request's signals are requested one by one from now on.
    Split {
        request: String,
    },
    /// Something went wrong outside a session, such as opening the port.
    Error {
        message: String,
    },
    /// The wall clock was set. `at` is the new time, and `change_ms` how far it moved.
    ClockChange {
        change_ms: i64,
    },
    /// This many records were not kept while it wasn't clear which file they belong in. They
    /// came before the ones that follow.
    Dropped {
        count: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Adapter {
    pub elm_id: String,
    pub stn_id: Option<String>,
}

impl From<AdapterInfo> for Adapter {
    fn from(info: AdapterInfo) -> Self {
        Self {
            elm_id: info.elm_id,
            stn_id: info.stn_id,
        }
    }
}

/// What was known about the wall clock, and when. That can be later than the header's own
/// `t_ms` and `at`. If the clock was set in between, `checked_at` has moved further from `at`
/// than `checked_ms` has from `t_ms`, and the status only applies to the time after that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClockCheck {
    pub checked_ms: u64,
    pub checked_at: String,
    #[serde(flatten)]
    pub status: ClockStatus,
}

/// Hints on whether the wall clock can be trusted. If neither is true, it probably shows a time
/// from before the computer was last turned off. `None` if unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ClockStatus {
    /// There is a battery-backed clock, and it has a time.
    pub hardware: Option<bool>,
    /// The time was set from the network since the computer started.
    pub network: Option<bool>,
}

/// The settings in effect, noted in every file.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Settings {
    pub max_requests_per_second: f64,
    pub fast_interval_s: f64,
    pub slow_interval_s: f64,
    pub misfire_interval_s: f64,
    pub codes_interval_s: f64,
}

impl From<&PollConfig> for Settings {
    fn from(config: &PollConfig) -> Self {
        Self {
            max_requests_per_second: config.max_requests_per_second,
            fast_interval_s: config.fast_interval.as_secs_f64(),
            slow_interval_s: config.slow_interval.as_secs_f64(),
            misfire_interval_s: config.misfire_interval.as_secs_f64(),
            codes_interval_s: config.codes_interval.as_secs_f64(),
        }
    }
}

/// A record with what every line has.
#[derive(Serialize)]
pub(crate) struct Line<'a> {
    pub t_ms: u64,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<u32>,
    #[serde(flatten)]
    pub record: &'a Record,
}
