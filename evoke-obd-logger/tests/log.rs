//! Log files from polling sessions with a simulated car.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use evoke_obd::adapter::{Elm, Reply, Timing};
use evoke_obd::poll::{Clock, Event, PollConfig, Poller};
use evoke_obd::support::{ReadRequest, Service};
use evoke_obd_logger::log::{Log, SYNC_INTERVAL};
use evoke_obd_logger::record::{Adapter, ClockStatus};
use evoke_obd_logger::run::{Now, Run};
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;

#[path = "../../tests/common/mod.rs"]
mod common;
use common::Car;

const VIN: &str = "TESTCAR0000000001";
const OTHER_VIN: &str = "TESTCAR0000000002";

/// Both clocks, moved by hand.
struct Time {
    start: Now,
    passed: Cell<Duration>,
    wall_error: Cell<SignedDuration>,
}

impl Time {
    fn new() -> Self {
        Self {
            start: Now {
                monotonic: Instant::now(),
                wall: "2026-01-02T03:04:05Z".parse::<Timestamp>().unwrap(),
            },
            passed: Cell::default(),
            wall_error: Cell::default(),
        }
    }
    fn pass(&self, seconds: u64) {
        self.passed
            .set(self.passed.get() + Duration::from_secs(seconds));
    }
    fn now(&self) -> Now {
        let passed = SignedDuration::try_from(self.passed.get()).unwrap();
        Now {
            monotonic: self.start.monotonic + self.passed.get(),
            wall: self.start.wall + passed + self.wall_error.get(),
        }
    }
}

impl Clock for &Time {
    fn now(&self) -> Instant {
        Time::now(self).monotonic
    }
    fn sleep(&self, duration: Duration) {
        self.passed.set(self.passed.get() + duration);
    }
}

fn new_log(dir: &Path, time: &Time) -> Log {
    let status = ClockStatus {
        hardware: Some(false),
        network: Some(true),
    };
    let checked = time.now();
    Log::new(dir, new_run(time, move || (status, checked)))
}

fn new_run(time: &Time, check_clock: impl Fn() -> (ClockStatus, Now) + Send + 'static) -> Run {
    Run {
        started: time.start,
        boot_id: Some("3f9a1c22-0000-0000-0000-000000000000".into()),
        uptime_ms: Some(21_000),
        settings: (&PollConfig::default()).into(),
        check_clock: Box::new(check_clock),
    }
}

fn adapter() -> Adapter {
    Adapter {
        elm_id: "ELM327 v1.4b".into(),
        stn_id: None,
    }
}

fn sample(time: &Time) -> Event {
    let sent = time.now().monotonic;
    Event::Sample {
        request: ReadRequest::item(Service::LiveData, 0x0C),
        reply: Reply {
            text: "7E8 04 41 0C 13 51 \r\r".into(),
            timing: Timing {
                sent,
                first_data: Some(sent + Duration::from_millis(11)),
                complete: sent + Duration::from_millis(40),
            },
        },
    }
}

fn vehicle(vin: Option<&str>) -> Event {
    Event::Vehicle {
        vin: vin.map(String::from),
    }
}

/// A session with one sample.
fn short_session(log: &mut Log, time: &Time, vin: Option<&str>) {
    log.start_session(adapter(), time.now()).unwrap();
    log.event(&vehicle(vin), time.now()).unwrap();
    log.event(&sample(time), time.now()).unwrap();
    log.end_session(Some("lost".into()), time.now()).unwrap();
}

