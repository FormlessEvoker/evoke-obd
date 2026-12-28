//! Recovery after a timeout, against a simulated adapter with real delays.

use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

use evoke_obd::adapter::{CommandError, Elm};
use evoke_obd::transcript::{self, Recorder};
use evoke_obd::transport::{ReplayTransport, Transport};

const TIMEOUT: Duration = Duration::from_millis(60);
const RPM_OLD: &str = "7E8 04 41 0C 09 EC \r\r";
const RPM_NEW: &str = "7E8 04 41 0C 1F 40 \r\r";
const SPEED: &str = "7E8 03 41 0D 00 \r\r";
const NEVER: u64 = 3_600_000;

/// How the adapter treats input while it is working on a command.
#[derive(Clone, Copy, PartialEq)]
enum WhenBusy {
    /// Like an ELM327: abandon the command, drop the character, answer `STOPPED`.
    Stop,
    /// Work through the commands one after another.
    Queue,
    /// Hung: ignore everything.
    Ignore,
}

/// Answers `ATI`, `ATRV` and `ATDPN` at once, and other commands from a script of
/// (command, delay in ms, reply).
struct SimAdapter {
    when_busy: WhenBusy,
    script: VecDeque<(&'static str, u64, &'static str)>,
    line: String,
    /// Output and when it is due.
    output: VecDeque<(Instant, String)>,
    sent: Vec<String>,
}

impl SimAdapter {
    fn new(when_busy: WhenBusy, script: &[(&'static str, u64, &'static str)]) -> Self {
        Self {
            when_busy,
            script: script.iter().copied().collect(),
            line: String::new(),
            output: VecDeque::new(),
            sent: Vec::new(),
        }
    }

    fn run(&mut self, command: String) {
        let (delay, reply) = match command.as_str() {
            "ATI" => (0, "ELM327 v1.4b\r\r"),
            "ATRV" => (0, "14.2V\r\r"),
            "ATDPN" => (0, "A6\r\r"),
            _ => {
                let (expected, delay, reply) = self.script.pop_front().expect("scripted");
                assert_eq!(command, expected);
                (delay, reply)
            }
        };
        self.sent.push(command);
        let start = self
            .output
            .back()
            .map_or(Instant::now(), |(due, _)| (*due).max(Instant::now()));
        self.output
            .push_back((start + Duration::from_millis(delay), format!("{reply}>")));
    }
}

impl Transport for SimAdapter {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        for &b in data {
            let now = Instant::now();
            if self.output.back().is_some_and(|(due, _)| *due > now) {
                match self.when_busy {
                    WhenBusy::Ignore => continue,
                    WhenBusy::Queue => {}
                    WhenBusy::Stop => {
                        self.output.pop_back();
                        self.output.push_back((now, "STOPPED\r\r>".into()));
                        continue;
                    }
                }
            }
            if b == b'\r' {
                let command = std::mem::take(&mut self.line).trim().to_string();
                self.run(command);
            } else {
                self.line.push(b as char);
            }
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.output.front_mut() {
            Some((due, text)) if *due <= Instant::now() => {
                let n = buf.len().min(text.len());
                buf[..n].copy_from_slice(&text.as_bytes()[..n]);
                text.drain(..n);
                if text.is_empty() {
                    self.output.pop_front();
                }
                Ok(n)
            }
            _ => Ok(0),
        }
    }

    fn clear_input(&mut self) -> io::Result<()> {
        let now = Instant::now();
        self.output.retain(|(due, _)| *due > now);
        Ok(())
    }
}

fn elm(when_busy: WhenBusy, script: &[(&'static str, u64, &'static str)]) -> Elm<SimAdapter> {
    Elm::new(SimAdapter::new(when_busy, script)).with_timeout(TIMEOUT)
}

fn assert_timeout<T: std::fmt::Debug>(r: Result<T, CommandError>) {
    assert!(matches!(r, Err(CommandError::Timeout { .. })), "{r:?}");
}

#[test]
fn reports_when_a_reply_arrived() {
    let mut elm = elm(WhenBusy::Stop, &[("010C", 20, RPM_OLD)]);
    let before = Instant::now();
    let reply = elm.exchange("010C").unwrap();
    assert_eq!(reply.text, RPM_OLD);
    let t = reply.timing;
    assert!(t.sent >= before);
    assert!(t.first_data_latency().unwrap() >= Duration::from_millis(20));
    assert!(t.first_data.unwrap() <= t.complete);
    assert!(t.total() < TIMEOUT);
}

