//! Keeps polling sessions going, whatever happens to the adapter or car.
//!
//! There is one way to recover from anything: wait, open the connection again and start a new
//! session, which sets up the adapter from scratch.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use evoke_obd::adapter::Elm;
use evoke_obd::poll::{Clock, PollConfig, Poller};
use evoke_obd::transport::Transport;

use crate::watchdog::{Progress, WatchedClock};
use crate::writer::Writer;

/// The wait before trying again. Doubles up to the maximum while nothing works.
const FIRST_WAIT: Duration = Duration::from_secs(2);
const MAX_WAIT: Duration = Duration::from_secs(10);
/// How often to check whether to stop while waiting.
const STOP_CHECK: Duration = Duration::from_millis(200);

/// Run sessions until `stop` is set or the log can't be written any more. `config` has to be
/// valid.
///
/// `open` connects to the adapter, or says why it can't. `progress` is marked while waiting
/// on purpose.
pub fn run<T: Transport, C: Clock + Clone>(
    mut open: impl FnMut() -> Result<Elm<T>, String>,
    config: &PollConfig,
    clock: &C,
    writer: &Writer,
    stop: &AtomicBool,
    progress: &Progress,
) {
    let clock = &WatchedClock::new(clock.clone(), progress.clone());
    let go_on = || !stop.load(Ordering::Relaxed) && !writer.failed();
    let mut wait = FIRST_WAIT;
    let mut shown = String::new();
    while go_on() {
        let mut polled = false;
        let result = open_and_identify(&mut open, writer).and_then(|mut elm| {
            let result = session(&mut elm, config, clock, writer, go_on, &mut polled);
            writer.end_session(result.clone().err());
            result
        });
        if polled {
            wait = FIRST_WAIT;
            shown.clear();
        }
        let Err(message) = result else { continue };
        // The log has every attempt. Here, repeating the same message helps nobody.
        if message != shown {
            eprintln!("{message}; trying again");
            shown = message;
        }
        let end = clock.now() + wait;
        while go_on() && clock.now() < end {
            clock.sleep(STOP_CHECK.min(end - clock.now()));
        }
        wait = (wait * 2).min(MAX_WAIT);
    }
}

/// Connect to an adapter and start a session in the log.
fn open_and_identify<T: Transport>(
    open: &mut impl FnMut() -> Result<Elm<T>, String>,
    writer: &Writer,
) -> Result<Elm<T>, String> {
    let mut connect = || {
        let mut elm = open()?;
        // Whatever the adapter was doing before, this gets it to answer plainly.
        let info = elm.init().and_then(|()| elm.identify());
        let info = info.map_err(|e| format!("setting up the adapter: {e}"))?;
        Ok((elm, info))
    };
    match connect() {
        Ok((elm, info)) => {
            writer.start_session(info.into());
            Ok(elm)
        }
        Err(message) => {
            writer.error(String::clone(&message));
            Err(message)
        }
    }
}

/// Poll until told not to `go_on`, or until something fails. Sets `polled` once the setup is
/// done.
fn session<T: Transport, C: Clock + Clone>(
    elm: &mut Elm<T>,
    config: &PollConfig,
    clock: &C,
    writer: &Writer,
    go_on: impl Fn() -> bool,
    polled: &mut bool,
) -> Result<(), String> {
    let on_event = |event| writer.event(event);
    let mut poller = Poller::start_with_clock(elm, config, on_event, clock.clone())
        .map_err(|e| e.to_string())?;
    *polled = true;
    eprintln!("polling");
    while go_on() {
        poller.step().map_err(|e| e.to_string())?;
    }
    poller.finish().map_err(|e| e.to_string())
}
