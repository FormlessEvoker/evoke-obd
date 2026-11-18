use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};

use evoke_obd::adapter::{Elm, Response};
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
