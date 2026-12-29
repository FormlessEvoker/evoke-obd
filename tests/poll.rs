//! Polling sessions against a simulated car, with simulated time.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::rc::Rc;
use std::time::{Duration, Instant};

use evoke_obd::adapter::{CommandError, Elm};
use evoke_obd::poll::{Clock, Event, PollConfig, PollError, Poller, Problem};
use evoke_obd::support::Service;
use evoke_obd::transport::Transport;

mod common;
use common::Car;

/// Time passes only while the session waits.
struct TestClock {
    start: Instant,
    elapsed: Cell<Duration>,
}

impl TestClock {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            elapsed: Cell::default(),
        }
    }
}

impl Clock for &TestClock {
    fn now(&self) -> Instant {
        self.start + self.elapsed.get()
    }
    fn sleep(&self, duration: Duration) {
        self.elapsed.set(self.elapsed.get() + duration);
    }
}

/// What a session reported, and when.
struct Log {
    /// When the schedule started, after the setup.
    started: Duration,
    events: Vec<(Duration, Event)>,
    result: Result<(), PollError>,
    sent: Vec<String>,
}

impl Log {
    /// When each request was sent, for all events that are about one.
    fn requests(&self) -> Vec<(Duration, String)> {
        let of = |e: &Event| match e {
            Event::Sample { request, .. }
            | Event::Rejected { request, .. }
            | Event::Timeout { request, .. } => Some(request.to_string()),
            Event::Late(_) | Event::Vehicle { .. } | Event::Split { .. } => None,
        };
        let requests = self.events.iter().filter_map(|(at, e)| Some((*at, of(e)?)));
        requests.collect()
    }

    /// How often each request was sent once the schedule had started.
    fn counts(&self) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        for (at, request) in self.requests() {
            if at > self.started {
                *counts.entry(request).or_default() += 1;
            }
        }
        counts
    }

    fn all_samples(&self) -> bool {
        let sample =
            |(_, e): &(_, Event)| matches!(e, Event::Sample { .. } | Event::Vehicle { .. });
        self.events.iter().all(sample)
    }

    fn splits(&self) -> usize {
        let split = |(_, e): &&(_, Event)| matches!(e, Event::Split { .. });
        self.events.iter().filter(split).count()
    }

    fn assert_addressing_restored(&self) {
        let end = &self.sent[self.sent.len() - 2..];
        assert_eq!(end, ["ATAR", "ATSH 7DF"]);
    }

    /// No two requests closer together than `pause`.
    fn assert_never_faster_than(&self, pause: Duration) {
        for pair in self.requests().windows(2) {
            let gap = pair[1].0 - pair[0].0;
            assert!(gap >= pause, "{gap:?} between {pair:?}");
        }
    }
}

/// Poll for `seconds` after the setup.
fn poll(car: Car, config: &PollConfig, seconds: u64) -> Log {
    let clock = TestClock::new();
    let events = RefCell::new(Vec::new());
    let mut elm = Elm::new(car).with_timeout(Duration::from_millis(20));
    let mut started = Duration::ZERO;
    let on_event = |e| events.borrow_mut().push((clock.elapsed.get(), e));
    let result =
        Poller::start_with_clock(&mut elm, config, on_event, &clock).and_then(|mut poller| {
            started = clock.elapsed.get();
            while clock.elapsed.get() < started + Duration::from_secs(seconds) {
                poller.step()?;
            }
            poller.finish()?;
            Ok(())
        });
    Log {
        started,
        events: events.into_inner(),
        result,
        sent: elm.into_transport().sent,
    }
}

fn first_car() -> Car {
    let mut car = Car::new(&["capture_first_vehicle_freeze_frame"]);
    car.combines = true;
    car
}

fn second_car() -> Car {
    let mut car = Car::new(&["capture_second_vehicle_everything"]);
    car.combines = true;
    car
}

const FAST: &str = "010C040D0B1011";
const MAX_RATE: Duration = Duration::from_millis(200);

