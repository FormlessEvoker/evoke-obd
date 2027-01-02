use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use evoke_obd_report::database::Database;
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
    /// Put logs into a SQLite database, to compare many of them
    ///
    /// Logs that are in it already are replaced, so importing them again is safe. The database
    /// holds the VIN, to tell cars apart.
    Import {
        #[arg(required = true)]
        logs: Vec<PathBuf>,
        /// The database. Created if it doesn't exist
        #[arg(long, value_name = "FILE")]
        db: PathBuf,
    },
}

fn main() -> ExitCode {
    match Args::parse().command {
        Command::Summary { logs } => for_each(&logs, show),
        Command::Export { logs, dir, force } => {
            for_each(&logs, |log| export(log, &logs, dir.as_deref(), force))
        }
        Command::Import { logs, db } => match open(&db, &logs) {
            Ok(mut database) => for_each(&logs, |log| import(log, &mut database)),
            Err(e) => {
                eprintln!("{}: {e:#}", db.display());
                ExitCode::FAILURE
            }
        },
    }
}

/// One bad log doesn't keep the others from being used.
fn for_each(logs: &[PathBuf], mut action: impl FnMut(&Path) -> Result<()>) -> ExitCode {
    let mut code = ExitCode::SUCCESS;
    for log in logs {
        let result = action(log);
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
    warn_about_clock(path, &log);
    print(&format!("{}\n", target.display()))
}

fn open(db: &Path, logs: &[PathBuf]) -> Result<Database> {
    if is_any_of(db, logs) {
        bail!("it is a log, so it can't be the database");
    }
    // SQLite overwrites and deletes files with these names, next to the file that a link leads to.
    let real = match db.canonicalize() {
        Ok(real) => real,
        Err(_) if db.is_symlink() => bail!("it is a link to a file that can't be found"),
        Err(_) => db.to_owned(), // Not created yet.
    };
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut path = real.clone().into_os_string();
        path.push(suffix);
        let path = PathBuf::from(path);
        if is_any_of(&path, logs) {
            bail!(
                "SQLite would overwrite the log {}, so choose another name",
                path.display()
            );
        }
    }
    Ok(Database::open(db)?)
}

fn import(path: &Path, database: &mut Database) -> Result<()> {
    let log = Log::read(path)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let imported = database.import(&log, &name)?;
    warn_about_clock(path, &log);
    let note = if imported.replaced {
        ", replacing an earlier import"
    } else {
        ""
    };
    print(&format!("{name}: {} readings{note}\n", imported.readings))
}

fn warn_about_clock(path: &Path, log: &Log) {
    if !log.clock.is_set {
        eprintln!(
            "{}: the clock was never set, so the dates may be wrong",
            path.display()
        );
    }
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
