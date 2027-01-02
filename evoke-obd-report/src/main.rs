use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use evoke_obd_report::log::Log;
use evoke_obd_report::{csv, summary};
use jiff::tz::TimeZone;

/// Show what the logs of evoke-obd-logger hold. Logs are only read, never changed.
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show codes, misfires and the range of every signal
    Summary {
        #[arg(required = true)]
        logs: Vec<PathBuf>,
    },
    /// Write every reading to a CSV file, for spreadsheets and charts
    ///
    /// There is a row per reply and a column per signal. The VIN isn't included.
    Export {
        #[arg(required = true)]
        logs: Vec<PathBuf>,
        /// Existing folder for the files [default: next to each log]
        #[arg(short, long)]
        dir: Option<PathBuf>,
        /// Replace files that exist
        #[arg(short, long)]
        force: bool,
    },
}

fn main() -> ExitCode {
    let command = Args::parse().command;
    let (Command::Summary { logs } | Command::Export { logs, .. }) = &command;
    let mut code = ExitCode::SUCCESS;
    // One bad log shouldn't keep the others from being used.
    for log in logs {
        let result = match &command {
            Command::Summary { .. } => show(log),
            Command::Export { dir, force, .. } => export(log, logs, dir.as_deref(), *force),
        };
        if let Err(e) = result {
            eprintln!("{}: {e:#}", log.display());
            code = ExitCode::FAILURE;
        }
    }
    code
}

fn show(path: &Path) -> Result<()> {
    let summary = summary::summarize(&Log::read(path)?, &TimeZone::system());
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    print(&format!("{name}\n{summary}\n"))
}

/// `logs` are all that were given, including the one at `path`.
fn export(path: &Path, logs: &[PathBuf], dir: Option<&Path>, force: bool) -> Result<()> {
    let log = Log::read(path)?;
    let mut target = path.with_extension("csv");
    if let (Some(dir), Some(name)) = (dir, target.file_name()) {
        target = dir.join(name);
    }
    if is_any_of(&target, logs) {
        bail!("{} is a log, so it can't be replaced", target.display());
    }
    let table = csv::export(&log);
    write(&target, &table, force)
        .map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => anyhow::anyhow!("it exists, use --force to replace it"),
            _ => e.into(),
        })
        .with_context(|| format!("writing {}", target.display()))?;
    if !log.clock.is_set {
        eprintln!(
            "{}: the clock was never set, so the dates may be wrong",
            path.display()
        );
    }
    print(&format!("{}\n", target.display()))
}

/// Whether `path` leads to one of `logs`, also through a link or with another spelling.
fn is_any_of(path: &Path, logs: &[PathBuf]) -> bool {
    // If it can't be resolved, there is no file yet.
    path.canonicalize().is_ok_and(|path| {
        let mut logs = logs.iter().filter_map(|log| log.canonicalize().ok());
        logs.any(|log| log == path)
    })
}

/// Always to a new file. Writing to an existing one could change a log that it is a link to.
fn write(path: &Path, text: &str, replace: bool) -> io::Result<()> {
    if replace {
        match fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    File::create_new(path)?.write_all(text.as_bytes())
}

/// Like `print!`, but fine with a reader such as `head` that stops early.
fn print(text: &str) -> Result<()> {
    match io::stdout().write_all(text.as_bytes()) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}
