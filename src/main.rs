use std::fs::File;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{Args, Parser, Subcommand};
use jiff::ZonedDateTime;

use evoke_obd::adapter::{Elm, Response};
use evoke_obd::capture::{self, Event, Ignition, Metadata, Vehicle};
use evoke_obd::deidentify::Cleaned;
use evoke_obd::support::{ReadRequest, Service};
use evoke_obd::transcript::{self, Recorder};
use evoke_obd::transport::{self, ReplayTransport, SerialTransport, Transport};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List serial ports
    Ports,
    /// Interactive session: type AT/ST/OBD commands, see raw adapter responses
    Raw {
        #[command(flatten)]
        conn: Connection,
        #[command(flatten)]
        rec: Recording,
        /// Run the init sequence (ATZ, ATE0, ATL0, ATS1, ATH0) first
        #[arg(long)]
        init: bool,
        /// Also print how each response was parsed
        #[arg(long)]
        show_parsed: bool,
    },
    /// Show adapter identity, battery voltage and protocol
    Info {
        #[command(flatten)]
        conn: Connection,
        #[command(flatten)]
        rec: Recording,
    },
    /// Record a labelled transcript of everything the car offers, without changing anything
    ///
    /// Missing vehicle details are prompted for. Never clears codes (no mode 04).
    Capture {
        #[command(flatten)]
        conn: Connection,
        #[command(flatten)]
        args: CaptureArgs,
    },
    /// Write a copy of a transcript without the VIN and other identifying data
    ///
    /// The original isn't changed. Writes nothing if part of the transcript can't be
    /// checked. Keep vehicle names out of the output's file name.
    Deidentify {
        /// Transcript from `capture` or `--record`
        input: PathBuf,
        /// File to create [default: deidentified.txt, or -2, -3, ..., next to the input]
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Args)]
struct CaptureArgs {
    #[arg(long)]
    make: Option<String>,
    #[arg(long)]
    model: Option<String>,
    /// Model year
    #[arg(long)]
    year: Option<u16>,
    /// off: key in, not turned; on: key on, engine off; running: engine on
    #[arg(long, value_parser = ignition_parser())]
    ignition: Option<Ignition>,
    /// Directory for finished captures
    #[arg(long, default_value = "captures")]
    out_dir: PathBuf,
    /// Start without waiting for Enter (the car must already be in the declared state)
    #[arg(short, long)]
    yes: bool,
}

fn ignition_parser() -> impl TypedValueParser<Value = Ignition> {
    PossibleValuesParser::new(Ignition::ALL.map(Ignition::as_str)).map(|s| {
        s.parse::<Ignition>()
            .expect("restricted to possible values")
    })
}

#[derive(Args)]
struct Connection {
    /// Serial port, e.g. /dev/cu.usbserial-XXXX (macOS) or /dev/ttyUSB0 (Linux)
    #[arg(
        short,
        long,
        env = "EVOKE_OBD_PORT",
        required_unless_present = "replay"
    )]
    port: Option<String>,
    #[arg(short, long, env = "EVOKE_OBD_BAUD", default_value_t = 115_200)]
    baud: u32,
    /// Replay a recorded transcript instead of opening a port (takes precedence over --port)
    #[arg(long)]
    replay: Option<PathBuf>,
    /// Seconds to wait for the adapter's prompt
    #[arg(long, default_value_t = 5.0)]
    timeout: f64,
}

impl Connection {
    fn open(&self) -> Result<Elm<Box<dyn Transport>>> {
        let transport: Box<dyn Transport> = match (&self.replay, &self.port) {
            (Some(path), _) => {
                let exchanges = transcript::load(path)
                    .with_context(|| format!("loading transcript {}", path.display()))?;
                Box::new(ReplayTransport::new(exchanges))
            }
            (None, Some(port)) => Box::new(
                SerialTransport::open(port, self.baud)
                    .with_context(|| format!("opening {port} at {} baud", self.baud))?,
            ),
            (None, None) => unreachable!("clap requires --port or --replay"),
        };
        Ok(Elm::new(transport).with_timeout(Duration::from_secs_f64(self.timeout)))
    }
}

#[derive(Args)]
struct Recording {
    /// Append every exchange to this transcript file
    #[arg(long)]
    record: Option<PathBuf>,
}

impl Recording {
    fn attach<T: Transport>(&self, elm: Elm<T>) -> Result<Elm<T>> {
        let Some(path) = &self.record else {
            return Ok(elm);
        };
        let rec = Recorder::append(path)
            .with_context(|| format!("opening transcript {}", path.display()))?;
        Ok(elm.with_recorder(rec))
    }
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Ports => ports(),
        Command::Raw {
            conn,
            rec,
            init,
            show_parsed,
        } => raw(&conn, &rec, init, show_parsed),
        Command::Info { conn, rec } => info(&conn, &rec),
        Command::Capture { conn, args } => capture(&conn, &args),
        Command::Deidentify { input, output } => deidentify(&input, output.as_deref()),
    }
}

