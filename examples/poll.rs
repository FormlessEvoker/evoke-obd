//! Two checks to run on a real car, from a laptop. Both only read.
//!
//! Stay parked, with the parking brake on and the cables clear of the pedals. Plug in the
//! adapter and turn the ignition on, but leave the engine off.
//!
//! 1. `cargo run --example poll -- voltage -p <port>`, and crank the engine once readings
//!    appear. Asks only the adapter, for its own voltage, as fast as it answers. Shows how
//!    far the voltage drops and, if the adapter restarts, whether it says `LV RESET` and
//!    whether echo is on again.
//! 2. `cargo run --example poll -- session -p <port>`, and crank the engine once it says that
//!    the setup is done. Let it run for a few minutes, then turn the ignition off and on.
//!    Runs polling sessions, and starts a new one whenever one ends.
//!
//! Every reply is recorded in `captures/`. The sessions read the VIN and odometer, so run
//! `evoke-obd deidentify` on a transcript before sharing it.

use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use jiff::ZonedDateTime;

use evoke_obd::adapter::{Elm, Response};
use evoke_obd::poll::{Event, PollConfig, PollError, Poller};
use evoke_obd::transcript::{Exchange, Recorder, escape};
use evoke_obd::transport::{SerialTransport, Transport};

/// Longest wait for one voltage reading.
const READING_TIMEOUT: Duration = Duration::from_secs(1);
/// Longest further wait for a reply that timed out, and for each step of getting back in
/// step if it never comes.
const LATE_WAIT: Duration = Duration::from_secs(2);
/// Pause before a new session.
const RETRY_PAUSE: Duration = Duration::from_secs(2);

#[derive(Parser)]
#[command(about = "Check the adapter's voltage or polling sessions on a real car")]
struct Args {
    check: Check,
    /// Serial port, e.g. /dev/cu.usbserial-XXXX (macOS) or /dev/ttyUSB0 (Linux)
    #[arg(short, long, env = "EVOKE_OBD_PORT")]
    port: String,
    #[arg(short, long, env = "EVOKE_OBD_BAUD", default_value_t = 115_200)]
    baud: u32,
    /// How long to run [default: 30 for voltage, 600 for session]
    #[arg(short, long)]
    seconds: Option<u64>,
    /// Transcript to create [default: captures/<check>-check_<date and time>.txt]
    #[arg(long)]
    record: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Check {
    /// The adapter's voltage while cranking
    Voltage,
    /// Polling sessions
    Session,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let (name, seconds) = match args.check {
        Check::Voltage => ("voltage", 30),
        Check::Session => ("session", 600),
    };
    let duration = Duration::from_secs(args.seconds.unwrap_or(seconds));
    let path = args.record.clone().unwrap_or_else(|| {
        let now = ZonedDateTime::now().strftime("%Y%m%d-%H%M%S");
        format!("captures/{name}-check_{now}.txt").into()
    });

