//! Asking the engine ECU for its data over and over, on a schedule.
//!
//! [`Poller::start`] reads the VIN, then finds out what the engine ECU supports and how long
//! each signal is.
//! [`Poller::step`] then sends one request at a time. Everything is reported as an
//! [`Event`] with the raw reply; apart from the VIN, nothing is decoded here.
//!
//! - It only reads: every request to the car is a [`ReadRequest`].
//! - Requests are never sent faster than the configured rate, and slow down on failures.
//! - A reply is a [`Event::Sample`] only if it came from the engine ECU, is complete, and
//!   holds exactly what was asked for. A gap is better than a doubtful reading.

use std::collections::{BTreeMap, VecDeque};
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use crate::adapter::{
    ADDRESS_ENGINE, CommandError, Elm, LateReply, RESTORE_ADDRESSING, Reply, Response,
};
pub use crate::message::Problem;
use crate::message::{ENGINE, read};
use crate::support::{
    FREEZE_FRAME_CODE, MAX_COMBINED, ODOMETER, ReadRequest, Service, Support, VIN,
};
use crate::transport::Transport;

/// The highest rate that can be configured. Well below what the ECUs and adapter sustain.
pub const MAX_REQUESTS_PER_SECOND: f64 = 5.0;

/// RPM, load, speed, intake pressure, airflow and throttle.
const FAST: [u8; 6] = [0x0C, 0x04, 0x0D, 0x0B, 0x10, 0x11];
/// Monitors with the misfire counts of cylinders 1 to 12.
const MISFIRES: RangeInclusive<u8> = 0xA2..=0xAD;
/// How much of the maximum rate the schedule may use. The rest is for one-time requests.
const SCHEDULE_SHARE: f64 = 0.8;
/// Longest pause between requests after failures (or the normal one, if longer).
const MAX_PAUSE: Duration = Duration::from_secs(5);
/// Failures in a row after which the session is given up.
const MAX_FAILURES: u32 = 10;
/// A combined request that fails this often without ever having worked is split up.
const COMBINED_ATTEMPTS: u32 = 2;

const RATES: RangeInclusive<f64> = 0.1..=MAX_REQUESTS_PER_SECOND;
const INTERVALS: RangeInclusive<Duration> =
    Duration::from_millis(100)..=Duration::from_secs(24 * 60 * 60);

/// How often to ask for what. If that adds up to more than the maximum rate allows, all
/// intervals are stretched by the same factor.
#[derive(Debug, Clone, PartialEq)]
pub struct PollConfig {
    /// From 0.1 to [`MAX_REQUESTS_PER_SECOND`].
    pub max_requests_per_second: f64,
    /// RPM, load, speed, intake pressure, airflow and throttle.
    pub fast_interval: Duration,
    /// Every other live signal.
    pub slow_interval: Duration,
    /// Misfire counts per cylinder.
    pub misfire_interval: Duration,
    /// Stored and pending codes.
    pub codes_interval: Duration,
}

impl Default for PollConfig {
    fn default() -> Self {
        Self {
            max_requests_per_second: MAX_REQUESTS_PER_SECOND,
            fast_interval: Duration::from_secs(1),
            slow_interval: Duration::from_secs(5),
            misfire_interval: Duration::from_secs(10),
            codes_interval: Duration::from_secs(60),
        }
    }
}

impl PollConfig {
    pub fn validate(&self) -> Result<(), PollError> {
        if !RATES.contains(&self.max_requests_per_second) {
            return Err(PollError::InvalidConfig(
                "max_requests_per_second must be from 0.1 to 5",
            ));
        }
        let intervals = [
            self.fast_interval,
            self.slow_interval,
            self.misfire_interval,
            self.codes_interval,
        ];
        if !intervals.iter().all(|i| INTERVALS.contains(i)) {
            return Err(PollError::InvalidConfig(
                "intervals must be from 0.1 seconds to 24 hours",
            ));
        }
        Ok(())
    }
}

