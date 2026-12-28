use std::collections::{HashMap, VecDeque};
use std::io;
use std::time::Duration;

use evoke_obd::adapter::{CommandError, Elm};
use evoke_obd::capture::{self, Event, Summary};
use evoke_obd::deidentify::deidentify;
use evoke_obd::support::Service;
use evoke_obd::transcript::{self, Recorder};
use evoke_obd::transport::{ReplayTransport, Transport};

/// A car and adapter that answer in any order with what real ones did, and `NO DATA` to
/// requests that weren't recorded.
struct Car {
    replies: HashMap<String, String>,
    /// Commands that get no answer, each the given number of times.
    silent: HashMap<&'static str, usize>,
    /// The link drops for a moment as this is sent, after the adapter received it.
    drops_on: Option<&'static str>,
    sent: Vec<String>,
    line: Vec<u8>,
    output: VecDeque<u8>,
    busy: bool,
    only_engine: bool,
}

impl Car {
    fn new(fixtures: &[&str]) -> Self {
        let mut replies = HashMap::new();
        for name in fixtures {
            let dir = env!("CARGO_MANIFEST_DIR");
            let path = format!("{dir}/tests/fixtures/{name}.txt");
            for ex in transcript::load(path.as_ref()).expect("load fixture") {
                // The first one, sent to all ECUs.
                replies.entry(ex.command).or_insert(ex.response);
            }
        }
        Self {
            replies,
            silent: HashMap::new(),
            drops_on: None,
            sent: Vec::new(),
            line: Vec::new(),
            output: VecDeque::new(),
            busy: false,
            only_engine: false,
        }
    }

    fn four_cylinders() -> Self {
        Self::new(&["capture_engine_running", "combined_requests"])
    }

    fn six_cylinders() -> Self {
        Self::new(&["capture_second_vehicle_running"])
    }

    fn answer(&mut self, command: &str) {
        match command {
            "ATCRA 7E8" => self.only_engine = true,
            "ATAR" => self.only_engine = false,
            _ => {}
        }
        if let Some(times) = self.silent.get_mut(command).filter(|n| **n > 0) {
            *times -= 1;
            self.busy = true;
            return;
        }
        let recorded = self.replies.get(command).map(String::as_str);
        let mut reply = recorded.unwrap_or("NO DATA\r\r").to_string();
        if self.only_engine {
            let lines = reply.split('\r').filter(|l| !l.starts_with("7E9"));
            reply = lines.collect::<Vec<_>>().join("\r");
        }
        self.output.extend(reply.bytes());
        self.output.push_back(b'>');
    }
}

impl Transport for Car {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        for &b in data {
            if std::mem::take(&mut self.busy) {
                self.output.push_back(b'>'); // interrupted
            } else if b != b'\r' {
                self.line.push(b);
            } else {
                let command = String::from_utf8(std::mem::take(&mut self.line)).unwrap();
                let command = command.trim().to_string();
                self.sent.push(command.clone());
                self.answer(&command);
                if self.drops_on.take_if(|c| *c == command).is_some() {
                    self.output.clear();
                    return Err(io::Error::other("link dropped"));
                }
            }
        }
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.output.len());
        for (slot, b) in buf.iter_mut().zip(self.output.drain(..n)) {
            *slot = b;
        }
        Ok(n)
    }
    fn clear_input(&mut self) -> io::Result<()> {
        self.output.clear();
        Ok(())
    }
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("evoke-obd-capture-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    path
}

/// Run a capture; returns the result, the transcript and the commands sent.
fn capture(car: Car, name: &str) -> (Result<Summary, CommandError>, String, Vec<String>) {
    let out = scratch(name);
    let mut elm = Elm::new(car)
        .with_timeout(Duration::from_millis(20))
        .with_recorder(Recorder::create_new(&out).unwrap());
    let result = capture::run(&mut elm, |_| {});
    let sent = elm.into_transport().sent;
    (result, std::fs::read_to_string(&out).unwrap(), sent)
}

fn assert_sent(sent: &[String], expected: &[&str]) {
    for command in expected {
        assert!(sent.iter().any(|s| s == command), "{command}: {sent:?}");
    }
}

