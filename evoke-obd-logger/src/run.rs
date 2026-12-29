//! What identifies one run of the logger.

use std::fs;
use std::path::Path;
use std::time::Instant;

use jiff::Timestamp;

use crate::record::{ClockStatus, Settings};

/// One moment on both clocks. The monotonic one orders records and measures time between
/// them; the wall clock says when it was, but can jump.
#[derive(Debug, Clone, Copy)]
pub struct Now {
    pub monotonic: Instant,
    pub wall: Timestamp,
}

impl Now {
    pub fn read() -> Self {
        Self {
            monotonic: Instant::now(),
            wall: Timestamp::now(),
        }
    }
}

/// One run of the program, which can span several polling sessions.
pub struct Run {
    pub started: Now,
    /// Differs each time the computer starts. Only known on Linux.
    pub boot_id: Option<String>,
    /// How long the computer had been on at `started`. With the boot ID, this orders the runs
    /// of one boot even if the wall clock was wrong. Only known on Linux.
    pub uptime_ms: Option<u64>,
    pub settings: Settings,
    /// Returns the status and when that was. Called whenever a file is created, since the time
    /// may be set during a run.
    pub check_clock: Box<dyn Fn() -> (ClockStatus, Now) + Send>,
}

impl Run {
    pub fn start(settings: Settings) -> Self {
        let read = |path| fs::read_to_string(path).ok();
        Self {
            started: Now::read(),
            boot_id: read("/proc/sys/kernel/random/boot_id").map(|id| id.trim().to_string()),
            uptime_ms: read("/proc/uptime").and_then(|text| parse_uptime(&text)),
            settings,
            // In this order, so that a clock that was set is never paired with a time from before.
            check_clock: Box::new(|| {
                let status = clock_status();
                (status, Now::read())
            }),
        }
    }
}

/// Only known on Linux.
fn clock_status() -> ClockStatus {
    let linux = cfg!(target_os = "linux");
    ClockStatus {
        // Reading it fails if the clock lost its time, for example with an empty battery.
        hardware: linux.then(|| fs::read_to_string("/sys/class/rtc/rtc0/since_epoch").is_ok()),
        // Created by systemd-timesyncd when it has set the time, and gone after a restart.
        network: linux.then(|| Path::new("/run/systemd/timesync/synchronized").exists()),
    }
}

/// `/proc/uptime` holds seconds since boot, then seconds spent idle.
fn parse_uptime(text: &str) -> Option<u64> {
    let seconds: f64 = text.split_whitespace().next()?.parse().ok()?;
    Some((seconds * 1000.0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_uptime() {
        assert_eq!(parse_uptime("350.25 1374.32\n"), Some(350_250));
        assert_eq!(parse_uptime(""), None);
    }
}
