use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::Parser;
use clap::builder::NonEmptyStringValueParser;
use evoke_obd::adapter::Elm;
use evoke_obd::poll::{PollConfig, SystemClock};
use evoke_obd::transport::SerialTransport;
use evoke_obd_logger::light::Light;
use evoke_obd_logger::log::Log;
use evoke_obd_logger::run::Run;
use evoke_obd_logger::sessions;
use evoke_obd_logger::writer::Writer;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::flag;

/// Log everything the engine ECU offers until stopped. Only reads; never clears codes.
///
/// Waits for the adapter and the car if they aren't there. The logs hold the VIN.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Serial port. On Linux, prefer the fixed name in /dev/serial/by-id/
    #[arg(short, long, env = "EVOKE_OBD_PORT", value_parser = NonEmptyStringValueParser::new())]
    port: String,
    #[arg(short, long, env = "EVOKE_OBD_BAUD", default_value_t = 115_200)]
    baud: u32,
    /// Folder for the logs, created if needed
    #[arg(short, long, env = "EVOKE_OBD_LOG_DIR", default_value = "logs")]
    log_dir: PathBuf,
    /// LED that shows whether data is being saved, as a folder in /sys/class/leds/. None if
    /// empty
    #[arg(
        long,
        env = "EVOKE_OBD_LED",
        default_value = "",
        hide_default_value = true
    )]
    led: String,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let config = PollConfig::default();
    config.validate()?;
    // Also done when a file is created, but a wrong folder should be noticed now.
    fs::create_dir_all(&args.log_dir)
        .with_context(|| format!("creating {}", args.log_dir.display()))?;

    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        // The first one asks to stop, and a second one stops at once. In this order, or the
        // first would do both.
        flag::register_conditional_shutdown(signal, 1, Arc::clone(&stop))?;
        flag::register(signal, Arc::clone(&stop))?;
    }

    let run = Run::start((&config).into());
    let light = open_light(&args.led);
    let log = Log::new(&args.log_dir, run);
    let writer = Writer::start(log, light).context("starting the writer")?;
    let open = || {
        let transport = SerialTransport::open(&args.port, args.baud)
            .map_err(|e| format!("opening {}: {e}", args.port))?;
        Ok(Elm::new(transport))
    };
    sessions::run(open, &config, &SystemClock, &writer, &stop);
    writer.finish().context("writing the log")
}

/// Logging works without it, so problems are only mentioned.
fn open_light(folder: &str) -> Option<Light> {
    if folder.is_empty() {
        return None;
    }
    Light::open(Path::new(folder), Instant::now())
        .inspect_err(|e| eprintln!("no status light, opening {folder}: {e}"))
        .ok()
}