fn ports() -> Result<()> {
    let ports = transport::list_ports().context("listing serial ports")?;
    if ports.is_empty() {
        println!("no serial ports found");
    }
    for p in ports {
        let detail = match p.port_type {
            serialport::SerialPortType::UsbPort(u) => format!(
                "USB {:04x}:{:04x} {} {}",
                u.vid,
                u.pid,
                u.manufacturer.unwrap_or_default(),
                u.product.unwrap_or_default()
            ),
            other => format!("{other:?}"),
        };
        println!("{}\t{}", p.port_name, detail.trim());
    }
    Ok(())
}

fn raw(conn: &Connection, rec: &Recording, init: bool, show_parsed: bool) -> Result<()> {
    let mut elm = rec.attach(conn.open()?)?;
    if init {
        elm.init().context("init sequence")?;
        eprintln!("(initialized)");
    }
    eprintln!("type commands (e.g. ATI, ATRV, 0100); 'quit' or Ctrl-D to exit");

    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    loop {
        print!("> ");
        io::stdout().flush()?;
        let Some(line) = lines.next().transpose()? else {
            break;
        };
        let cmd = line.trim();
        if cmd.is_empty() {
            continue;
        }
        if matches!(cmd, "quit" | "exit") {
            break;
        }
        match elm.send_raw(cmd) {
            Ok(resp) => {
                for l in resp.split(['\r', '\n']).filter(|l| !l.trim().is_empty()) {
                    println!("{l}");
                }
                if show_parsed {
                    println!("  = {:?}", Response::parse(cmd, &resp));
                }
            }
            Err(e) => eprintln!("error: {e}"),
        }
    }
    Ok(())
}

fn info(conn: &Connection, rec: &Recording) -> Result<()> {
    let mut elm = rec.attach(conn.open()?)?;
    elm.init().context("init sequence")?;
    let id = elm.identify()?;
    println!("adapter:  {}", id.elm_id);
    println!(
        "stn:      {}",
        id.stn_id.as_deref().unwrap_or("(not an STN adapter)")
    );
    println!("voltage:  {:.1} V", elm.voltage()?);
    println!("protocol: {}", elm.protocol()?);
    Ok(())
}