/// The same request twice: the old reply would look like a valid answer to the new one.
#[test]
fn late_reply_is_not_taken_for_the_next_answer() {
    let mut elm = elm(
        WhenBusy::Stop,
        &[("010C", 90, RPM_OLD), ("010C", 0, RPM_NEW)],
    );
    assert_timeout(elm.exchange("010C"));
    assert_eq!(elm.send_raw("010C").unwrap(), RPM_NEW);

    let late = elm.take_late_reply().unwrap();
    assert_eq!(
        (late.command.as_str(), late.text.as_str()),
        ("010C", RPM_OLD)
    );
    assert!(late.latency() >= Duration::from_millis(90));
    assert!(elm.take_late_reply().is_none());
    assert_eq!(
        elm.into_transport().sent,
        ["010C", "010C"],
        "no probe needed"
    );
}

#[test]
fn reply_that_arrives_between_commands_is_late_too() {
    let mut elm = elm(
        WhenBusy::Stop,
        &[("010C", 70, RPM_OLD), ("010C", 0, RPM_NEW)],
    );
    assert_timeout(elm.exchange("010C"));
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(elm.send_raw("010C").unwrap(), RPM_NEW);
    assert_eq!(elm.take_late_reply().unwrap().text, RPM_OLD);
}

#[test]
fn stuck_command_is_interrupted() {
    let mut elm = elm(WhenBusy::Stop, &[("010C", NEVER, ""), ("010D", 0, SPEED)]);
    assert_timeout(elm.exchange("010C"));
    assert_eq!(elm.send_raw("010D").unwrap(), SPEED);
    assert!(elm.take_late_reply().is_none());
    assert_eq!(elm.into_transport().sent, ["010C", "ATI", "010D"]);
}

/// The reply comes after the probe was sent, so it precedes the probe's answer.
#[test]
fn very_late_reply_is_discarded_while_probing() {
    let mut elm = elm(
        WhenBusy::Queue,
        &[("010C", 210, RPM_OLD), ("010C", 0, RPM_NEW)],
    );
    assert_timeout(elm.exchange("010C"));
    assert_eq!(elm.send_raw("010C").unwrap(), RPM_NEW);
    assert_eq!(elm.into_transport().sent, ["010C", "ATI", "010C"]);
}

/// A late `ATI` answer must not pass for the probe's, so another probe is used.
#[test]
fn probe_differs_from_the_unanswered_command() {
    let script = [("010C", 0, RPM_NEW)];
    let mut sim = SimAdapter::new(WhenBusy::Queue, &script);
    // Pretend the adapter is busy long enough for ATI itself to time out.
    let busy = Instant::now() + Duration::from_millis(210);
    sim.output.push_back((busy, String::new()));
    let mut elm = Elm::new(sim).with_timeout(TIMEOUT);
    assert_timeout(elm.exchange("ATI"));
    assert_eq!(elm.send_raw("010C").unwrap(), RPM_NEW);
    assert_eq!(elm.into_transport().sent, ["ATI", "ATRV", "010C"]);
}

#[test]
fn hung_adapter_is_reported_and_the_command_not_sent() {
    let mut elm = elm(WhenBusy::Ignore, &[("010C", NEVER, "")]);
    assert_timeout(elm.exchange("010C"));
    // Three probes, then no unambiguous one is left.
    for _ in 0..5 {
        let r = elm.exchange("010D");
        assert!(matches!(r, Err(CommandError::OutOfSync)), "{r:?}");
    }
    assert_eq!(elm.into_transport().sent, ["010C"]);
}

#[test]
fn recovers_on_a_later_attempt() {
    let mut elm = elm(
        WhenBusy::Queue,
        &[("010C", 330, RPM_OLD), ("010D", 0, SPEED)],
    );
    assert_timeout(elm.exchange("010C"));
    let r = elm.exchange("010D");
    assert!(matches!(r, Err(CommandError::OutOfSync)), "{r:?}");
    assert_eq!(elm.send_raw("010D").unwrap(), SPEED);
    assert_eq!(elm.into_transport().sent, ["010C", "ATI", "ATRV", "010D"]);
}

