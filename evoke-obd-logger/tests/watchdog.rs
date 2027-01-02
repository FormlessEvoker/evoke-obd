//! The signals to systemd, in real time: they go on while the logger waits, and stop when it is
//! stuck.

use std::io;
use std::os::unix::net::UnixDatagram;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use evoke_obd::adapter::Elm;
use evoke_obd::poll::{PollConfig, SystemClock};
use evoke_obd::transport::Transport;
use evoke_obd_logger::log::Log;
use evoke_obd_logger::run::Run;
use evoke_obd_logger::sessions;
use evoke_obd_logger::watchdog::{Progress, Watchdog, Watched};
use evoke_obd_logger::writer::Writer;
use tempfile::TempDir;

#[path = "../../tests/common/mod.rs"]
mod common;
use common::Car;

/// Signals come about once a second.
const PATIENCE: Duration = Duration::from_secs(3);

/// Stands in for systemd.
struct Systemd {
    socket: UnixDatagram,
    _dir: TempDir,
}

impl Systemd {
    fn start<T: Transport>(
        open: impl FnMut() -> Result<T, String> + Send + 'static,
        change: impl FnOnce(&mut Run),
    ) -> Self {
        Self::start_with(PollConfig::default(), open, change)
    }

    /// Run the logger in the background, until the test program ends.
    fn start_with<T: Transport>(
        config: PollConfig,
        mut open: impl FnMut() -> Result<T, String> + Send + 'static,
        change: impl FnOnce(&mut Run),
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notify");
        let socket = UnixDatagram::bind(&path).unwrap();
        socket.set_read_timeout(Some(PATIENCE)).unwrap();

        let mut run = Run::start((&config).into());
        change(&mut run);
        let progress = Progress::default();
        let watchdog = Watchdog::new(path, progress.clone()).unwrap();
        let writer = Writer::start(Log::new(dir.path(), run), None, Some(watchdog)).unwrap();
        thread::spawn(move || {
            let open = || Ok(Elm::new(Watched::new(open()?, progress.clone())));
            let stop = AtomicBool::new(false);
            sessions::run(open, &config, &SystemClock, &writer, &stop, &progress);
        });
        Self { socket, _dir: dir }
    }

    /// Wait for a signal. False if none comes.
    fn signalled(&self) -> bool {
        let mut buf = [0; 64];
        match self.socket.recv(&mut buf) {
            Ok(n) => {
                assert_eq!(&buf[..n], b"WATCHDOG=1");
                true
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                false
            }
            Err(e) => panic!("{e}"),
        }
    }

    fn assert_signals_go_on(&self) {
        // Every record leads to one too, so the first few can come at once.
        let end = Instant::now() + 2 * PATIENCE;
        while Instant::now() < end {
            assert!(self.signalled(), "the signals stopped");
        }
    }

    fn assert_signals_stop(&self) {
        // Those sent before it got stuck, and one for what happened since the last of them.
        let end = Instant::now() + PATIENCE;
        while self.signalled() {
            assert!(Instant::now() < end, "the signals go on");
        }
    }
}

fn car() -> Car {
    let mut car = Car::new(&["capture_first_vehicle_freeze_frame"]);
    car.combines = true;
    car.replies.insert("ATI".into(), "ELM327 v1.4b\r\r".into());
    car
}

/// Blocks while sending a command, until told to go on.
struct Stalling {
    car: Car,
    command: &'static [u8],
    stalled: Sender<()>,
    go_on: Receiver<()>,
}

impl Transport for Stalling {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        if data == self.command {
            self.command = b"";
            self.stalled.send(()).unwrap();
            self.go_on.recv().unwrap();
        }
        self.car.write_all(data)
    }
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.car.read(buf)
    }
}

#[test]
fn signals_during_the_setup() {
    // It takes about 15 seconds.
    Systemd::start(|| Ok(car()), |_| {}).assert_signals_go_on();
}

#[test]
fn signals_during_long_waits_between_requests() {
    // One request every 10 seconds.
    let config = PollConfig {
        max_requests_per_second: 0.1,
        ..PollConfig::default()
    };
    Systemd::start_with(config, || Ok(car()), |_| {}).assert_signals_go_on();
}

#[test]
fn signals_while_the_adapter_is_missing() {
    Systemd::start(|| Err::<Car, _>("no such port".into()), |_| {}).assert_signals_go_on();
}

#[test]
fn signals_while_the_adapter_does_not_answer() {
    let silent = || {
        let mut car = car();
        car.silent.insert("ATZ", usize::MAX);
        car.silent.insert("ATI", usize::MAX);
        Ok(car)
    };
    Systemd::start(silent, |_| {}).assert_signals_go_on();
}

#[test]
fn stops_signalling_while_sending_is_stuck() {
    let (stalled, is_stalled) = channel();
    let (resume, go_on) = channel();
    let mut transport = Some(Stalling {
        car: car(),
        command: b"0100\r",
        stalled,
        go_on,
    });
    let open = move || transport.take().ok_or_else(|| "opened twice".to_string());
    let systemd = Systemd::start(open, |_| {});
    is_stalled.recv().unwrap();
    systemd.assert_signals_stop();
    resume.send(()).unwrap();
    systemd.assert_signals_go_on();
}

#[test]
fn stops_signalling_while_writing_is_stuck() {
    let (stalled, is_stalled) = channel();
    let (resume, go_on) = channel::<()>();
    let systemd = Systemd::start(
        || Ok(car()),
        |run| {
            // Called by the writer whenever it creates a file, so this holds it up.
            let check_clock = std::mem::replace(&mut run.check_clock, Box::new(|| unreachable!()));
            run.check_clock = Box::new(move || {
                stalled.send(()).unwrap();
                go_on.recv().unwrap();
                check_clock()
            });
        },
    );
    is_stalled.recv().unwrap();
    systemd.assert_signals_stop();
    resume.send(()).unwrap();
    systemd.assert_signals_go_on();
}