/// The names of the logs in `dir`, in order, and their lines.
fn files(dir: &Path) -> Vec<(String, Vec<Value>)> {
    let entries = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
    let mut files: Vec<_> = entries
        .filter(|path| path.extension().is_some_and(|e| e == "ldjson"))
        .map(|path| {
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.ends_with('\n'));
            let lines = text.lines().map(|l| serde_json::from_str(l).unwrap());
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, lines.collect())
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn types(lines: &[Value]) -> Vec<&str> {
    lines.iter().map(|l| l["type"].as_str().unwrap()).collect()
}

#[test]
fn logs_a_polling_session() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let log = RefCell::new(new_log(dir.path(), &time));
    let mut car = Car::new(&["capture_first_vehicle_freeze_frame"]);
    car.combines = true;
    let mut elm = Elm::new(car);

    log.borrow_mut()
        .start_session(adapter(), time.now())
        .unwrap();
    let mut events = 0;
    let on_event = |e: Event| {
        events += 1;
        log.borrow_mut().event(&e, time.now()).unwrap();
    };
    let mut poller =
        Poller::start_with_clock(&mut elm, &PollConfig::default(), on_event, &time).unwrap();
    for _ in 0..60 {
        poller.step().unwrap();
    }
    poller.finish().unwrap();
    log.borrow_mut().end_session(None, time.now()).unwrap();
    log.into_inner().finish(time.now()).unwrap();

    let files = files(dir.path());
    let [(name, lines)] = files.as_slice() else {
        panic!("expected one file: {files:?}");
    };
    assert_eq!(name, "000001_20260102T030405Z_3f9a1c.ldjson");
    let header = &lines[0];
    assert_eq!(header["type"], "header");
    assert_eq!(header["format"], 1);
    assert_eq!(header["vin"], VIN);
    assert_eq!(header["adapter"]["elm_id"], "ELM327 v1.4b");
    assert_eq!(header["run_started"], "2026-01-02T03:04:05.000Z");
    assert_eq!(header["number"], 1);
    assert_eq!(header["uptime_ms"], 21_000);
    let clock = serde_json::json!({
        "checked_ms": 0, "checked_at": "2026-01-02T03:04:05.000Z",
        "hardware": false, "network": true,
    });
    assert_eq!(header["clock"], clock);
    assert_eq!(header["settings"]["slow_interval_s"], 5.0);
    let start = ["header", "session_start", "sample", "vehicle", "sample"];
    assert_eq!(types(&lines[..5]), start);
    assert_eq!(lines[2]["request"], "0902");
    assert_eq!(types(lines).last(), Some(&"session_end"));
    // Everything reported is there, in order.
    assert_eq!(lines.len(), events + 3);
    let times: Vec<_> = lines[1..].iter().map(|l| l["t_ms"].as_u64()).collect();
    assert!(times.is_sorted());
    assert!(lines[1..].iter().all(|l| l["session"] == 1));
}

#[test]
fn a_sample_keeps_the_raw_reply_and_its_times() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    time.pass(2);
    short_session(&mut log, &time, Some(VIN));
    let (_, lines) = &files(dir.path())[0];
    let sample = lines.iter().find(|l| l["type"] == "sample").unwrap();
    let expected = serde_json::json!({
        "t_ms": 2000, "at": "2026-01-02T03:04:07.000Z", "session": 1, "type": "sample",
        "request": "010C", "reply": "7E8 04 41 0C 13 51 \r\r",
        "sent_ms": 2000, "first_data_ms": 2011, "complete_ms": 2040,
    });
    assert_eq!(*sample, expected);
}

#[test]
fn waiting_for_a_car_creates_no_file_and_is_noted_once_there_is_one() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    log.error("no adapter".into(), time.now()).unwrap();
    for _ in 0..150 {
        time.pass(1);
        log.start_session(adapter(), time.now()).unwrap();
        log.end_session(Some("no engine".into()), time.now())
            .unwrap();
    }
    assert!(log.path().is_none() && files(dir.path()).is_empty());

    short_session(&mut log, &time, Some(VIN));
    let (_, lines) = &files(dir.path())[0];
    assert_eq!(types(&lines[..2]), ["header", "dropped"]);
    // 301 records before, and the first two of this session, less the 200 that were kept.
    assert_eq!(lines[1]["count"], 304 - 200);
    let end = ["session_start", "vehicle", "sample", "session_end"];
    assert_eq!(types(&lines[lines.len() - 4..]), end);
}

#[test]
fn a_car_without_a_vin_is_logged() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    short_session(&mut log, &time, None);
    let (_, lines) = &files(dir.path())[0];
    assert!(lines[0].as_object().unwrap().contains_key("vin"));
    assert!(lines[0]["vin"].is_null());
}