#[test]
fn requests_everything_the_first_car_supports() {
    let (result, text, sent) = capture(Car::four_cylinders(), "four.txt");
    let summary = result.unwrap();

    let adapter = summary.adapter.unwrap();
    assert_eq!(adapter.elm_id, "ELM327 v1.4b");
    assert_eq!(adapter.stn_id.as_deref(), Some("STN2232 v5.12.4"));
    // Arrival order as recorded; it varies between requests on a real bus.
    assert_eq!(summary.responders, ["7E9", "7E8"]);
    assert!(summary.timeouts.is_empty());
    assert_eq!(summary.answered, sent.len(), "init commands count too");
    assert!(text.contains("# adapter: ELM327 v1.4b / STN2232 v5.12.4\n"));
    let mut titles = capture::SECTIONS
        .map(|t| format!("# --- {t} ---\n"))
        .to_vec();
    titles.insert(0, "# --- init ---\n".into());
    let found: Vec<_> = titles.iter().map(|t| text.find(t).unwrap()).collect();
    assert!(found.is_sorted(), "{found:?}");

    // Every live signal alone, in particular intake pressure.
    let engine = summary.support.ids_of(Service::LiveData, "7E8");
    assert_eq!(engine.len(), 42);
    for pid in summary.support.ids(Service::LiveData) {
        assert_sent(&sent, &[&format!("01{pid:02X}")]);
    }
    assert_sent(&sent, &["010B", "03", "07", "0A", "0902", "0904"]);
    // Cylinders 1 to 4 and no more. This car has no general misfire results.
    assert_sent(&sent, &["06A2", "06A3", "06A4", "06A5"]);
    for unsupported in ["06A1", "06A6"] {
        assert!(!sent.iter().any(|s| s == unsupported));
    }
    // The freeze frame.
    assert_sent(&sent, &["020200", "020300", "020500", "020C00", "021F00"]);
    // And the engine's signals again, six per request.
    let grouped: Vec<u8> = sent
        .iter()
        .filter(|c| c.starts_with("01") && c.len() > 4)
        .flat_map(|c| {
            (2..c.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&c[i..i + 2], 16))
        })
        .map(Result::unwrap)
        .collect();
    assert_eq!(grouped, Vec::from_iter(engine));
}

#[test]
fn follows_the_second_car_to_all_six_cylinders() {
    let (result, _, sent) = capture(Car::six_cylinders(), "six.txt");
    let summary = result.unwrap();
    assert_sent(&sent, &["06A1", "06A2", "06A5", "06A6", "06A7"]);
    assert!(!sent.contains(&"06A8".to_string()));
    let engine = summary.support.ids_of(Service::LiveData, "7E8");
    assert!(!engine.contains(&0x0B), "no intake pressure signal");
    // No recorded answer about freeze frames: the code that set one is asked for anyway.
    assert!(summary.support.ids(Service::FreezeFrame).is_empty());
    assert_sent(&sent, &["020200"]);
}

/// The freeze-frame items asked for.
fn freeze_frame_items(sent: &[String]) -> Vec<&str> {
    let masks = ["020000", "022000", "024000", "026000"];
    let items = sent.iter().map(String::as_str);
    items
        .filter(|c| c.starts_with("02") && !masks.contains(c))
        .collect()
}

#[test]
fn skips_an_empty_freeze_frame() {
    let car = Car::new(&["capture_second_vehicle_everything"]);
    let (result, text, sent) = capture(car, "no-frame.txt");
    let summary = result.unwrap();
    assert_eq!(summary.support.ids(Service::FreezeFrame).len(), 41);
    assert_eq!(freeze_frame_items(&sent), ["020200"]);
    assert!(text.contains("# no freeze frame stored, so its data was not requested\n"));
    assert_eq!(deidentify(&text).unwrap().comments_removed, 0);
    // The rest is still asked for.
    assert_sent(&sent, &["06A6", "06A7", "0902", "01010304050607"]);
}

#[test]
fn records_a_stored_freeze_frame() {
    let car = Car::new(&["capture_first_vehicle_freeze_frame"]);
    let (result, text, sent) = capture(car, "frame.txt");
    // One ECU has a frame and the other doesn't.
    let ids = result.unwrap().support.ids(Service::FreezeFrame);
    assert_eq!(ids.len(), 35);
    assert_eq!(freeze_frame_items(&sent).len(), ids.len());
    assert!(!text.contains("no freeze frame stored"));
}

#[test]
fn records_the_freeze_frame_if_it_is_unclear_whether_there_is_one() {
    let mut car = Car::new(&["capture_second_vehicle_everything"]);
    car.silent.insert("020200", 1);
    let (result, _, sent) = capture(car, "frame-timeout.txt");
    assert_eq!(result.unwrap().timeouts, ["020200"]);
    assert_eq!(freeze_frame_items(&sent).len(), 41);
}