    // Open the port first, so that a wrong one leaves no empty transcript.
    let transport = open(&args)?;
    Recorder::create_new(&path).with_context(|| format!("creating {}", path.display()))?;
    match args.check {
        Check::Voltage => voltage(transport, &path, duration)?,
        Check::Session => sessions(&args, transport, &path, duration)?,
    }
    println!("{}", path.display());
    Ok(())
}

fn open(args: &Args) -> Result<SerialTransport> {
    SerialTransport::open(&args.port, args.baud)
        .with_context(|| format!("opening {} at {} baud", args.port, args.baud))
}

/// Another handle for the same transcript. Each writes whole lines at its end.
fn recorder(path: &Path) -> Result<Recorder> {
    Recorder::append(path).with_context(|| format!("opening {}", path.display()))
}

/// Doesn't use [`Elm`] after the setup, because it clears old input before each command,
/// which could hide the message this looks for. Nothing received is dropped here.
fn voltage(transport: SerialTransport, path: &Path, duration: Duration) -> Result<()> {
    const COMMAND: &str = "ATRV";
    let mut elm = Elm::new(transport).with_recorder(recorder(path)?);
    elm.init().context("setting up the adapter")?;
    let mut transport = elm.into_transport();
    let mut rec = recorder(path)?;

    let start = Instant::now();
    let mut buffer = Vec::new();
    let mut readings: Vec<f32> = Vec::new();
    let (mut zeros, mut timeouts, mut resets, mut echoes) = (0, 0, 0, 0);
    let mut longest = Duration::ZERO;
    let mut second: Vec<f32> = Vec::new();
    let mut seconds_shown = 0;
    // Set if the adapter stopped answering and the check had to end early.
    let mut lost = false;

    println!("crank the engine now ({} s)", duration.as_secs());
    while start.elapsed() < duration && !lost {
        let sent = Instant::now();
        transport.write_all(format!("{COMMAND}\r").as_bytes())?;
        let mut signs = Signs::default();
        let (text, timed_out) = read_reply(
            &mut transport,
            &mut buffer,
            sent + READING_TIMEOUT,
            |so_far| signs.look(COMMAND, so_far, start),
        )?;
        longest = longest.max(sent.elapsed());
        let at = start.elapsed().as_secs_f64();
        rec.record(&Exchange {
            command: COMMAND.into(),
            response: text.clone(),
            timed_out,
            late: None,
        })?;

        if timed_out {
            rec.comment(&format!("at {at:.3} s"))?;
            timeouts += 1;
            println!("{at:7.2} s  no complete reply: `{}`", escape(&text));
            // Nothing may be sent before the adapter is done with this command, or each
            // later reply would be taken for the one to the next request.
            let (rest, unfinished) =
                read_reply(&mut transport, &mut buffer, late_deadline(), |so_far| {
                    signs.look(COMMAND, &format!("{text}{so_far}"), start)
                })?;
            let whole = text + &rest;
            if unfinished {
                if !rest.is_empty() {
                    rec.comment(&format!("discarded: {}", escape(&rest)))?;
                }
                lost = !resync(
                    &mut transport,
                    &mut buffer,
                    &mut rec,
                    &mut signs,
                    whole,
                    start,
                )?;
            } else {
                // Not a reading: when it was measured is uncertain.
                rec.record_late(&rest)?;
            }
            resets += u32::from(signs.reset);
            echoes += u32::from(signs.echo);
            continue;
        }
        resets += u32::from(signs.reset);
        echoes += u32::from(signs.echo);
        rec.comment(&format!("at {at:.3} s"))?;
        let whole = text;
        match volts(&Response::parse(COMMAND, &whole)) {
            // The adapter sometimes says this for no known reason.
            Some(0.0) => zeros += 1,
            Some(v) => {
                readings.push(v);
                second.push(v);
            }
            None if whole.contains("LV RESET") => {}
            None => println!("{at:7.2} s  not a voltage: `{}`", escape(&whole)),
        }
        if start.elapsed().as_secs() > seconds_shown {
            seconds_shown = start.elapsed().as_secs();
            let (low, count) = (lowest(&second), second.len());
            println!("{at:7.2} s  lowest {low}  ({count} readings)");
            second.clear();
        }
    }

    println!();
    println!(
        "readings:        {}, lowest {}",
        readings.len(),
        lowest(&readings)
    );
    println!("0.0V readings:   {zeros} (not counted above)");
    println!("timeouts:        {timeouts}");
    println!("longest wait:    {} ms", longest.as_millis());
    println!("LV RESET:        {resets}");
    println!("echo on again:   {}", if echoes > 0 { "yes" } else { "no" });
    if lost {
        println!("The adapter stopped answering, so the check ended early.");
    }
    if resets == 0 && echoes == 0 && lost {
        println!("It may have restarted without saying so: this result is inconclusive.");
    } else if resets == 0 && echoes == 0 {
        println!("The adapter didn't restart, so this says nothing about echo after a reset.");
    }
    Ok(())
}

fn late_deadline() -> Instant {
    Instant::now() + LATE_WAIT
}

/// Signs that the adapter restarted, in what has arrived since one command was sent.
#[derive(Default)]
struct Signs {
    reset: bool,
    echo: bool,
}

impl Signs {
    /// Look at `text`, which starts where the reply to `command` does. Shows each sign the
    /// first time, with the time since `start`, so call it as soon as `text` arrives.
    fn look(&mut self, command: &str, text: &str, start: Instant) {
        let at = start.elapsed().as_secs_f64();
        if !self.reset && text.contains("LV RESET") {
            self.reset = true;
            println!("{at:7.2} s  LV RESET: `{}`", escape(text));
        }
        if !self.echo && text.trim_start().starts_with(command) {
            self.echo = true;
            println!("{at:7.2} s  echo is on: `{}`", escape(text));
        }
    }
}

/// For a reply that never came: interrupt the adapter, then send a command whose answer
/// can't be taken for a voltage and wait for it. `false` if that goes unanswered too.
/// `unfinished` is what arrived of the reply: a message can continue after the interrupt.
fn resync(
    transport: &mut SerialTransport,
    buffer: &mut Vec<u8>,
    rec: &mut Recorder,
    signs: &mut Signs,
    mut unfinished: String,
    start: Instant,
) -> Result<bool> {
    const PROBE: &str = "ATI";
    // A space stops a command in progress, and an idle adapter ignores it.
    transport.write_all(b" ")?;
    let (text, timed_out) = read_reply(transport, buffer, late_deadline(), |so_far| {
        signs.look("ATRV", &format!("{unfinished}{so_far}"), start)
    })?;
    unfinished.push_str(&text);
    if !timed_out {
        unfinished.clear();
    }
    if !text.is_empty() {
        rec.comment(&format!("discarded: {}", escape(&text)))?;
    }

    transport.write_all(format!("{PROBE}\r").as_bytes())?;
    let deadline = late_deadline();
    loop {
        let (text, timed_out) = read_reply(transport, buffer, deadline, |so_far| {
            // The probe's echo starts its own reply; a message may have started before it.
            signs.look(PROBE, so_far, start);
            signs.look("ATRV", &format!("{unfinished}{so_far}"), start);
        })?;
        unfinished.push_str(&text);
        if !timed_out {
            unfinished.clear();
        }
        if !timed_out && text.contains("ELM327") {
            rec.record(&Exchange {
                command: PROBE.into(),
                response: text,
                timed_out,
                late: None,
            })?;
            return Ok(true);
        }
        if !text.is_empty() {
            rec.comment(&format!("discarded: {}", escape(&text)))?;
        }
        if timed_out {
            return Ok(false);
        }
    }
}

/// Everything up to the next `>`, or what arrived before `deadline` and `true`. `arriving`
/// is shown the reply so far after every read, so it sees text as soon as it is there.
fn read_reply(
    transport: &mut SerialTransport,
    buffer: &mut Vec<u8>,
    deadline: Instant,
    mut arriving: impl FnMut(&str),
) -> Result<(String, bool)> {
    let mut chunk = [0; 256];
    loop {
        buffer.retain(|&b| b != 0);
        let prompt = buffer.iter().position(|&b| b == b'>');
        arriving(&String::from_utf8_lossy(
            &buffer[..prompt.unwrap_or(buffer.len())],
        ));
        if let Some(prompt) = prompt {
            let text = String::from_utf8_lossy(&buffer[..prompt]).into_owned();
            buffer.drain(..=prompt);
            return Ok((text, false));
        }
        if Instant::now() >= deadline {
            let text = String::from_utf8_lossy(buffer).into_owned();
            buffer.clear();
            return Ok((text, true));
        }
        let n = transport.read(&mut chunk)?;
        buffer.extend_from_slice(&chunk[..n]);
    }
}

fn volts(response: &Response) -> Option<f32> {
    match response {
        Response::Text(lines) => match lines.as_slice() {
            [line] => line.trim_end_matches(['V', 'v']).trim().parse().ok(),
            _ => None,
        },
        _ => None,
    }
}

fn lowest(readings: &[f32]) -> String {
    let lowest = readings.iter().copied().reduce(f32::min);
    lowest.map_or("-".into(), |v| format!("{v:.1} V"))
}

/// What the sessions reported.
#[derive(Default)]
struct Counts {
    samples: usize,
    rejected: usize,
    timeouts: usize,
    late: usize,
    splits: usize,
    /// Time from sending a request to its complete reply, for samples.
    latencies: Vec<Duration>,
}

impl Counts {
    /// Count `event`. Returns what to show, unless it is a sample.
    fn add(&mut self, event: &Event) -> Option<String> {
        match event {
            Event::Sample { reply, .. } => {
                self.samples += 1;
                self.latencies.push(reply.timing.total());
                None
            }
            Event::Rejected {
                request,
                reply,
                problem,
            } => {
                self.rejected += 1;
                let text = escape(&reply.text);
                Some(format!("{request} rejected, {problem}: `{text}`"))
            }
            Event::Timeout {
                request, partial, ..
            } => {
                self.timeouts += 1;
                Some(format!("{request} timed out: `{}`", escape(partial)))
            }
            Event::Late(late) => {
                self.late += 1;
                let ms = late.latency().as_millis();
                let text = escape(&late.text);
                Some(format!(
                    "late reply to {} after {ms} ms: `{text}`",
                    late.command
                ))
            }
            // Not shown, since it identifies the car.
            Event::Vehicle { vin } => vin.is_none().then(|| "the VIN couldn't be read".into()),
            Event::Split { request } => {
                self.splits += 1;
                Some(format!("{request} split up"))
            }
        }
    }