fn capture(conn: &Connection, args: &CaptureArgs) -> Result<()> {
    let dir = &args.out_dir;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    warn_leftovers(dir);

    // Open the port first so a wrong port fails before any questions.
    let mut elm = conn.open()?;

    let mut input = Prompter::new();
    let make = input.text("Make", "make", args.make.as_deref())?;
    let model = input.text("Model", "model", args.model.as_deref())?;
    let year = input.parse("Model year", "year", args.year)?;
    let vehicle = Vehicle::new(&make, &model, year)?;
    if !vehicle.year_is_plausible(ZonedDateTime::now().year()) {
        eprintln!(
            "warning: model year {} is outside 1996 to next year; continuing",
            vehicle.year()
        );
    }
    let ignition = input.parse("Ignition (off/on/running)", "ignition", args.ignition)?;

    eprintln!("\n{}", ignition.instruction());
    if !args.yes && conn.replay.is_none() {
        if !input.interactive {
            bail!("stdin is not a terminal: pass --yes once the car is in the declared state");
        }
        input.line("Press Enter when ready (Ctrl-C to abort)")?;
    }

    let meta = Metadata {
        vehicle,
        ignition,
        started: ZonedDateTime::now(),
    };
    let tmp = dir.join(meta.temp_name());
    let mut rec =
        Recorder::create_new(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    rec.comment(&meta.header())?;
    elm = elm.with_recorder(rec);

    let result = capture::run(&mut elm, print_event);
    drop(elm); // close the transcript before renaming it

    let stem = meta.file_stem();
    match result {
        Ok(summary) => {
            let path = capture::finalize(&tmp, dir, &stem, "")
                .with_context(|| format!("renaming {}", tmp.display()))?;
            eprintln!();
            if let Some(a) = &summary.adapter {
                let stn = a.stn_id.as_deref().unwrap_or("not STN");
                eprintln!("adapter:    {} / {stn}", a.elm_id);
            }
            let responders = match summary.responders.as_slice() {
                [] => "none".to_string(),
                ids => ids.join(", "),
            };
            eprintln!("responders: {responders} (answered 0100)");
            if summary.no_ecu {
                eprintln!(
                    "note: no ECU answered, so the capture ended early. That is normal on some \
                     cars with the key off; otherwise check the ignition and the plug"
                );
            }
            let count = |service| summary.support.ids(service).len();
            eprintln!(
                "supported:  {} live signals, {} freeze-frame signals, {} monitors, \
                 {} kinds of vehicle information",
                count(Service::LiveData),
                count(Service::FreezeFrame),
                count(Service::Monitors),
                count(Service::VehicleInfo),
            );
            let unknown = &summary.support.unknown;
            if !unknown.is_empty() {
                let requests: Vec<_> = unknown.iter().map(ReadRequest::as_str).collect();
                eprintln!(
                    "note: no usable answer to {}, so the capture may lack data the car has",
                    requests.join(", ")
                );
            }
            eprint!("commands:   {} answered", summary.answered);
            if summary.timeouts.is_empty() {
                eprintln!();
            } else {
                eprintln!(
                    ", {} timed out ({})",
                    summary.timeouts.len(),
                    summary.timeouts.join(", ")
                );
            }
            println!("{}", path.display());
            Ok(())
        }
        Err(e) => {
            let saved = capture::finalize(&tmp, dir, &stem, "-partial")
                .map(|p| p.display().to_string())
                .unwrap_or_else(|re| format!("{} (rename failed: {re})", tmp.display()));
            Err(anyhow::Error::new(e)
                .context(format!("capture stopped; partial transcript: {saved}")))
        }
    }
}

fn deidentify(input: &Path, output: Option<&Path>) -> Result<()> {
    // Error messages leave out the input's contents, but not its name.
    let text = std::fs::read_to_string(input)
        .with_context(|| format!("reading transcript {}", input.display()))?;
    let cleaned = evoke_obd::deidentify::deidentify(&text).context("nothing was written")?;

    let (path, mut file) = match output {
        Some(path) => {
            let file =
                File::create_new(path).with_context(|| format!("creating {}", path.display()))?;
            (path.to_path_buf(), file)
        }
        None => create_deidentified(input.parent().unwrap_or(Path::new("")))?,
    };
    if let Err(e) = file.write_all(cleaned.text.as_bytes()) {
        let _ = std::fs::remove_file(&path);
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }

    let Cleaned {
        vins,
        calibration_ids,
        blanked,
        comments_removed,
        ..
    } = cleaned;
    eprintln!("VIN replies replaced:     {vins}");
    eprintln!("calibration IDs replaced: {calibration_ids}");
    eprintln!("other replies zeroed:     {blanked}");
    eprintln!("comments removed:         {comments_removed}");
    println!("{}", path.display());
    Ok(())
}

/// Create the first free `deidentified.txt`, `deidentified-2.txt`, ... in `dir`. The
/// input's own name isn't reused: `capture` puts the vehicle and date in it.
fn create_deidentified(dir: &Path) -> Result<(PathBuf, File)> {
    let mut n = 1;
    loop {
        let path = dir.join(match n {
            1 => "deidentified.txt".to_string(),
            n => format!("deidentified-{n}.txt"),
        });
        match File::create_new(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
            Ok(file) => return Ok((path, file)),
        }
    }
}

fn print_event(event: Event) {
    match event {
        Event::Section(title) => eprintln!("== {title}"),
        Event::Sent { command, response } => {
            let brief = match response {
                Response::Ok => "OK".to_string(),
                Response::NoData => "NO DATA".to_string(),
                Response::Unknown => "?".to_string(),
                Response::Error(e) => format!("error: {e:?}"),
                Response::Text(lines) => match lines.as_slice() {
                    [] => String::new(),
                    [one] => one.clone(),
                    [first, rest @ ..] => format!("{first}  (+{} lines)", rest.len()),
                },
            };
            eprintln!("   {command:<10} {brief}");
        }
        Event::Timeout { command, .. } => eprintln!("   {command:<10} TIMEOUT, skipped"),
    }
}

/// Mention in-progress files from runs that were interrupted (e.g. with Ctrl-C).
fn warn_leftovers(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(".tmp-") {
            eprintln!(
                "note: {} is left over from an interrupted capture",
                entry.path().display()
            );
        }
    }
}

/// Reads answers from stdin for values not given as flags.
struct Prompter {
    interactive: bool,
    lines: io::Lines<io::StdinLock<'static>>,
}

impl Prompter {
    fn new() -> Self {
        let stdin = io::stdin();
        Self {
            interactive: stdin.is_terminal(),
            lines: stdin.lock().lines(),
        }
    }

    fn line(&mut self, label: &str) -> Result<String> {
        eprint!("{label}: ");
        io::stderr().flush()?;
        match self.lines.next() {
            Some(line) => Ok(line?.trim().to_string()),
            None => bail!("stdin closed"),
        }
    }

    fn text(&mut self, label: &str, flag: &str, given: Option<&str>) -> Result<String> {
        if let Some(v) = given {
            return Ok(v.to_string());
        }
        if !self.interactive {
            bail!("--{flag} is required when stdin is not a terminal");
        }
        loop {
            let v = self.line(label)?;
            if !capture::slug(&v).is_empty() {
                return Ok(v);
            }
            eprintln!("needs at least one letter or digit");
        }
    }

    fn parse<T>(&mut self, label: &str, flag: &str, given: Option<T>) -> Result<T>
    where
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
    {
        if let Some(v) = given {
            return Ok(v);
        }
        if !self.interactive {
            bail!("--{flag} is required when stdin is not a terminal");
        }
        loop {
            match self.line(label)?.parse() {
                Ok(v) => return Ok(v),
                Err(e) => eprintln!("{e}; try again"),
            }
        }
    }
}
