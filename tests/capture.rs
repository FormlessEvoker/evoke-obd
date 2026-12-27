use std::io;
use std::time::Duration;

use evoke_obd::adapter::{CommandError, Elm};
use evoke_obd::capture::{self, Event};
use evoke_obd::transcript::{self, Exchange, Recorder};
use evoke_obd::transport::{ReplayTransport, Transport};

fn fixture() -> Vec<Exchange> {
    let path = format!(
        "{}/tests/fixtures/capture_engine_running.txt",
        env!("CARGO_MANIFEST_DIR")
    );
    transcript::load(path.as_ref()).expect("load fixture")
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("evoke-obd-capture-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    path
}

#[test]
fn full_capture_replays_and_records_identically() {
    let expected = fixture();
    let out = scratch("full.txt");
    let mut elm = Elm::new(ReplayTransport::new(expected.clone()))
        .with_recorder(Recorder::create_new(&out).unwrap());

    let mut sections = Vec::new();
    let summary = capture::run(&mut elm, |e| {
        if let Event::Section(t) = e {
            sections.push(t.to_string());
        }
    })
    .unwrap();

    assert_eq!(elm.into_transport().remaining(), 0, "whole plan was sent");
    let adapter = summary.adapter.unwrap();
    assert_eq!(adapter.elm_id, "ELM327 v1.4b");
    assert_eq!(adapter.stn_id.as_deref(), Some("STN2232 v5.12.4"));
    // Arrival order as recorded; it varies between requests on a real bus.
    assert_eq!(summary.responders, ["7E9", "7E8"]);
    assert!(summary.timeouts.is_empty());
    assert_eq!(summary.answered, expected.len(), "init commands count too");
    assert_eq!(sections.len(), 1 + capture::PLAN.len());

    let text = std::fs::read_to_string(&out).unwrap();
    assert!(
        text.contains("# adapter: ELM327 v1.4b / STN2232 v5.12.4\n"),
        "{text}"
    );
    assert!(
        text.contains("# --- functional queries (all ECUs) ---\n"),
        "{text}"
    );
    assert_eq!(
        transcript::parse(&text).unwrap(),
        expected,
        "byte-exact round trip"
    );
}

/// Replays a transcript but goes silent (no bytes, no prompt) for one command, like an
/// adapter that hangs. Its `clear_input` discards the late reply, as a serial port would.
struct HangsOn {
    inner: ReplayTransport,
    command: &'static str,
    silent: bool,
}

impl Transport for HangsOn {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.silent = data.trim_ascii() == self.command.as_bytes();
        self.inner.write_all(data)
    }
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.silent {
            Ok(0)
        } else {
            self.inner.read(buf)
        }
    }
    fn clear_input(&mut self) -> io::Result<()> {
        let mut sink = [0u8; 256];
        while self.inner.read(&mut sink)? > 0 {}
        Ok(())
    }
}

#[test]
fn timeout_is_noted_and_capture_continues() {
    let out = scratch("timeout.txt");
    let transport = HangsOn {
        inner: ReplayTransport::new(fixture()),
        command: "0904",
        silent: false,
    };
    let mut elm = Elm::new(transport)
        .with_timeout(Duration::from_millis(20))
        .with_recorder(Recorder::create_new(&out).unwrap());

    let mut timeouts = 0;
    let summary = capture::run(&mut elm, |e| {
        if matches!(e, Event::Timeout { .. }) {
            timeouts += 1;
        }
    })
    .unwrap();

    assert_eq!(summary.timeouts, ["0904"]);
    assert_eq!(summary.answered, fixture().len() - 1);
    assert_eq!(timeouts, 1);
    assert_eq!(elm.into_transport().inner.remaining(), 0);
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("> 0904\n! \n"), "{text}");
    let recorded = transcript::parse(&text).unwrap();
    assert_eq!(recorded.len(), fixture().len());
    let timed_out: Vec<_> = recorded.iter().filter(|ex| ex.timed_out).collect();
    assert_eq!(timed_out.len(), 1);
    assert_eq!(timed_out[0].command, "0904");

    // The generated transcript replays through the same plan, timeout included.
    let again = scratch("timeout-replayed.txt");
    let mut elm = Elm::new(ReplayTransport::new(recorded))
        .with_timeout(Duration::from_millis(20))
        .with_recorder(Recorder::create_new(&again).unwrap());
    let summary = capture::run(&mut elm, |_| {}).unwrap();
    assert_eq!(summary.timeouts, ["0904"]);
    assert_eq!(elm.into_transport().remaining(), 0);
    assert_eq!(std::fs::read_to_string(&again).unwrap(), text);
}