/// Why a session couldn't start or can't go on. Except after `InvalidConfig`, starting a
/// new one may help; after an I/O error, on a newly opened connection.
#[derive(Debug, thiserror::Error)]
pub enum PollError {
    #[error("invalid polling settings: {0}")]
    InvalidConfig(&'static str),
    #[error("the engine ECU didn't answer (reply: {0:?})")]
    NoEngine(Response),
    #[error("the engine ECU answered, but none of its live signals could be read")]
    NoSignals,
    /// For example because the ignition was turned off, or the adapter was reset.
    #[error("no usable reply to the last {0} requests")]
    Lost(u32),
    #[error(transparent)]
    Command(#[from] CommandError),
}

/// What happened, in order. Times are on the monotonic clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A reply that passed all checks.
    Sample { request: ReadRequest, reply: Reply },
    /// A reply that didn't. Not a reading.
    Rejected {
        request: ReadRequest,
        reply: Reply,
        problem: Problem,
    },
    Timeout {
        request: ReadRequest,
        sent: Instant,
        partial: String,
    },
    /// The reply to an earlier request that timed out. Not a reading.
    Late(LateReply),
    /// Which car this is. Reported once per session, before anything but the replies to the
    /// VIN request itself. `None` if it couldn't be read, which doesn't end the session.
    Vehicle { vin: Option<String> },
    /// This combined request never worked, so its signals are now requested one by one.
    Split { request: ReadRequest },
}

/// The time, and waiting. Replaced in tests.
pub trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&self, duration: Duration);
}

#[derive(Debug, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// A running session. Dropping it restores the adapter's addressing, as far as possible;
/// [`Poller::finish`] does the same and reports errors.
pub struct Poller<'a, T: Transport, F: FnMut(Event), C: Clock = SystemClock> {
    elm: &'a mut Elm<T>,
    on_event: F,
    clock: C,
    pacer: Pacer,
    support: Support,
    /// Bytes of data per live signal, as seen in this car's replies to single requests.
    lengths: BTreeMap<u8, usize>,
    jobs: Vec<Job>,
    /// Requests to send once, when nothing else is due.
    once: VecDeque<ReadRequest>,
    /// Failures since the last sample.
    failures: u32,
    /// The adapter may be set to talk to the engine ECU only.
    addressed: bool,
}

impl<'a, T: Transport, F: FnMut(Event)> Poller<'a, T, F> {
    /// Reset the adapter, connect to the engine ECU and prepare the schedule.
    ///
    /// Reports the replies this takes as events too: they are needed later to split
    /// combined replies. Takes about 15 seconds at the highest rate.
    pub fn start(elm: &'a mut Elm<T>, config: &PollConfig, on_event: F) -> Result<Self, PollError> {
        Self::start_with_clock(elm, config, on_event, SystemClock)
    }
}

impl<'a, T: Transport, F: FnMut(Event), C: Clock> Poller<'a, T, F, C> {
    pub fn start_with_clock(
        elm: &'a mut Elm<T>,
        config: &PollConfig,
        on_event: F,
        clock: C,
    ) -> Result<Self, PollError> {
        config.validate()?;
        let pacer = Pacer::new(config.max_requests_per_second, clock.now());
        // From here on, an error drops the poller, which restores the addressing.
        let mut poller = Self {
            elm,
            on_event,
            clock,
            pacer,
            support: Support::default(),
            lengths: BTreeMap::new(),
            jobs: Vec::new(),
            once: VecDeque::new(),
            failures: 0,
            addressed: false,
        };
        poller.connect()?;
        poller.identify_car()?;
        poller.discover()?;
        poller.schedule(config);
        Ok(poller)
    }

    /// What the engine ECU said it supports.
    pub fn support(&self) -> &Support {
        &self.support
    }

    /// Wait until the next request may be sent and is due, send it and report what
    /// happened. A reply that is missing or unusable is an event, not an error.
    pub fn step(&mut self) -> Result<(), PollError> {
        self.check_alive()?;
        let next = (0..self.jobs.len()).min_by_key(|&i| self.jobs[i].due);
        let next = next.expect("codes are always scheduled");
        let due = self.jobs[next].due;

        if due > self.pacer.not_before.max(self.clock.now())
            && let Some(request) = self.once.pop_front()
        {
            return self.send_once(&request);
        }

        self.sleep_until(due);
        let request = self.jobs[next].request.clone();
        let good = matches!(self.request(&request)?, Outcome::Good { .. });
        let now = self.clock.now();
        let interval = self.jobs[next].interval.mul_f64(self.stretch());
        let job = &mut self.jobs[next];
        // Missed turns are skipped, not caught up on.
        job.due = (job.due + interval).max(now);
        job.worked |= good;
        if !job.worked {
            job.failures += 1;
            if job.failures >= COMBINED_ATTEMPTS && job.signals().len() > 1 {
                self.split(next);
            }
        }
        Ok(())
    }