#[test]
fn key_off_with_one_ecu_awake() {
    let car = Car::new(&["capture_first_vehicle_key_off"]);
    let (result, _, sent) = capture(car, "key-off.txt");
    let summary = result.unwrap();
    assert_eq!(summary.responders, ["7E9"]);
    assert!(!summary.no_ecu);
    assert_eq!(freeze_frame_items(&sent), ["020200"]);
    // The engine ECU is still asked directly.
    assert_sent(&sent, &["0142", "ATSH 7E0", "ATSH 7DF"]);
}

#[test]
fn stops_early_when_no_ecu_answers() {
    let mut car = Car::new(&["synthetic_elm327_info"]);
    let reply = "SEARCHING...\rUNABLE TO CONNECT\r\r";
    car.replies.insert("0100".into(), reply.into());
    let (result, text, sent) = capture(car, "no-ecu.txt");
    let summary = result.unwrap();
    assert!(summary.no_ecu);
    assert!(summary.responders.is_empty());
    assert_eq!(sent[sent.len() - 3..], ["0100", "0100", "ATDP"]);
    assert!(text.ends_with("# no ECU answered, so nothing else was requested\n"));
    assert_eq!(deidentify(&text).unwrap().comments_removed, 0);

    let recorded = transcript::parse(&text).unwrap();
    let mut elm = Elm::new(ReplayTransport::new(recorded));
    assert!(capture::run(&mut elm, |_| {}).unwrap().no_ecu);
    assert_eq!(elm.into_transport().remaining(), 0);
}

#[test]
fn only_ever_reads() {
    // A car that claims to support everything.
    let mut car = Car::four_cylinders();
    for base in (0..=0xE0).step_by(0x20) {
        for (request, reply) in [
            (format!("01{base:02X}"), format!("06 41 {base:02X}")),
            (format!("02{base:02X}00"), format!("07 42 {base:02X} 00")),
            (format!("06{base:02X}"), format!("06 46 {base:02X}")),
            (format!("09{base:02X}"), format!("06 49 {base:02X}")),
        ] {
            let reply = format!("7E8 {reply} FF FF FF FF \r\r");
            car.replies.insert(request, reply);
        }
    }
    let (result, _, sent) = capture(car, "everything.txt");
    result.unwrap();
    assert!(sent.len() > 4 * 248);
    for command in &sent {
        let read = ["AT", "ST", "01", "02", "03", "06", "07", "09", "0A"];
        assert!(read.contains(&&command[..2]), "{command}");
    }
    // The odometer is never combined with other signals.
    let has_odometer =
        |c: &&String| c.starts_with("01") && c.as_bytes().chunks(2).any(|pid| pid == b"A6");
    let odometer: Vec<_> = sent.iter().filter(has_odometer).collect();
    assert_eq!(odometer, ["01A6"]);
}

#[test]
fn a_capture_replays_and_can_be_deidentified() {
    for (name, car) in [("a", Car::four_cylinders()), ("b", Car::six_cylinders())] {
        let (result, text, _) = capture(car, &format!("replay-{name}.txt"));
        let first = result.unwrap();
        let recorded = transcript::parse(&text).unwrap();

        let out = scratch(&format!("replayed-{name}.txt"));
        let mut elm = Elm::new(ReplayTransport::new(recorded.clone()))
            .with_recorder(Recorder::create_new(&out).unwrap());
        let again = capture::run(&mut elm, |_| {}).unwrap();
        assert_eq!(elm.into_transport().remaining(), 0);
        assert_eq!(again.support, first.support);
        let replayed = std::fs::read_to_string(&out).unwrap();
        assert_eq!(transcript::parse(&replayed).unwrap(), recorded);

        // The fixtures are clean already, so nothing may change, comments included.
        let cleaned = deidentify(&text).unwrap();
        assert_eq!(cleaned.comments_removed, 0);
        assert_eq!(transcript::parse(&cleaned.text).unwrap(), recorded);
    }
}