#[test]
fn transport_failure_ends_the_capture() {
    let mut short = fixture();
    short.truncate(15); // runs out partway through the functional queries
    let mut elm = Elm::new(ReplayTransport::new(short));
    let err = capture::run(&mut elm, |_| {}).unwrap_err();
    assert!(matches!(err, CommandError::Io(_)), "{err}");
}

/// Replays a transcript, but the write of one command fails after the adapter has
/// received it (its recorded exchange is consumed and its reply discarded).
struct FailsOn {
    inner: ReplayTransport,
    command: &'static str,
    sent: Vec<String>,
}

impl Transport for FailsOn {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let cmd = String::from_utf8_lossy(data.trim_ascii()).into_owned();
        self.inner.write_all(data)?;
        self.sent.push(cmd.clone());
        if cmd == self.command {
            self.inner.clear_input()?;
            return Err(io::Error::other("link dropped"));
        }
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

#[test]
fn failure_in_targeted_section_still_restores_addressing() {
    // The adapter accepts `ATSH 7E0`, then the link fails on `ATCRA 7E8`: the targeted
    // queries are skipped but `ATAR` and `ATSH 7DF` must still be sent.
    let mut exchanges = fixture();
    let at = exchanges
        .iter()
        .position(|ex| ex.command == "ATCRA 7E8")
        .unwrap();
    let skipped: Vec<_> = exchanges
        .drain(at + 1..at + 4)
        .map(|ex| ex.command)
        .collect();
    assert_eq!(skipped, ["0902", "0101", "03"]);

    let out = scratch("restore.txt");
    let transport = FailsOn {
        inner: ReplayTransport::new(exchanges),
        command: "ATCRA 7E8",
        sent: Vec::new(),
    };
    let mut elm = Elm::new(transport).with_recorder(Recorder::create_new(&out).unwrap());
    let err = capture::run(&mut elm, |_| {}).unwrap_err();
    assert!(err.to_string().contains("link dropped"), "{err}");

    let transport = elm.into_transport();
    assert_eq!(transport.inner.remaining(), 0);
    assert_eq!(
        transport.sent[transport.sent.len() - 3..],
        ["ATCRA 7E8", "ATAR", "ATSH 7DF"]
    );
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(
        text.contains("# restoring adapter state after the error\n> ATAR\n"),
        "{text}"
    );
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
    let mut exchanges = fixture();
    let at = exchanges
        .iter()
        .position(|ex| ex.command == "ATCRA 7E8")
        .unwrap();
    exchanges.drain(at + 1..at + 4);

    let transport = FailsOn {
        inner: ReplayTransport::new(exchanges),
        command: "(never)",
        sent: Vec::new(),
    };
    let mut elm = Elm::new(transport).with_recorder(Recorder::new(FailsAt {
        trigger: "> ATCRA 7E8",
        written: String::new(),
        failed: false,
    }));
    let err = capture::run(&mut elm, |_| {}).unwrap_err();
    assert!(err.to_string().contains("disk full"), "{err}");

    let transport = elm.into_transport();
    assert_eq!(transport.inner.remaining(), 0);
    assert_eq!(
        transport.sent[transport.sent.len() - 3..],
        ["ATCRA 7E8", "ATAR", "ATSH 7DF"]
    );
}
