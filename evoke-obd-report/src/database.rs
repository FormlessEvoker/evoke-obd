//! Decoded logs in a SQLite database, for looking at many of them together.
//!
//! The tables are in `schema.sql`. The logs remain the original: the database can be deleted and
//! made again from them at any time. Unlike the other outputs, it holds the car's VIN.

use std::path::Path;

use evoke_obd::decode::{Code, Decoded, Reading, Value};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::log::{Log, Problems, Sample};

const SCHEMA: &str = include_str!("schema.sql");
/// Raise this with every change to the schema.
const VERSION: i32 = 1;
/// Marks the file as ours, "evok" in ASCII.
const APPLICATION_ID: i32 = 0x6576_6F6B;

#[derive(Debug, thiserror::Error)]
pub enum DatabaseError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("it is a database of another program")]
    Foreign,
    #[error(
        "its tables have version {0}, but this program uses version {VERSION}. Import all logs \
         into a new file"
    )]
    Version(i32),
    #[error("a time in the log is too large")]
    Time,
}

pub struct Database {
    connection: Connection,
}

/// What [`Database::import`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Imported {
    /// Live values.
    pub readings: usize,
    /// The log was in the database before.
    pub replaced: bool,
}

impl Database {
    /// Open the database at `path`, or create it. A file of another program isn't changed.
    pub fn open(path: &Path) -> Result<Self, DatabaseError> {
        let mut connection = Connection::open(path)?;
        connection.pragma_update(None, "foreign_keys", true)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let number = |sql| tx.query_row(sql, [], |row| row.get::<_, i32>(0));
        let id = number("PRAGMA application_id")?;
        let version = number("PRAGMA user_version")?;
        let objects = number("SELECT count(*) FROM sqlite_schema")?;
        match (id, version, objects) {
            (APPLICATION_ID, VERSION, _) => {}
            (APPLICATION_ID, other, _) => return Err(DatabaseError::Version(other)),
            (0, 0, 0) => {
                tx.execute_batch(SCHEMA)?;
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", VERSION)?;
            }
            _ => return Err(DatabaseError::Foreign),
        }
        tx.commit()?;
        Ok(Self { connection })
    }

    /// Add `log`, or replace what an earlier import of it left. If this fails, nothing changes.
    ///
    /// The same log is recognized by its header, whatever the file is called now.
    pub fn import(&mut self, log: &Log, file_name: &str) -> Result<Imported, DatabaseError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (log_id, replaced) = add_log(&tx, log, file_name)?;
        add_problems(&tx, log_id, &log.problems)?;
        let mut readings = 0;
        for sample in &log.samples {
            readings += add_sample(&tx, log_id, sample)?;
        }
        tx.commit()?;
        Ok(Imported { readings, replaced })
    }
}

/// Returns the log's id, and whether it was there before.
fn add_log(tx: &Transaction, log: &Log, file_name: &str) -> Result<(i64, bool), DatabaseError> {
    let origin = &log.origin;
    let boot_id = origin.boot_id.as_deref().unwrap_or("");
    let noted_start = origin.noted_start.as_millisecond();
    let vehicle: Option<i64> = match &origin.vin {
        Some(vin) => {
            tx.execute("INSERT OR IGNORE INTO vehicles (vin) VALUES (?1)", [vin])?;
            let id = "SELECT id FROM vehicles WHERE vin = ?1";
            Some(tx.query_row(id, [vin], |row| row.get(0))?)
        }
        None => None,
    };
    let old: Option<i64> = tx
        .query_row(
            "SELECT id FROM logs WHERE noted_start_ms = ?1 AND boot_id = ?2 AND number = ?3
             AND vehicle_id IS ?4",
            params![noted_start, boot_id, origin.number, vehicle],
            |row| row.get(0),
        )
        .optional()?;
    // With everything that belongs to it.
    tx.execute("DELETE FROM logs WHERE id = ?1", [old])?;

    let problems = &log.problems;
    tx.execute(
        "INSERT INTO logs (id, vehicle_id, file_name, number, boot_id, noted_start_ms, started_ms,
             clock_set, rejected, timeouts, dropped, cut_short)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            old, // A new one if NULL.
            vehicle,
            file_name,
            origin.number,
            boot_id,
            noted_start,
            log.clock.at(0).as_millisecond(),
            log.clock.is_set,
            count(problems.rejected),
            count(problems.timeouts),
            count(problems.dropped),
            problems.cut_short,
        ],
    )?;
    Ok((tx.last_insert_rowid(), old.is_some()))
}