    /// End the session and restore the adapter's addressing.
    pub fn finish(mut self) -> Result<(), CommandError> {
        for command in RESTORE_ADDRESSING {
            self.elm.expect_ok(command)?;
        }
        self.addressed = false;
        Ok(())
    }

    fn connect(&mut self) -> Result<(), PollError> {
        self.elm.init()?;
        // That was a restart too. Only later ones matter.
        self.elm.take_restarted();
        self.elm.expect_ok("ATH1")?;
        self.elm.expect_ok("ATSP0")?;
        // Sent to all ECUs: the adapter uses it to find the protocol.
        let first = ReadRequest::item(Service::LiveData, 0x00);
        let (called, now) = (Instant::now(), self.clock.now());
        let reply = self.elm.exchange(first.as_str())?;
        self.pacer.answered(now + (reply.timing.sent - called));
        let reply = Response::parse(first.as_str(), &reply.text);
        let engine_answered = matches!(&reply, Response::Text(lines)
            if lines.iter().any(|l| l.split_whitespace().next() == Some(ENGINE)));
        if !engine_answered {
            return Err(PollError::NoEngine(reply));
        }
        self.addressed = true;
        for command in ADDRESS_ENGINE {
            self.elm.expect_ok(command)?;
        }
        Ok(())
    }

    /// Read the VIN, so that whoever stores the samples knows which car they belong to.
    fn identify_car(&mut self) -> Result<(), PollError> {
        let request = ReadRequest::item(Service::VehicleInfo, VIN);
        let mut vin = None;
        for _attempt in 0..2 {
            if let Outcome::Good { payload, .. } = self.request(&request)? {
                // After the mode, the item and the number of VINs.
                vin = Some(String::from_utf8_lossy(&payload[3..]).into_owned());
                break;
            }
        }
        (self.on_event)(Event::Vehicle { vin });
        Ok(())
    }

    /// Learn what the engine ECU supports, and each live signal's length.
    fn discover(&mut self) -> Result<(), PollError> {
        let mut support = Support::default();
        for service in [Service::LiveData, Service::FreezeFrame, Service::Monitors] {
            support.discover(service, |request| {
                self.check_alive()?;
                Ok::<_, PollError>(match self.request(request)? {
                    Outcome::Good { response, .. } => Some(response),
                    Outcome::NoData => Some(Response::NoData),
                    Outcome::Failed => None,
                })
            })?;
        }
        self.support = support;

        for pid in self.support.ids_of(Service::LiveData, ENGINE) {
            let request = ReadRequest::item(Service::LiveData, pid);
            for _attempt in 0..2 {
                self.check_alive()?;
                if let Outcome::Good { payload, .. } = self.request(&request)? {
                    self.lengths.insert(pid, payload.len() - 2);
                    break;
                }
            }
        }
        if self.lengths.is_empty() {
            return Err(PollError::NoSignals);
        }
        Ok(())
    }

