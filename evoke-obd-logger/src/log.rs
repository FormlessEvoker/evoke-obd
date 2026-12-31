//! Puts records into files. Power can be lost at any moment, so:
//!
//! - Whole lines are appended, and forced to the disk every few seconds. Only the last line of
//!   a file can be incomplete, and readers skip it.
//! - A file is never reopened or overwritten, so damage stays within one run.
//!
//! A file is created once the car has answered, so waiting for a car leaves no empty files.
//! Until then, the latest records are kept in memory.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use evoke_obd::adapter::Timing;
use evoke_obd::poll::Event;
use jiff::Timestamp;

use crate::number::{EXTENSION, sync_dir, take_next};
use crate::record::{Adapter, ClockCheck, FORMAT, Line, Record};
use crate::run::{Now, Run};

/// How much a power cut can cost, plus the time the disk takes.
pub const SYNC_INTERVAL: Duration = Duration::from_secs(5);
/// The most records kept while there is no file.
const MAX_PENDING: usize = 200;
/// Smaller differences between the clocks are drift.
const CLOCK_CHANGE_MS: i64 = 1000;

/// The log of one run. After any error, stop using it: a line may have been cut short, and
/// nothing may follow that.
pub struct Log {
    dir: PathBuf,
    run: Run,
    file: Option<OpenFile>,
    /// Lines for a file that doesn't exist yet, or that may belong in a new one.
    pending: VecDeque<String>,
    dropped: u64,
    sessions: u32,
    session: Option<Session>,
    /// Wall clock minus monotonic time, when last noted.
    clock_offset_ms: i64,
}

struct OpenFile {
    file: File,
    path: PathBuf,
    vin: Option<String>,
    last_sync: Instant,
    /// Has lines that may not be on the disk yet.
    dirty: bool,
    /// Got a sample since the last [`Log::sync_if_due`] that had something to do.
    new_samples: bool,
}

struct Session {
    number: u32,
    adapter: Adapter,
    /// `None` until the car was asked for its VIN.
    vehicle: Option<Option<String>>,
    has_sample: bool,
}

impl Log {
    /// Files go to `dir`, which is created when needed.
    pub fn new(dir: impl Into<PathBuf>, run: Run) -> Self {
        Self {
            dir: dir.into(),
            clock_offset_ms: run.started.wall.as_millisecond(),
            run,
            file: None,
            pending: VecDeque::new(),
            dropped: 0,
            sessions: 0,
            session: None,
        }
    }

    /// The file being written, if there is one.
    pub fn path(&self) -> Option<&Path> {
        self.file.as_ref().map(|f| f.path.as_path())
    }

    /// Note that a polling session is about to start. Everything until its end belongs to it.
    pub fn start_session(&mut self, adapter: Adapter, now: Now) -> io::Result<()> {
        self.sessions += 1;
        self.session = Some(Session {
            number: self.sessions,
            adapter: adapter.clone(),
            vehicle: None,
            has_sample: false,
        });
        self.add(&Record::SessionStart { adapter }, now)
    }

    /// `error` is why it ended, unless that was on purpose.
    pub fn end_session(&mut self, error: Option<String>, now: Now) -> io::Result<()> {
        self.add(&Record::SessionEnd { error }, now)?;
        self.session = None;
        // It may have ended before it was clear which file it belongs in. Then it has no
        // samples, except perhaps the reply with the VIN.
        self.write_pending(now)
    }

    /// Note something that went wrong outside a session.
    pub fn error(&mut self, message: String, now: Now) -> io::Result<()> {
        self.add(&Record::Error { message }, now)
    }

    /// Note what the polling session reported. `now` is when it did.
    pub fn event(&mut self, event: &Event, now: Now) -> io::Result<()> {
        self.add(&self.record_of(event), now)?;
        let Some(session) = &mut self.session else {
            return Ok(());
        };
        match event {
            Event::Sample { .. } => session.has_sample = true,
            Event::Vehicle { vin } => session.vehicle = Some(vin.clone()),
            _ => {}
        }
        let Some(vin) = &session.vehicle else {
            return Ok(());
        };
        // A car that didn't give its VIN may be another one, so it doesn't get into the file of
        // a car that did.
        if self.file.as_ref().is_none_or(|f| f.vin != *vin) {
            if !session.has_sample {
                return Ok(());
            }
            let (vin, adapter) = (vin.clone(), session.adapter.clone());
            self.create_file(vin, adapter, now)?;
        }
        if let (Event::Sample { .. }, Some(file)) = (event, &mut self.file) {
            file.new_samples = true;
        }
        self.write_pending(now)
    }

    /// Force what was written to the disk if that is due. Call this often, also when there
    /// is nothing to log. Returns whether new samples are now safe, not just notes and errors.
    pub fn sync_if_due(&mut self, now: Now) -> io::Result<bool> {
        match &mut self.file {
            Some(f) if f.dirty && now.monotonic >= f.last_sync + SYNC_INTERVAL => {
                f.sync(now.monotonic)?;
                Ok(std::mem::take(&mut f.new_samples))
            }
            _ => Ok(false),
        }
    }

    /// Force everything to the disk and end the log.
    pub fn finish(mut self, now: Now) -> io::Result<()> {
        match &mut self.file {
            Some(f) => f.sync(now.monotonic),
            None => Ok(()),
        }
    }