#[test]
fn polls_the_first_car_on_schedule() {
    let log = poll(first_car(), &PollConfig::default(), 120);
    log.result.as_ref().unwrap();
    assert!(log.all_samples());
    log.assert_addressing_restored();
    log.assert_never_faster_than(MAX_RATE);
    assert!(log.started < Duration::from_secs(20), "{:?}", log.started);

    let counts = log.counts();
    let about = |request: &str, expected: usize| {
        let n = counts.get(request).copied().unwrap_or(0);
        assert!(n.abs_diff(expected) <= 1, "{request}: {n}");
    };
    about(FAST, 120);
    for cylinder in ["06A2", "06A3", "06A4", "06A5"] {
        about(cylinder, 12);
    }
    about("03", 2);
    about("07", 2);
    // All other signals, combined.
    let slow: Vec<_> = counts
        .iter()
        .filter(|(r, _)| r.starts_with("01") && *r != FAST)
        .collect();
    assert_eq!(slow.len(), 36_usize.div_ceil(6), "{slow:?}");
    assert!(slow.iter().all(|(_, n)| n.abs_diff(24) <= 1), "{slow:?}");
    // The freeze frame, once.
    let frame: Vec<_> = counts.iter().filter(|(r, _)| r.starts_with("02")).collect();
    assert_eq!(frame.len(), 35);
    assert!(frame.iter().all(|(_, n)| **n == 1), "{frame:?}");
}

#[test]
fn says_which_car_it_is_before_anything_else() {
    let log = poll(first_car(), &PollConfig::default(), 1);
    let vin = Some("TESTCAR0000000001".to_string());
    assert!(matches!(&log.events[0].1, Event::Sample { request, .. }
        if request.as_str() == "0902"));
    assert_eq!(log.events[1].1, Event::Vehicle { vin });
}

#[test]
fn a_car_without_a_vin_is_polled_anyway() {
    let mut car = first_car();
    car.replies.remove("0902");
    let log = poll(car, &PollConfig::default(), 10);
    log.result.as_ref().unwrap();
    let vehicle = |(_, e): &&(_, Event)| matches!(e, Event::Vehicle { .. });
    let vehicles: Vec<_> = log.events.iter().filter(vehicle).collect();
    assert_eq!(vehicles.len(), 1);
    assert_eq!(vehicles[0].1, Event::Vehicle { vin: None });
    assert_eq!(log.requests().iter().filter(|r| r.1 == "0902").count(), 2);
    assert!(log.counts().contains_key(FAST));
}

#[test]
fn adapts_to_the_second_car() {
    let log = poll(second_car(), &PollConfig::default(), 60);
    log.result.as_ref().unwrap();
    let counts = log.counts();
    // No intake pressure signal, and six cylinders.
    assert!(counts["010C040D1011"] >= 59);
    assert!(counts.contains_key("06A7") && !counts.contains_key("06A8"));
    // There is no freeze frame, so its data isn't requested.
    assert_eq!(counts["020200"], 1);
    assert!(!counts.contains_key("020C00"));
}

#[test]
fn sends_only_reads() {
    for car in [first_car(), second_car()] {
        let log = poll(car, &PollConfig::default(), 60);
        for command in &log.sent {
            let known = ["01", "02", "03", "06", "07", "AT"];
            let known = known.contains(&&command[..2]) || command == "0902";
            assert!(known, "{command}");
        }
    }
}

#[test]
fn asks_one_by_one_if_the_car_cannot_combine() {
    let mut car = first_car();
    car.combines = false;
    // Recorded, but this car is meant to refuse them.
    car.replies
        .retain(|r, _| !(r.starts_with("01") && r.len() > 4));
    let log = poll(car, &PollConfig::default(), 120);
    log.result.as_ref().unwrap();
    assert_eq!(log.splits(), 7);
    log.assert_never_faster_than(MAX_RATE);
    // More than the rate allows, so everything is asked for less often, fast signals still
    // more often than slow ones, and nothing is left out.
    let counts = log.counts();
    let (rpm, coolant) = (counts["010C"], counts["0105"]);
    assert!((25..60).contains(&rpm), "{rpm}");
    assert!((4..12).contains(&coolant), "{coolant}");
    for request in ["0168", "06A5", "03", "07", "026800"] {
        assert!(counts.contains_key(request), "{request}: {counts:?}");
    }
}

#[test]
fn a_lower_rate_is_respected() {
    let config = PollConfig {
        max_requests_per_second: 1.0,
        ..PollConfig::default()
    };
    let log = poll(first_car(), &config, 300);
    log.result.as_ref().unwrap();
    log.assert_never_faster_than(Duration::from_secs(1));
    let counts = log.counts();
    for request in ["03", "06A5", "026800"] {
        assert!(counts.contains_key(request), "{request}: {counts:?}");
    }
}