    fn schedule(&mut self, config: &PollConfig) {
        let listed = self.support.ids_of(Service::LiveData, ENGINE);
        // The odometer was read once with the others. That is enough for a drive.
        let (known, unknown): (Vec<u8>, Vec<u8>) = listed
            .into_iter()
            .filter(|&pid| pid != ODOMETER)
            .partition(|pid| self.lengths.contains_key(pid));
        let fast: Vec<u8> = FAST.into_iter().filter(|p| known.contains(p)).collect();
        let slow: Vec<u8> = known.into_iter().filter(|p| !FAST.contains(p)).collect();
        let combined = |pids: &[u8]| -> Vec<ReadRequest> {
            let chunks = pids.chunks(MAX_COMBINED);
            chunks.filter_map(ReadRequest::live_data).collect()
        };
        self.add_jobs(combined(&fast), config.fast_interval);
        self.add_jobs(combined(&slow), config.slow_interval);

        let monitors = self.support.ids_of(Service::Monitors, ENGINE);
        let misfires = monitors.into_iter().filter(|id| MISFIRES.contains(id));
        let misfires = misfires.map(|id| ReadRequest::item(Service::Monitors, id));
        self.add_jobs(misfires.collect(), config.misfire_interval);

        let mut rare = vec![ReadRequest::stored_codes(), ReadRequest::pending_codes()];
        // Listed, but gave no usable reply. Without a length they can't be combined.
        let unknown = unknown.into_iter();
        rare.extend(unknown.map(|pid| ReadRequest::item(Service::LiveData, pid)));
        self.add_jobs(rare, config.codes_interval);

        let service = Service::FreezeFrame;
        self.once
            .push_back(ReadRequest::item(service, FREEZE_FRAME_CODE));
    }

    /// Schedule `requests`, spread evenly over the interval.
    fn add_jobs(&mut self, requests: Vec<ReadRequest>, interval: Duration) {
        let now = self.clock.now();
        let count = requests.len() as f64;
        for (i, request) in requests.into_iter().enumerate() {
            self.jobs.push(Job {
                request,
                interval,
                due: now + interval.mul_f64(i as f64 / count),
                worked: false,
                failures: 0,
            });
        }
    }

    /// Factor for all intervals that keeps the schedule within its share of the rate.
    fn stretch(&self) -> f64 {
        let per_second: f64 = self
            .jobs
            .iter()
            .map(|j| j.interval.as_secs_f64().recip())
            .sum();
        (per_second * self.pacer.min_pause.as_secs_f64() / SCHEDULE_SHARE).max(1.0)
    }

    /// Replace a combined job with one per signal.
    fn split(&mut self, index: usize) {
        let job = self.jobs.swap_remove(index);
        let singles = job.signals().into_iter();
        let singles = singles.map(|pid| ReadRequest::item(Service::LiveData, pid));
        self.add_jobs(singles.collect(), job.interval);
        (self.on_event)(Event::Split {
            request: job.request,
        });
    }

    /// Send a one-time request: the freeze frame's code, or its data if there is any.
    fn send_once(&mut self, request: &ReadRequest) -> Result<(), PollError> {
        let service = Service::FreezeFrame;
        let outcome = self.request(request)?;
        if *request != ReadRequest::item(service, FREEZE_FRAME_CODE) {
            return Ok(());
        }
        let none_stored = matches!(&outcome, Outcome::Good { response, .. }
            if self.support.no_freeze_frame(response));
        if !none_stored {
            let ids = self.support.ids_of(service, ENGINE).into_iter();
            let ids = ids.filter(|&id| id != FREEZE_FRAME_CODE);
            self.once
                .extend(ids.map(|id| ReadRequest::item(service, id)));
        }
        Ok(())
    }

    fn check_alive(&self) -> Result<(), PollError> {
        if self.failures >= MAX_FAILURES {
            return Err(PollError::Lost(self.failures));
        }
        Ok(())
    }

    fn sleep_until(&self, at: Instant) {
        let wait = at.saturating_duration_since(self.clock.now());
        if !wait.is_zero() {
            self.clock.sleep(wait);
        }
    }

