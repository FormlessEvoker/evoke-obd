//! The loop around polling sessions, with simulated cars and a real log folder.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use evoke_obd::adapter::Elm;
use evoke_obd::poll::{Clock, PollConfig};
use evoke_obd_logger::log::Log;
use evoke_obd_logger::run::Run;
use evoke_obd_logger::sessions;
use evoke_obd_logger::watchdog::Progress;
use evoke_obd_logger::writer::Writer;
use serde_json::Value;

#[path = "../../tests/common/mod.rs"]
mod common;
use common::Car;

/// Real time, except that waiting takes none. Asks to stop after a while.
#[derive(Clone)]
struct SkippingClock {
    skipped: Rc<Cell<Duration>>,
    stop_after: Duration,
    stop: Arc<AtomicBool>,
}

impl Clock for SkippingClock {
    fn now(&self) -> Instant {
        Instant::now() + self.skipped.get()
    }
    fn sleep(&self, duration: Duration) {
        self.skipped.set(self.skipped.get() + duration);
        if self.skipped.get() >= self.stop_after {
            self.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Run for `seconds`. `open` gets the number of the attempt, from 0. Returns how long after
/// the start each attempt was, and what finishing the log returned.
fn run(
    dir: &Path,
    seconds: u64,
    open: impl Fn(usize) -> Result<Car, String>,
) -> (Vec<Duration>, std::io::Result<()>) {
    let stop = Arc::new(AtomicBool::new(false));
    let clock = SkippingClock {
        skipped: Rc::default(),
        stop_after: Duration::from_secs(seconds),
        stop: Arc::clone(&stop),
    };
    let config = PollConfig::default();
    let log = Log::new(dir, Run::start((&config).into()));
    let writer = Writer::start(log, None, None).unwrap();
    let attempts = RefCell::new(Vec::new());
    let open = || {
        let n = attempts.borrow().len();
        attempts.borrow_mut().push(clock.skipped.get());
        Ok(Elm::new(open(n)?).with_timeout(Duration::from_millis(20)))
    };
    sessions::run(open, &config, &clock, &writer, &stop, &Progress::default());
    (attempts.into_inner(), writer.finish())
}

fn car() -> Car {
    let mut car = Car::new(&["capture_first_vehicle_freeze_frame"]);
    car.combines = true;
    car.replies.insert("ATI".into(), "ELM327 v1.4b\r\r".into());
    car
}

/// The lines of the only log in `dir`.
fn only_log(dir: &Path) -> Vec<Value> {
    let paths = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
    let logs: Vec<_> = paths
        .filter(|p| p.extension().is_some_and(|e| e == "ldjson"))
        .collect();
    assert_eq!(logs.len(), 1, "{logs:?}");
    let text = fs::read_to_string(&logs[0]).unwrap();
    let lines = text.lines().map(|l| serde_json::from_str(l).unwrap());
    lines.collect()
}

/// The records about sessions, as `type session`, with the error if there is one.
fn outline(lines: &[Value]) -> Vec<String> {
    let of_interest = |l: &&Value| {
        let kinds = ["session_start", "session_end", "error"];
        kinds.contains(&l["type"].as_str().unwrap())
    };
    let show = |l: &Value| {
        let text = |key| l[key].as_str().unwrap_or_default().to_string();
        let parts = [
            text("type"),
            l["session"].to_string(),
            text("error"),
            text("message"),
        ];
        let parts: Vec<_> = parts.into_iter().filter(|p| !p.is_empty()).collect();
        parts.join(" ")
    };
    lines.iter().filter(of_interest).map(show).collect()
}

fn samples(lines: &[Value], session: u32) -> usize {
    let sample = |l: &&Value| l["type"] == "sample" && l["session"] == session;
    lines.iter().filter(sample).count()
}

#[test]
fn logs_until_told_to_stop() {
    let dir = tempfile::tempdir().unwrap();
    let (attempts, result) = run(dir.path(), 60, |_| Ok(car()));
    result.unwrap();
    assert_eq!(attempts.len(), 1);
    let lines = only_log(dir.path());
    assert_eq!(lines[0]["vin"], "TESTCAR0000000001");
    assert_eq!(lines[0]["adapter"]["elm_id"], "ELM327 v1.4b");
    assert_eq!(outline(&lines), ["session_start 1", "session_end 1"]);
    assert!(samples(&lines, 1) > 100);
}

#[test]
fn carries_on_after_losing_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let (attempts, result) = run(dir.path(), 120, |n| match n {
        0 => {
            let mut car = car();
            car.drops_on = Some("07");
            Ok(car)
        }
        1 => Err("no such port".into()),
        _ => Ok(car()),
    });
    result.unwrap();
    assert_eq!(attempts.len(), 3);
    let lines = only_log(dir.path());
    let expected = [
        "session_start 1",
        "session_end 1 I/O error: link dropped",
        "error null no such port",
        "session_start 2",
        "session_end 2",
    ];
    assert_eq!(outline(&lines), expected);
    assert!(samples(&lines, 2) > 100);
}

#[test]
fn waits_for_an_adapter_that_does_not_answer_and_a_car_that_is_off() {
    let dir = tempfile::tempdir().unwrap();
    let (_, result) = run(dir.path(), 120, |n| {
        let mut car = car();
        match n {
            0 => drop(car.silent.insert("ATI", 1)),
            1 => drop(car.replies.insert("0100".into(), "NO DATA\r\r".into())),
            _ => {}
        }
        Ok(car)
    });
    result.unwrap();
    let lines = only_log(dir.path());
    let outline = outline(&lines);
    assert!(outline[0].starts_with("error null setting up the adapter: no prompt"));
    assert_eq!(outline[1], "session_start 1");
    assert!(outline[2].starts_with("session_end 1 the engine ECU didn't answer"));
    assert_eq!(outline[3..], ["session_start 2", "session_end 2"]);
}

#[test]
fn waits_longer_while_nothing_works() {
    let dir = tempfile::tempdir().unwrap();
    // The fifth attempt works for a while.
    let (attempts, result) = run(dir.path(), 200, |n| {
        let mut car = car();
        car.drops_on = Some("07");
        if n == 4 {
            Ok(car)
        } else {
            Err("no such port".into())
        }
    });
    result.unwrap();
    let waits: Vec<_> = attempts
        .windows(2)
        .map(|w| (w[1] - w[0]).as_secs_f64().round() as u64)
        .collect();
    assert_eq!(waits[..4], [2, 4, 8, 10]);
    // The next one took the session's time as well.
    assert_eq!(waits[5..8], [4, 8, 10]);
}

#[test]
fn stops_if_the_log_cannot_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let not_a_folder = dir.path().join("file");
    fs::write(&not_a_folder, "").unwrap();
    // Without the failure this would go on for a simulated day.
    let (attempts, result) = run(&not_a_folder, 24 * 60 * 60, |_| Ok(car()));
    assert!(result.is_err());
    assert_eq!(attempts.len(), 1);
}
