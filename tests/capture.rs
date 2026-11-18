use std::io;
use std::time::Duration;

use evoke_obd::adapter::{CommandError, Elm};
use evoke_obd::capture::{self, Event};
use evoke_obd::transcript::{self, Exchange, Recorder};
use evoke_obd::transport::{ReplayTransport, Transport};

fn fixture() -> Vec<Exchange> {
    let path = format!(
        "{}/tests/fixtures/capture_key_on_engine_off.txt",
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
    assert_eq!(timeouts, 1);
    assert_eq!(elm.into_transport().inner.remaining(), 0);
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("# timeout: 0904 (partial: \"\")\n"), "{text}");
    let recorded = transcript::parse(&text).unwrap();
    assert_eq!(recorded.len(), fixture().len() - 1);
    assert!(recorded.iter().all(|ex| ex.command != "0904"));
}

#[test]
fn transport_failure_ends_the_capture() {
    let mut short = fixture();
    short.truncate(15); // runs out partway through the functional queries
    let mut elm = Elm::new(ReplayTransport::new(short));
    let err = capture::run(&mut elm, |_| {}).unwrap_err();
    assert!(matches!(err, CommandError::Io(_)), "{err}");
}