#[test]
fn a_timeout_is_a_gap_and_does_not_split_a_request_that_works() {
    let clock = TestClock::new();
    let events = RefCell::new(Vec::new());
    let mut car = first_car();
    // The setup doesn't send it, so this is the first one on the schedule.
    car.silent.insert(FAST, 1);
    let mut elm = Elm::new(car).with_timeout(Duration::from_millis(20));
    let on_event = |e| events.borrow_mut().push(e);
    let mut poller =
        Poller::start_with_clock(&mut elm, &PollConfig::default(), on_event, &clock).unwrap();
    events.borrow_mut().clear();
    for _ in 0..60 {
        poller.step().unwrap();
    }
    poller.finish().unwrap();
    let events = events.into_inner();
    let timeouts = events.iter().filter(|e| matches!(e, Event::Timeout { .. }));
    assert_eq!(timeouts.count(), 1);
    let others = |e: &&Event| !matches!(e, Event::Timeout { .. });
    let good = |e: &Event| matches!(e, Event::Sample { .. });
    assert!(events.iter().filter(others).all(good));
}

#[test]
fn a_signal_that_cannot_be_learned_is_asked_for_alone() {
    let mut car = first_car();
    car.replies
        .insert("0105".into(), "7E8 03 41 0D 47 \r\r".into());
    let log = poll(car, &PollConfig::default(), 120);
    log.result.as_ref().unwrap();
    let counts = log.counts();
    assert!((1..=3).contains(&counts["0105"]));
    assert!(
        counts
            .keys()
            .all(|r| r.len() <= 4 || !r[2..].contains("05") || r.starts_with("02")),
        "{counts:?}"
    );
    let mismatch = |(_, e): &(_, Event)| {
        matches!(e, Event::Rejected { request, problem: Problem::Mismatch, .. }
            if request.as_str() == "0105")
    };
    assert!(log.events.iter().any(mismatch));
}

#[test]
fn does_not_start_without_the_engine_ecu() {
    let log = poll(
        Car::new(&["capture_first_vehicle_key_off"]),
        &PollConfig::default(),
        1,
    );
    assert!(matches!(log.result, Err(PollError::NoEngine(_))));
    assert!(log.events.is_empty());
    assert_eq!(log.sent.last().unwrap(), "0100");
}

#[test]
fn dropping_the_session_restores_the_addressing() {
    let clock = TestClock::new();
    let mut elm = Elm::new(first_car());
    let mut poller =
        Poller::start_with_clock(&mut elm, &PollConfig::default(), |_| {}, &clock).unwrap();
    poller.step().unwrap();
    drop(poller);
    let sent = elm.into_transport().sent;
    assert_eq!(sent[sent.len() - 2..], ["ATAR", "ATSH 7DF"]);
}

#[test]
fn gives_up_when_the_engine_ecu_goes_silent() {
    let mut car = first_car();
    car.asleep_after = Some("06A2");
    let log = poll(car, &PollConfig::default(), 600);
    assert!(
        matches!(log.result, Err(PollError::Lost(10))),
        "{:?}",
        log.result
    );
    log.assert_addressing_restored();
    // Slower and slower, but it doesn't take long.
    let requests = log.requests();
    let last: Vec<_> = requests[requests.len() - 10..]
        .iter()
        .map(|r| r.0)
        .collect();
    assert!(last[9] - last[8] >= Duration::from_secs(5), "{last:?}");
    assert!(last[9] - last[0] < Duration::from_secs(60), "{last:?}");
}

#[test]
fn an_adapter_restart_ends_the_session() {
    let mut car = first_car();
    car.replies.insert("06A2".into(), "\rLV RESET\r\r".into());
    let log = poll(car, &PollConfig::default(), 60);
    assert!(matches!(log.result, Err(PollError::Lost(_))));
    let (_, last) = log.requests().pop().unwrap();
    assert_eq!(last, "06A2");
}

/// The session ended, and `after` it only sent `requests` more to the car.
fn assert_ended_after(log: &Log, after: &str, requests: usize) {
    assert!(
        matches!(log.result, Err(PollError::Lost(_))),
        "{:?}",
        log.result
    );
    let at = log.sent.iter().position(|c| c == after).unwrap();
    let sent = &log.sent[at + 1..];
    let count = sent.iter().filter(|c| !c.starts_with("AT")).count();
    assert_eq!(count, requests, "{sent:?}");
    log.assert_addressing_restored();
}