fn add_problems(tx: &Transaction, log_id: i64, problems: &Problems) -> Result<(), DatabaseError> {
    let mut insert =
        tx.prepare_cached("INSERT INTO problems (log_id, kind, message) VALUES (?1, ?2, ?3)")?;
    for message in &problems.errors {
        insert.execute(params![log_id, "error", message])?;
    }
    for message in &problems.undecoded {
        insert.execute(params![log_id, "undecoded", message])?;
    }
    for number in &problems.broken_lines {
        insert.execute(params![log_id, "broken line", format!("line {number}")])?;
    }
    Ok(())
}

/// Returns the number of live values.
fn add_sample(tx: &Transaction, log_id: i64, sample: &Sample) -> Result<usize, DatabaseError> {
    let t_ms = i64::try_from(sample.t_ms).map_err(|_| DatabaseError::Time)?;
    let at = (log_id, sample.session, t_ms);
    match &sample.decoded {
        Decoded::Live(readings) => {
            add_readings(tx, "readings", at, readings)?;
            return Ok(readings.len());
        }
        Decoded::FreezeFrame(readings) => add_readings(tx, "freeze_frames", at, readings)?,
        Decoded::StoredCodes(codes) => add_codes(tx, "stored", at, codes)?,
        Decoded::PendingCodes(codes) => add_codes(tx, "pending", at, codes)?,
        Decoded::FreezeFrameCode(code) => add_codes(tx, "freeze frame", at, code.as_slice())?,
        Decoded::Misfires(m) => {
            tx.prepare_cached(
                "INSERT INTO misfires (log_id, session, t_ms, cylinder, this_cycle, average)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                at.0,
                at.1,
                at.2,
                m.cylinder,
                m.this_cycle,
                m.average
            ])?;
        }
        // The log's header has the VIN.
        Decoded::Vin(_) | Decoded::Other => {}
    }
    Ok(0)
}

/// Log, session and time.
type At = (i64, u32, i64);

fn add_readings(
    tx: &Transaction,
    table: &str,
    (log_id, session, t_ms): At,
    readings: &[Reading],
) -> Result<(), DatabaseError> {
    let mut insert = tx.prepare_cached(&format!(
        "INSERT INTO {table} (log_id, session, t_ms, signal_id, number, text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)"
    ))?;
    for reading in readings {
        let signal_id = signal_id(tx, reading)?;
        let (number, text) = match &reading.value {
            Value::Number(n) => (Some(n), None),
            Value::Text(text) => (None, Some(text)),
        };
        insert.execute(params![log_id, session, t_ms, signal_id, number, text])?;
    }
    Ok(())
}

fn signal_id(tx: &Transaction, reading: &Reading) -> rusqlite::Result<i64> {
    let signal = params![reading.name, reading.unit];
    let known = tx
        .prepare_cached("SELECT id FROM signals WHERE name = ?1 AND unit = ?2")?
        .query_row(signal, |row| row.get(0))
        .optional()?;
    if let Some(id) = known {
        return Ok(id);
    }
    tx.execute("INSERT INTO signals (name, unit) VALUES (?1, ?2)", signal)?;
    Ok(tx.last_insert_rowid())
}

fn add_codes(
    tx: &Transaction,
    kind: &str,
    (log_id, session, t_ms): At,
    codes: &[Code],
) -> Result<(), DatabaseError> {
    tx.prepare_cached(
        "INSERT INTO code_reads (log_id, session, t_ms, kind) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![log_id, session, t_ms, kind])?;
    let read_id = tx.last_insert_rowid();
    let mut insert = tx.prepare_cached("INSERT INTO codes (read_id, code) VALUES (?1, ?2)")?;
    for code in codes {
        insert.execute(params![read_id, code.to_string()])?;
    }
    Ok(())
}

/// SQLite has no unsigned numbers.
fn count(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}