#[test]
fn a_file_never_holds_two_vins() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    // The same car twice, then another one.
    for vin in [Some(VIN), Some(VIN), Some(OTHER_VIN)] {
        short_session(&mut log, &time, vin);
    }
    let files = files(dir.path());
    let names: Vec<_> = files.iter().map(|f| f.0.as_str()).collect();
    let expected = [
        "000001_20260102T030405Z_3f9a1c.ldjson",
        "000002_20260102T030405Z_3f9a1c.ldjson",
    ];
    assert_eq!(names, expected);
    for ((_, lines), (vin, sessions)) in files.iter().zip([(VIN, 1..=2), (OTHER_VIN, 3..=3)]) {
        assert_eq!(lines[0]["vin"], vin);
        let inside = |l: &Value| sessions.contains(&l["session"].as_u64().unwrap());
        assert!(lines.iter().all(inside), "{lines:?}");
        assert_eq!(lines.len(), 1 + 4 * sessions.count());
    }
}

#[test]
fn a_vin_that_is_read_later_starts_a_new_file() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    short_session(&mut log, &time, None);
    short_session(&mut log, &time, Some(VIN));
    let files = files(dir.path());
    assert_eq!(files.len(), 2);
    assert!(files[0].1[0]["vin"].is_null());
    assert_eq!(files[1].1[0]["vin"], VIN);
}

#[test]
fn an_unknown_car_gets_its_own_file_after_a_known_one() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    let vins = [
        Some(VIN),
        None,
        None,
        Some(OTHER_VIN),
        None,
        Some(OTHER_VIN),
    ];
    for vin in vins {
        short_session(&mut log, &time, vin);
    }
    let files = files(dir.path());
    let found: Vec<_> = files
        .iter()
        .map(|(_, lines)| {
            let start = |l: &&Value| l["type"] == "session_start";
            let sessions = lines.iter().filter(start);
            let sessions: Vec<_> = sessions.map(|l| l["session"].as_u64().unwrap()).collect();
            // Nothing of a session ends up in another file.
            assert_eq!(lines.len(), 1 + 4 * sessions.len());
            (lines[0]["vin"].as_str(), sessions)
        })
        .collect();
    let expected = [
        (Some(VIN), vec![1]),
        (None, vec![2, 3]),
        (Some(OTHER_VIN), vec![4]),
        (None, vec![5]),
        (Some(OTHER_VIN), vec![6]),
    ];
    assert_eq!(found, expected);
}

#[test]
fn an_unknown_car_without_samples_starts_no_file() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    short_session(&mut log, &time, Some(VIN));
    log.start_session(adapter(), time.now()).unwrap();
    log.event(&vehicle(None), time.now()).unwrap();
    let timeout = Event::Timeout {
        request: ReadRequest::item(Service::LiveData, 0x0C),
        sent: time.now().monotonic,
        partial: String::new(),
    };
    // Two more than are kept, with the first two of the session.
    for _ in 0..200 {
        log.event(&timeout, time.now()).unwrap();
    }
    assert_eq!(files(dir.path())[0].1.len(), 5, "undecided until the end");
    log.end_session(Some("lost".into()), time.now()).unwrap();

    let files = files(dir.path());
    assert_eq!(files.len(), 1);
    let lines = &files[0].1;
    assert_eq!(types(&lines[5..7]), ["dropped", "timeout"]);
    assert_eq!(lines[5]["count"], 3);
    assert_eq!(types(lines).last(), Some(&"session_end"));
}

#[test]
fn the_clock_status_has_the_time_it_was_checked() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    // The disk was slow, and the clock was set before the file was created.
    let noted = time.now();
    time.pass(30);
    time.wall_error.set(SignedDuration::from_hours(1));
    let checked = time.now();
    let status = ClockStatus {
        hardware: Some(false),
        network: Some(true),
    };
    let mut log = Log::new(dir.path(), new_run(&time, move || (status, checked)));
    log.start_session(adapter(), noted).unwrap();
    log.event(&vehicle(None), noted).unwrap();
    log.event(&sample(&time), noted).unwrap();
    log.finish(checked).unwrap();

    let (_, lines) = &files(dir.path())[0];
    let header = &lines[0];
    assert_eq!(header["t_ms"], 0);
    assert_eq!(header["at"], "2026-01-02T03:04:05.000Z");
    let clock = serde_json::json!({
        "checked_ms": 30_000, "checked_at": "2026-01-02T04:04:35.000Z",
        "hardware": false, "network": true,
    });
    assert_eq!(header["clock"], clock);
}