#[test]
fn recovery_is_recorded_and_replays() {
    let cases = [
        (WhenBusy::Stop, 90),
        (WhenBusy::Stop, NEVER),
        (WhenBusy::Queue, 210),
    ];
    for (i, (when_busy, delay)) in cases.into_iter().enumerate() {
        let path = std::env::temp_dir().join(format!("evoke-obd-sync-{}-{i}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut live = elm(when_busy, &[("010C", delay, RPM_OLD), ("010D", 0, SPEED)])
            .with_recorder(Recorder::create_new(&path).unwrap());
        assert_timeout(live.exchange("010C"));
        live.exchange("010D").unwrap();
        drop(live);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();

        let mut replay =
            Elm::new(ReplayTransport::new(transcript::parse(&text).unwrap())).with_timeout(TIMEOUT);
        assert_timeout(replay.exchange("010C"));
        assert_eq!(replay.send_raw("010D").unwrap(), SPEED, "{text}");
        assert_eq!(replay.into_transport().remaining(), 0, "{text}");
    }
}

/// A write that fails after the adapter got the command leaves a reply on its way too.
#[test]
fn reply_to_a_failed_write_is_not_taken_for_the_next_answer() {
    struct FailsOnce(SimAdapter, bool);
    impl Transport for FailsOnce {
        fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
            self.0.write_all(data)?;
            match std::mem::replace(&mut self.1, true) {
                false => Err(io::Error::other("link dropped")),
                true => Ok(()),
            }
        }
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
        fn clear_input(&mut self) -> io::Result<()> {
            self.0.clear_input()
        }
    }
    let path = std::env::temp_dir().join(format!("evoke-obd-sync-{}-w", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let sim = SimAdapter::new(
        WhenBusy::Stop,
        &[("010C", 20, RPM_OLD), ("010C", 0, RPM_NEW)],
    );
    let mut elm = Elm::new(FailsOnce(sim, false))
        .with_timeout(TIMEOUT)
        .with_recorder(Recorder::create_new(&path).unwrap());
    assert!(matches!(elm.exchange("010C"), Err(CommandError::Io(_))));
    assert_eq!(elm.send_raw("010C").unwrap(), RPM_NEW);
    assert_eq!(elm.take_late_reply().unwrap().text, RPM_OLD);
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(transcript::parse(&text).unwrap().len(), 1, "{text}");
}

/// The end of a reply cut in two by a deadline can look like a probe's answer: here
/// `...09 EC` arrives as `...09 E` and `C`, and `C` is a valid answer to `ATDPN`.
#[test]
fn end_of_a_split_reply_is_not_taken_for_a_probe_answer() {
    let mut sim = SimAdapter::new(WhenBusy::Queue, &[("010D", 0, SPEED)]);
    let start = Instant::now();
    for (ms, text) in [
        (270, "7E8 04 41 0C 09 E"),
        (310, "C \r\r>"),
        (325, "7E8 03 41 0D FF \r\r>"), // stale: must not answer 010D
    ] {
        sim.output
            .push_back((start + Duration::from_millis(ms), text.into()));
    }
    let mut elm = Elm::new(sim).with_timeout(TIMEOUT);
    assert_timeout(elm.exchange("ATI"));
    let r = elm.exchange("010D");
    assert!(matches!(r, Err(CommandError::OutOfSync)), "{r:?}");
    assert_eq!(elm.send_raw("010D").unwrap(), SPEED);
    assert_eq!(elm.into_transport().sent, ["ATI", "ATRV", "ATDPN", "010D"]);
}

/// A bare carriage return repeats the adapter's last command, and an embedded one sends
/// two commands, so either would break the count of replies to expect.
#[test]
fn only_single_commands_are_sent() {
    let mut elm = elm(WhenBusy::Stop, &[]);
    for command in ["", "  ", "\r", "ATI\rATRV", "ATI\n", "ATI\0"] {
        let trimmed_ok = command.trim() == "ATI";
        let r = elm.exchange(command);
        if trimmed_ok {
            r.unwrap();
        } else {
            assert!(
                matches!(r, Err(CommandError::InvalidCommand(_))),
                "{command:?}: {r:?}"
            );
        }
    }
    assert_eq!(elm.into_transport().sent, ["ATI"]);
}

/// Replaying a partial reply that was cut off by the interruption.
#[test]
fn interrupted_partial_reply_replays() {
    let t = "> 010C\n! 7E8 04\n> ATI\n< ELM327 v1.4b\\r\\r\n> 010D\n< 7E8 03 41 0D 00 \\r\\r\n";
    let mut replay =
        Elm::new(ReplayTransport::new(transcript::parse(t).unwrap())).with_timeout(TIMEOUT);
    assert_timeout(replay.exchange("010C"));
    assert_eq!(replay.send_raw("010D").unwrap(), SPEED);
    assert_eq!(replay.into_transport().remaining(), 0);
}