    fn show(&mut self) {
        println!("samples:         {}", self.samples);
        println!("rejected:        {}", self.rejected);
        println!(
            "timeouts:        {}, late replies {}",
            self.timeouts, self.late
        );
        println!("split requests:  {}", self.splits);
        self.latencies.sort();
        if let (Some(median), Some(max)) = (
            self.latencies.get(self.latencies.len() / 2),
            self.latencies.last(),
        ) {
            let (median, max) = (median.as_millis(), max.as_millis());
            println!("time per sample: median {median} ms, longest {max} ms");
        }
    }
}

fn sessions(
    args: &Args,
    transport: SerialTransport,
    path: &Path,
    duration: Duration,
) -> Result<()> {
    let start = Instant::now();
    let mut counts = Counts::default();
    let mut notes = recorder(path)?;
    let mut elm = Some(Elm::new(transport).with_recorder(recorder(path)?));
    let mut number = 0;

    while start.elapsed() < duration {
        let mut show = |text: &str| -> Result<()> {
            let text = format!("{:.2} s: {text}", start.elapsed().as_secs_f64());
            println!("{text}");
            notes.comment(&text)?;
            Ok(())
        };
        // The connection is gone after an I/O error.
        let adapter = match elm.take() {
            Some(elm) => Ok(elm),
            None => open(args).and_then(|t| Ok(Elm::new(t).with_recorder(recorder(path)?))),
        };
        let mut adapter = match adapter {
            Ok(adapter) => adapter,
            Err(e) => {
                show(&format!("{e:#}"))?;
                sleep(RETRY_PAUSE);
                continue;
            }
        };
        number += 1;
        show(&format!("session {number} starting"))?;
        match session(&mut adapter, path, start, duration, &mut counts) {
            Ok(()) => {
                show("session finished")?;
                break;
            }
            Err(e) => {
                show(&format!("session ended: {e:#}"))?;
                let lost = e.chain().any(|e| e.is::<std::io::Error>());
                elm = (!lost).then_some(adapter);
                sleep(RETRY_PAUSE);
            }
        }
    }

    println!();
    println!("sessions:        {number}");
    counts.show();
    Ok(())
}

/// Poll until `duration` after `start`, or until the session fails.
fn session(
    elm: &mut Elm<SerialTransport>,
    path: &Path,
    start: Instant,
    duration: Duration,
    counts: &mut Counts,
) -> Result<()> {
    let began = Instant::now();
    let mut notes = recorder(path)?;
    let mut progress = Instant::now();
    let on_event = |event: Event| {
        let at = start.elapsed().as_secs_f64();
        let text = counts.add(&event);
        if let Some(text) = &text {
            println!("{at:.2} s: {text}");
        } else if progress.elapsed() >= Duration::from_secs(10) {
            progress = Instant::now();
            println!("{at:.2} s: {} samples so far", counts.samples);
        }
        // The transcript already has the reply itself.
        if let Err(e) = notes.comment(&format!("at {at:.3} s")) {
            eprintln!("writing the transcript: {e}");
        }
    };
    let mut poller = Poller::start(elm, &PollConfig::default(), on_event)?;
    println!(
        "{:.2} s: setup done in {:.1} s, polling",
        start.elapsed().as_secs_f64(),
        began.elapsed().as_secs_f64()
    );
    while start.elapsed() < duration {
        poller.step()?;
    }
    poller.finish().map_err(PollError::from)?;
    Ok(())
}