#[test]
fn files_sort_in_order_even_if_the_wall_clock_goes_back() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    for (days, vin) in [(0, VIN), (-3, OTHER_VIN)] {
        time.wall_error.set(SignedDuration::from_hours(24 * days));
        short_session(&mut new_log(dir.path(), &time), &time, Some(vin));
    }
    let files = files(dir.path());
    assert!(files[0].0.starts_with("000001_20260102"));
    assert!(files[1].0.starts_with("000002_20251230"));
    assert_eq!(files[1].1[0]["vin"], OTHER_VIN);
}

#[test]
fn failures_after_the_file_exists_are_added_to_it() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    short_session(&mut log, &time, Some(VIN));
    log.error("port gone".into(), time.now()).unwrap();
    // Ends before the car says which one it is.
    log.start_session(adapter(), time.now()).unwrap();
    log.end_session(Some("no engine".into()), time.now())
        .unwrap();
    let files = files(dir.path());
    assert_eq!(files.len(), 1);
    let lines = &files[0].1;
    let end = ["error", "session_start", "session_end"];
    assert_eq!(types(&lines[lines.len() - 3..]), end);
    assert!(lines[lines.len() - 3].get("session").is_none());
}

#[test]
fn notes_when_the_wall_clock_is_set() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    log.start_session(adapter(), time.now()).unwrap();
    log.event(&vehicle(Some(VIN)), time.now()).unwrap();
    log.event(&sample(&time), time.now()).unwrap();
    for error_ms in [400, 3_600_000, 3_600_400, 0] {
        time.pass(1);
        time.wall_error.set(SignedDuration::from_millis(error_ms));
        log.event(&sample(&time), time.now()).unwrap();
    }
    let (_, lines) = &files(dir.path())[0];
    let changes: Vec<_> = lines
        .iter()
        .filter(|l| l["type"] == "clock_change")
        .map(|l| l["change_ms"].as_i64().unwrap())
        .collect();
    assert_eq!(changes, [3_600_000, -3_600_000]);
}

#[test]
fn syncs_only_when_due_and_only_new_data() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    let interval = SYNC_INTERVAL.as_secs();
    time.pass(interval);
    assert!(!log.sync_if_due(time.now()).unwrap(), "no file");
    short_session(&mut log, &time, Some(VIN));
    assert!(!log.sync_if_due(time.now()).unwrap(), "too early");
    time.pass(interval);
    assert!(log.sync_if_due(time.now()).unwrap());
    time.pass(interval);
    assert!(!log.sync_if_due(time.now()).unwrap(), "nothing new");
}

#[test]
fn only_samples_count_as_saved_data() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let mut log = new_log(dir.path(), &time);
    let interval = SYNC_INTERVAL.as_secs();
    short_session(&mut log, &time, Some(VIN));
    time.pass(interval);
    assert!(log.sync_if_due(time.now()).unwrap());

    // The car is off, but the attempts to reach it are still logged.
    log.error("no answer".into(), time.now()).unwrap();
    time.pass(interval);
    assert!(!log.sync_if_due(time.now()).unwrap(), "only an error");

    // Until the car has given its VIN, samples aren't in a file.
    log.start_session(adapter(), time.now()).unwrap();
    log.error("still in the file".into(), time.now()).unwrap();
    log.event(&sample(&time), time.now()).unwrap();
    time.pass(interval);
    assert!(!log.sync_if_due(time.now()).unwrap(), "not in a file yet");
    log.event(&vehicle(Some(VIN)), time.now()).unwrap();
    log.event(&sample(&time), time.now()).unwrap();
    time.pass(interval);
    assert!(log.sync_if_due(time.now()).unwrap());
}

#[test]
fn a_folder_that_cannot_be_used_is_an_error() {
    let (dir, time) = (tempfile::tempdir().unwrap(), Time::new());
    let file = dir.path().join("not-a-folder");
    fs::write(&file, "").unwrap();
    let mut log = new_log(&file, &time);
    log.start_session(adapter(), time.now()).unwrap();
    log.event(&vehicle(Some(VIN)), time.now()).unwrap();
    assert!(log.event(&sample(&time), time.now()).is_err());
}
