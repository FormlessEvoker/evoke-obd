use std::fs::{self, OpenOptions};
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
            Command::Export { dir, force, .. } => export(log, dir.as_deref(), *force),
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

fn export(path: &Path, dir: Option<&Path>, force: bool) -> Result<()> {
    let log = Log::read(path)?;
    let mut target = path.with_extension("csv");
    if let (Some(dir), Some(name)) = (dir, target.file_name()) {
        target = dir.join(name);
    }
    // Never the log itself, even if it has an unusual name.
    if target == path {
        bail!("the log is named like the file to write");
    }
    let table = csv::export(&log);
    if force {
        fs::write(&target, table)
    } else {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target);
        file.and_then(|mut f| f.write_all(table.as_bytes()))
    }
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

/// Like `print!`, but fine with a reader such as `head` that stops early.
fn print(text: &str) -> Result<()> {
    match io::stdout().write_all(text.as_bytes()) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}