#[test]
fn nothing_is_asked_after_a_restart_reported_late() {
    for parts in [
        ["LV RESET\r", "", ">"],
        ["", "LV RESET\r\r>", ""],
        ["LV RE", "SET\r\r>", ""],
        ["", "", "LV RESET\r\r>"],
        ["LV RE", "", "SET\r\r>"],
        // After the reply.
        ["", "NO DATA\r\r>LV RESET\r\r>", ""],
        // Not reported, but echo is on again.
        ["06A2\rSEARCHING...", "", ">"],
        ["06", "A2\rNO DATA\r\r>", ""],
        ["06", "", "A2\rSTOPPED\r\r>"],
    ] {
        let mut car = first_car();
        car.delayed = Some(("06A2", parts));
        let log = poll(car, &PollConfig::default(), 60);
        assert_ended_after(&log, "06A2", 0);
        let late = |(_, e): &(_, Event)| matches!(e, Event::Late(_));
        assert_eq!(
            log.events.iter().any(late),
            !parts[1].is_empty(),
            "{parts:?}"
        );
    }
}

#[test]
fn nothing_is_asked_after_a_restart_reported_behind_a_reply() {
    let mut car = first_car();
    *car.replies.get_mut("06A2").unwrap() += ">LV RESET\r\r";
    let log = poll(car, &PollConfig::default(), 60);
    assert_ended_after(&log, "06A2", 0);
    assert!(log.all_samples());
}

#[test]
fn an_unnoticed_restart_ends_the_session_at_the_next_echo() {
    // Of the next request, which can't be avoided.
    let mut car = first_car();
    car.restarts_after = Some("06A2");
    assert_ended_after(&poll(car, &PollConfig::default(), 60), "06A2", 1);

    // Of the command that checks whether the adapter is back in step.
    let mut car = first_car();
    car.restarts_after = Some("06A2");
    car.silent.insert("06A2", 1);
    assert_ended_after(&poll(car, &PollConfig::default(), 60), "06A2", 0);

    // Of the last command of the setup.
    let mut car = first_car();
    car.restarts_after = Some("ATSH 7E0");
    assert_ended_after(&poll(car, &PollConfig::default(), 60), "ATSH 7E0", 0);
}

/// Real time, except that waiting for the next request takes none.
#[derive(Clone, Default)]
struct SkippingClock(Rc<Cell<Duration>>);

impl Clock for SkippingClock {
    fn now(&self) -> Instant {
        Instant::now() + self.0.get()
    }
    fn sleep(&self, duration: Duration) {
        self.0.set(self.0.get() + duration);
    }
}

/// Every other time, clearing the input takes a while.
struct SlowToClear {
    car: Car,
    clock: SkippingClock,
    clears: usize,
    /// When each request to the car was written.
    written: Vec<(Instant, String)>,
}

const SLOW_CLEAR: Duration = Duration::from_millis(40);

impl Transport for SlowToClear {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        if data.starts_with(b"0") {
            let command = String::from_utf8_lossy(data).trim().to_string();
            self.written.push((self.clock.now(), command));
        }
        self.car.write_all(data)
    }
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.car.read(buf)
    }
    fn clear_input(&mut self) -> io::Result<()> {
        self.clears += 1;
        // Includes the first request, the eighth command. The second request is the eleventh.
        if self.clears.is_multiple_of(2) {
            std::thread::sleep(SLOW_CLEAR);
        }
        self.car.clear_input()
    }
}

#[test]
fn the_rate_holds_where_requests_are_written() {
    let clock = SkippingClock::default();
    let mut elm = Elm::new(SlowToClear {
        car: first_car(),
        clock: clock.clone(),
        clears: 0,
        written: Vec::new(),
    });
    let mut poller =
        Poller::start_with_clock(&mut elm, &PollConfig::default(), |_| {}, clock).unwrap();
    for _ in 0..10 {
        poller.step().unwrap();
    }
    poller.finish().unwrap();
    let written = elm.into_transport().written;
    assert!(written.len() > 50);
    for pair in written.windows(2) {
        let gap = pair[1].0 - pair[0].0;
        // Some tolerance, because the test's timestamps are taken slightly later.
        assert!(gap + SLOW_CLEAR / 2 >= MAX_RATE, "{gap:?} between {pair:?}");
    }
}

#[test]
fn an_io_error_ends_the_session() {
    let mut car = first_car();
    car.drops_on = Some("06A2");
    let log = poll(car, &PollConfig::default(), 60);
    assert!(matches!(
        log.result,
        Err(PollError::Command(CommandError::Io(_)))
    ));
    log.assert_addressing_restored();
}

#[test]
fn reports_what_the_engine_ecu_supports() {
    let mut elm = Elm::new(first_car());
    let clock = TestClock::new();
    let poller =
        Poller::start_with_clock(&mut elm, &PollConfig::default(), |_| {}, &clock).unwrap();
    assert_eq!(poller.support().ids(Service::LiveData).len(), 42);
    assert!(poller.support().unknown.is_empty());
}