    fn record_of(&self, event: &Event) -> Record {
        let ms = |t| self.ms(t);
        let times = |t: &Timing| (ms(t.sent), t.first_data.map(ms), ms(t.complete));
        match event {
            Event::Sample { request, reply } => {
                let (sent_ms, first_data_ms, complete_ms) = times(&reply.timing);
                Record::Sample {
                    request: request.to_string(),
                    reply: reply.text.clone(),
                    sent_ms,
                    first_data_ms,
                    complete_ms,
                }
            }
            Event::Rejected {
                request,
                reply,
                problem,
            } => {
                let (sent_ms, first_data_ms, complete_ms) = times(&reply.timing);
                Record::Rejected {
                    request: request.to_string(),
                    reply: reply.text.clone(),
                    problem: problem.to_string(),
                    sent_ms,
                    first_data_ms,
                    complete_ms,
                }
            }
            Event::Timeout {
                request,
                sent,
                partial,
            } => Record::Timeout {
                request: request.to_string(),
                partial: partial.clone(),
                sent_ms: ms(*sent),
            },
            Event::Late(late) => Record::Late {
                request: late.command.clone(),
                reply: late.text.clone(),
                sent_ms: ms(late.sent),
                complete_ms: ms(late.complete),
            },
            Event::Vehicle { vin } => Record::Vehicle { vin: vin.clone() },
            Event::Split { request } => Record::Split {
                request: request.to_string(),
            },
        }
    }

    /// Milliseconds since the run started.
    fn ms(&self, at: Instant) -> u64 {
        let since = at.saturating_duration_since(self.run.started.monotonic);
        since.as_millis() as u64
    }

    fn line(&self, record: &Record, now: Now) -> io::Result<String> {
        let mut line = serde_json::to_string(&Line {
            t_ms: self.ms(now.monotonic),
            at: utc(now.wall),
            session: self.session.as_ref().map(|s| s.number),
            record,
        })?;
        line.push('\n');
        Ok(line)
    }

    /// Add `record`, after a note if the wall clock was set since the last one.
    fn add(&mut self, record: &Record, now: Now) -> io::Result<()> {
        let offset = now.wall.as_millisecond() - self.ms(now.monotonic) as i64;
        let change_ms = offset - self.clock_offset_ms;
        if change_ms.abs() >= CLOCK_CHANGE_MS {
            self.clock_offset_ms = offset;
            self.add_line(&Record::ClockChange { change_ms }, now)?;
        }
        self.add_line(record, now)
    }

    fn add_line(&mut self, record: &Record, now: Now) -> io::Result<()> {
        let line = self.line(record, now)?;
        // At the start of a session it isn't known yet whether this is still the same car.
        let session = self.session.as_ref();
        let belongs = |f: &OpenFile| session.is_none_or(|s| s.vehicle.as_ref() == Some(&f.vin));
        if let Some(file) = self.file.as_mut().filter(|f| belongs(f)) {
            return file.append(&line);
        }
        if self.pending.len() == MAX_PENDING {
            self.pending.pop_front();
            self.dropped += 1;
        }
        self.pending.push_back(line);
        Ok(())
    }

    /// Move the pending lines to the file, if there is one, after a note if some were dropped.
    fn write_pending(&mut self, now: Now) -> io::Result<()> {
        if self.file.is_none() || self.pending.is_empty() {
            return Ok(());
        }
        let mut lines = String::new();
        if self.dropped > 0 {
            let count = std::mem::take(&mut self.dropped);
            lines = self.line(&Record::Dropped { count }, now)?;
        }
        lines.extend(self.pending.drain(..));
        self.file.as_mut().expect("checked above").append(&lines)
    }

    /// Start a new file with its header and the pending lines, and close the previous one.
    fn create_file(&mut self, vin: Option<String>, adapter: Adapter, now: Now) -> io::Result<()> {
        if let Some(mut previous) = self.file.take() {
            previous.sync(now.monotonic)?;
        }
        fs::create_dir_all(&self.dir)?;
        let number = take_next(&self.dir)?;
        // `now` can be much earlier if the disk is slow, and the clock may have been set since.
        let (status, checked) = (self.run.check_clock)();
        let header = Record::Header {
            format: FORMAT,
            version: env!("CARGO_PKG_VERSION"),
            number,
            vin: vin.clone(),
            adapter,
            boot_id: self.run.boot_id.clone(),
            run_started: utc(self.run.started.wall),
            uptime_ms: self.run.uptime_ms,
            clock: ClockCheck {
                checked_ms: self.ms(checked.monotonic),
                checked_at: utc(checked.wall),
                status,
            },
            settings: self.run.settings.clone(),
        };
        let start = self.line(&header, now)?;

        let path = self.dir.join(self.file_name(number, now.wall));
        let file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .open(&path)?;
        let file = self.file.insert(OpenFile {
            file,
            path,
            vin,
            last_sync: now.monotonic,
            dirty: false,
            new_samples: false,
        });
        file.append(&start)?;
        self.write_pending(now)?;
        if let Some(file) = &mut self.file {
            file.sync(now.monotonic)?;
        }
        sync_dir(&self.dir)
    }

    /// Sorts by number. The rest keeps names apart if numbering ever starts over.
    fn file_name(&self, number: u32, wall: Timestamp) -> String {
        let time = wall.strftime("%Y%m%dT%H%M%SZ");
        match &self.run.boot_id {
            Some(id) => {
                let id: String = id.chars().take(6).collect();
                format!("{number:06}_{time}_{id}.{EXTENSION}")
            }
            None => format!("{number:06}_{time}.{EXTENSION}"),
        }
    }
}

impl OpenFile {
    fn append(&mut self, lines: &str) -> io::Result<()> {
        self.dirty = true;
        self.file.write_all(lines.as_bytes())
    }

    fn sync(&mut self, now: Instant) -> io::Result<()> {
        self.file.sync_data()?;
        self.last_sync = now;
        self.dirty = false;
        Ok(())
    }
}

fn utc(wall: Timestamp) -> String {
    format!("{wall:.3}")
}