#[test]
fn timeout_is_noted_and_capture_continues() {
    let mut car = Car::four_cylinders();
    car.silent.insert("0904", 1);
    let out = scratch("timeout.txt");
    let mut elm = Elm::new(car)
        .with_timeout(Duration::from_millis(20))
        .with_recorder(Recorder::create_new(&out).unwrap());
    let mut timeouts = 0;
    let summary = capture::run(&mut elm, |e| {
        timeouts += usize::from(matches!(e, Event::Timeout { .. }));
    })
    .unwrap();
    assert_eq!(timeouts, 1);
    assert_eq!(summary.timeouts, ["0904"]);
    assert_sent(&elm.into_transport().sent, &["ATSH 7DF"]);

    // The recording replays the same way, recovery included.
    let recorded = transcript::load(&out).unwrap();
    let mut elm = Elm::new(ReplayTransport::new(recorded)).with_timeout(Duration::from_millis(20));
    let summary = capture::run(&mut elm, |_| {}).unwrap();
    assert_eq!(summary.timeouts, ["0904"]);
    assert_eq!(elm.into_transport().remaining(), 0);
}

#[test]
fn a_lost_mask_does_not_cost_the_rest() {
    // `0120` is asked for once in a capture that goes well.
    for (lost, unknown) in [(1, 0), (2, 1)] {
        let mut car = Car::four_cylinders();
        car.silent.insert("0120", lost);
        let (result, _, sent) = capture(car, &format!("mask-{lost}.txt"));
        let summary = result.unwrap();
        assert_eq!(summary.timeouts.len(), lost);
        assert_eq!(summary.support.unknown.len(), unknown);
        // Signals after the range that got lost.
        let after = summary
            .support
            .ids(Service::LiveData)
            .into_iter()
            .filter(|p| *p > 0x40);
        assert!(after.count() > 0);
        assert_eq!(sent.contains(&"0121".to_string()), unknown == 0);
    }
}

#[test]
fn asks_for_the_basics_without_any_masks() {
    let mut car = Car::four_cylinders();
    car.replies
        .retain(|c, _| !c.starts_with("01") && !c.starts_with("02"));
    let (result, _, sent) = capture(car, "no-masks.txt");
    assert!(result.unwrap().support.ids(Service::LiveData).is_empty());
    assert_sent(&sent, &["0101", "0105", "010C", "010D", "020200", "0902"]);
}

#[test]
fn transport_failure_ends_the_capture() {
    let mut car = Car::four_cylinders();
    car.drops_on = Some("010C");
    let (result, _, sent) = capture(car, "failure.txt");
    let err = result.unwrap_err();
    assert!(matches!(err, CommandError::Io(_)), "{err}");
    assert_eq!(sent.last().unwrap(), "010C");
}

#[test]
fn failure_in_targeted_section_still_restores_addressing() {
    // The adapter accepts `ATSH 7E0`, then the link fails on `ATCRA 7E8`: the targeted
    // queries are skipped but `ATAR` and `ATSH 7DF` must still be sent.
    let mut car = Car::four_cylinders();
    car.drops_on = Some("ATCRA 7E8");
    let (result, text, sent) = capture(car, "restore.txt");
    let err = result.unwrap_err();
    assert!(err.to_string().contains("link dropped"), "{err}");
    // Whether the adapter got `ATCRA 7E8` is unknown, so it is probed first.
    let last = &sent[sent.len() - 5..];
    assert_eq!(last.first().unwrap(), "ATSH 7E0");
    assert_eq!(last[1..], ["ATCRA 7E8", "ATI", "ATAR", "ATSH 7DF"]);
    let restoring = "# restoring adapter state after the error\n> ATI\n";
    assert!(text.contains(restoring), "{text}");
}

/// A transcript writer that fails for good (like a full disk) once `trigger` would be
/// written.
struct FailsAt {
    trigger: &'static str,
    written: String,
    failed: bool,
}

impl io::Write for FailsAt {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written.push_str(&String::from_utf8_lossy(buf));
        self.failed |= self.written.contains(self.trigger);
        if self.failed {
            return Err(io::Error::other("disk full"));
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn recorder_failure_in_targeted_section_still_restores_addressing() {
    // The adapter accepts `ATCRA 7E8`, but recording it fails, as does every later write.
    let mut elm = Elm::new(Car::four_cylinders()).with_recorder(Recorder::new(FailsAt {
        trigger: "> ATCRA 7E8",
        written: String::new(),
        failed: false,
    }));
    let err = capture::run(&mut elm, |_| {}).unwrap_err();
    assert!(err.to_string().contains("disk full"), "{err}");
    let sent = elm.into_transport().sent;
    assert_eq!(sent[sent.len() - 3..], ["ATCRA 7E8", "ATAR", "ATSH 7DF"]);
}