    /// Send one request to the engine ECU as soon as the rate allows, check the reply and
    /// report it. The only way requests are sent once the engine ECU is addressed.
    fn request(&mut self, request: &ReadRequest) -> Result<Outcome, PollError> {
        let recovered = self.elm.recover();
        if let Some(late) = self.elm.take_late_reply() {
            (self.on_event)(Event::Late(late));
        }
        recovered?;
        // The adapter's settings are gone then, so requests would go to all ECUs.
        if self.elm.take_restarted() {
            self.failures = MAX_FAILURES;
        }
        self.check_alive()?;

        self.sleep_until(self.pacer.not_before);
        // The command is written a little later than this. The delay is measured in real
        // time and added to `now`, which may be simulated.
        let (called, now) = (Instant::now(), self.clock.now());
        let mut sent = now;
        let (event, outcome) = match self.elm.exchange(request.as_str()) {
            Ok(reply) => {
                sent = now + (reply.timing.sent - called);
                let request = request.clone();
                let response = Response::parse(request.as_str(), &reply.text);
                match read(&request, &response, &self.lengths) {
                    Ok(payload) => (
                        Event::Sample { request, reply },
                        Outcome::Good { response, payload },
                    ),
                    Err(problem) => {
                        let outcome = match problem {
                            Problem::NoData => Outcome::NoData,
                            _ => Outcome::Failed,
                        };
                        let event = Event::Rejected {
                            request,
                            reply,
                            problem,
                        };
                        (event, outcome)
                    }
                }
            }
            Err(CommandError::Timeout { partial, .. }) => {
                let event = Event::Timeout {
                    request: request.clone(),
                    sent: called,
                    partial,
                };
                (event, Outcome::Failed)
            }
            Err(e) => return Err(e.into()),
        };
        if matches!(outcome, Outcome::Good { .. }) {
            self.failures = 0;
            self.pacer.answered(sent);
        } else {
            self.failures += 1;
            self.pacer.failed(self.clock.now());
        }
        (self.on_event)(event);
        Ok(outcome)
    }
}

impl<T: Transport, F: FnMut(Event), C: Clock> Drop for Poller<'_, T, F, C> {
    fn drop(&mut self) {
        if self.addressed {
            self.elm.restore_addressing_after_error();
        }
    }
}

enum Outcome {
    Good {
        response: Response,
        payload: Vec<u8>,
    },
    NoData,
    Failed,
}

struct Job {
    request: ReadRequest,
    interval: Duration,
    due: Instant,
    /// Has had a usable reply.
    worked: bool,
    /// Failures before it first worked.
    failures: u32,
}

impl Job {
    /// The live signals it asks for.
    fn signals(&self) -> Vec<u8> {
        match self.request.bytes().split_first() {
            Some((0x01, pids)) => pids.to_vec(),
            _ => Vec::new(),
        }
    }
}

/// Decides when the next request may be sent.
struct Pacer {
    /// At the highest rate.
    min_pause: Duration,
    /// Doubles with every failure and halves with every usable reply.
    pause: Duration,
    not_before: Instant,
}

impl Pacer {
    fn new(per_second: f64, now: Instant) -> Self {
        let min_pause = Duration::from_secs_f64(per_second.recip());
        Self {
            min_pause,
            pause: min_pause,
            not_before: now,
        }
    }

    fn answered(&mut self, sent: Instant) {
        self.pause = (self.pause / 2).max(self.min_pause);
        self.not_before = sent + self.pause;
    }

    /// Counted from the end of the failure, since a timeout alone is longer than most pauses.
    fn failed(&mut self, now: Instant) {
        self.pause = (self.pause * 2).min(MAX_PAUSE.max(self.min_pause));
        self.not_before = now + self.pause;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slows_down_after_failures_and_recovers() {
        let now = Instant::now();
        let mut pacer = Pacer::new(5.0, now);
        let pauses: Vec<u128> = (0..6)
            .map(|_| {
                pacer.failed(now);
                (pacer.not_before - now).as_millis()
            })
            .collect();
        assert_eq!(pauses, [400, 800, 1600, 3200, 5000, 5000]);
        for _ in 0..10 {
            pacer.answered(now);
        }
        assert_eq!(pacer.not_before - now, Duration::from_millis(200));
    }

    #[test]
    fn settings_have_limits() {
        assert!(PollConfig::default().validate().is_ok());
        for rate in [0.0, -1.0, 5.1, f64::NAN, f64::INFINITY] {
            let config = PollConfig {
                max_requests_per_second: rate,
                ..PollConfig::default()
            };
            assert!(config.validate().is_err(), "{rate}");
        }
        for interval in [Duration::ZERO, Duration::MAX] {
            let config = PollConfig {
                slow_interval: interval,
                ..PollConfig::default()
            };
            assert!(config.validate().is_err(), "{interval:?}");
        }
    }
}
