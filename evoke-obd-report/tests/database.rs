//! Imports logs into a database.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use evoke_obd_report::database::{Database, DatabaseError, Imported};
use evoke_obd_report::log::Log;
use rusqlite::Connection;
use rusqlite::types::FromSql;

const VIN: &str = "TESTCAR0000000001";

/// A log of a car that also has a signal with text, misfires, codes and a freeze frame.
fn log(number: u32, vin: Option<&str>) -> String {
    let vin = vin.map_or("null".into(), |vin| format!(r#""{vin}""#));
    let header = format!(
        r#"{{"t_ms":1000,"at":"2026-01-02T03:04:06.000Z","session":1,"type":"header","format":1,"number":{number},"vin":{vin},"boot_id":"b","run_started":"2026-01-02T03:04:05.000Z","clock":{{"checked_ms":1100,"checked_at":"2026-01-02T03:04:06.100Z","hardware":false,"network":true}}}}"#
    );
    let mut lines = vec![header];
    for (t_ms, request, reply) in [
        (2000, "010C", "7E8 04 41 0C 0A F0"),
        (2100, "010D", "7E8 03 41 0D 24"),
        (2250, "010C0D", "7E8 06 41 0C 1A F8 0D 48"),
        (2300, "0103", "7E8 04 41 03 02 00"),
        (
            2400,
            "06A5",
            r"7E8 10 13 46 A5 0B 24 03 1D \r7E8 21 00 00 FF FF A5 0C 24 \r7E8 22 00 44 00 00 FF FF 00",
        ),
        (2500, "03", "7E8 04 43 01 03 04"),
        (2600, "07", "7E8 02 47 00"),
        (2700, "020200", "7E8 05 42 02 00 03 04"),
        (2800, "020C00", "7E8 05 42 0C 00 0C 85"),
        (2900, "ATZ", "ELM327"),
    ] {
        lines.push(format!(
            r#"{{"t_ms":{t_ms},"at":"2026-01-02T03:04:{:06.3}Z","session":1,"type":"sample","request":"{request}","reply":"{reply} \r\r","sent_ms":{t_ms},"first_data_ms":{t_ms},"complete_ms":{t_ms}}}"#,
            5.0 + f64::from(t_ms) / 1000.0
        ));
    }
    lines.push("broken".into());
    lines.push(r#"{"t_ms":3000,"at":"2026-01-02T03:04:08.000Z","session":1,"type":"session_end","error":"lost"}"#.into());
    lines.join("\n") + "\n"
}

fn parse(text: &str) -> Log {
    Log::parse(text.as_bytes()).unwrap()
}

fn one<T: FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn rows(db: &Connection, sql: &str) -> Vec<String> {
    let mut query = db.prepare(sql).unwrap();
    let rows = query.query_map([], |row| row.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

const TABLES: [&str; 9] = [
    "vehicles",
    "logs",
    "problems",
    "signals",
    "readings",
    "freeze_frames",
    "code_reads",
    "codes",
    "misfires",
];

fn counts(db: &Connection) -> [i64; 9] {
    TABLES.map(|table| one(db, &format!("SELECT count(*) FROM {table}")))
}

#[test]
fn holds_what_was_decoded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cars.db");
    let log = parse(&log(7, Some(VIN)));
    Database::open(&path).unwrap().import(&log, "a").unwrap();

    let db = Connection::open(&path).unwrap();
    assert_eq!(one::<String>(&db, "SELECT vin FROM vehicles"), VIN);
    assert_eq!(
        rows(
            &db,
            "SELECT time_utc || ' ' || log_number || ' ' || signal || ' ' || number || ' ' || unit
             FROM named_readings WHERE number IS NOT NULL ORDER BY t_ms, signal"
        ),
        [
            "2026-01-02 03:04:07.000 7 engine speed 700.0 rpm",
            "2026-01-02 03:04:07.100 7 vehicle speed 36.0 km/h",
            "2026-01-02 03:04:07.250 7 engine speed 1726.0 rpm",
            "2026-01-02 03:04:07.250 7 vehicle speed 72.0 km/h",
        ]
    );
    assert_eq!(
        one::<String>(
            &db,
            "SELECT text FROM named_readings WHERE signal = 'fuel system 1'"
        ),
        "closed loop"
    );
    // The pending codes were read too, and there were none.
    assert_eq!(
        rows(
            &db,
            "SELECT kind || ' ' || coalesce(code, 'none')
             FROM code_reads LEFT JOIN codes ON read_id = code_reads.id ORDER BY t_ms"
        ),
        ["stored P0304", "pending none", "freeze frame P0304"]
    );
    assert_eq!(one::<f64>(&db, "SELECT number FROM freeze_frames"), 801.25);
    assert_eq!(
        one::<String>(
            &db,
            "SELECT cylinder || ' ' || this_cycle || ' ' || average FROM misfires"
        ),
        "4 68 797"
    );
    assert_eq!(
        rows(&db, "SELECT kind || ': ' || message FROM problems"),
        [
            "error: lost",
            "undecoded: line 11: ATZ: unknown request",
            "broken line: line 12"
        ]
    );
}

#[test]
fn importing_again_replaces_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cars.db");
    let text = log(1, Some(VIN));
    let mut database = Database::open(&path).unwrap();
    let first = database.import(&parse(&text), "a").unwrap();
    assert!(!first.replaced);
    database.import(&parse(&log(2, Some(VIN))), "b").unwrap();
    drop(database);
    let db = Connection::open(&path).unwrap();
    let before = counts(&db);
    let id: i64 = one(&db, "SELECT id FROM logs WHERE number = 1");

    // Also under another name, and from a database that was closed in between.
    let mut database = Database::open(&path).unwrap();
    let again = database.import(&parse(&text), "copy of a").unwrap();
    let replaced = Imported {
        replaced: true,
        ..first
    };
    assert_eq!(again, replaced);
    assert_eq!(counts(&db), before);
    let sql = "SELECT id FROM logs WHERE file_name = 'copy of a'";
    assert_eq!(one::<i64>(&db, sql), id);

    // Nothing of the old import stays if the new one holds less.
    let header = text.lines().next().unwrap();
    let empty = database.import(&parse(header), "a").unwrap();
    assert_eq!((empty.readings, empty.replaced), (0, true));
    let sql = format!("SELECT count(*) FROM readings WHERE log_id = {id}");
    assert_eq!(one::<i64>(&db, &sql), 0);
    assert_eq!(one::<i64>(&db, "SELECT count(*) FROM codes"), before[7] / 2);
}

#[test]
fn a_failed_import_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cars.db");
    let mut database = Database::open(&path).unwrap();
    let mut log = parse(&log(1, Some(VIN)));
    database.import(&log, "a").unwrap();
    let db = Connection::open(&path).unwrap();
    let before = counts(&db);

    log.samples.last_mut().unwrap().t_ms = u64::MAX;
    let error = database.import(&log, "b").unwrap_err();
    assert!(matches!(error, DatabaseError::Time));
    assert_eq!(counts(&db), before);
    assert_eq!(one::<String>(&db, "SELECT file_name FROM logs"), "a");
}

#[test]
fn keeps_cars_apart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cars.db");
    let mut database = Database::open(&path).unwrap();
    for (number, vin) in [
        (1, Some(VIN)),
        (2, Some("TESTCAR0000000002")),
        (3, Some(VIN)),
        (4, None),
    ] {
        database.import(&parse(&log(number, vin)), "x").unwrap();
    }
    let db = Connection::open(&path).unwrap();
    let vins = "SELECT coalesce(vin, 'unknown') FROM logs
                LEFT JOIN vehicles ON vehicles.id = vehicle_id ORDER BY number";
    assert_eq!(rows(&db, vins), [VIN, "TESTCAR0000000002", VIN, "unknown"]);
    assert_eq!(one::<i64>(&db, "SELECT count(*) FROM vehicles"), 2);
}

/// Files are numbered separately on every Pi, and the boot isn't always known.
#[test]
fn logs_of_two_cars_are_never_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cars.db");
    let mut database = Database::open(&path).unwrap();
    let vins = [Some(VIN), Some("TESTCAR0000000002"), None];
    for replaced in [false, true] {
        for vin in vins {
            let text = log(1, vin).replace(r#""boot_id":"b""#, r#""boot_id":null"#);
            let imported = database.import(&parse(&text), "x").unwrap();
            assert_eq!(imported.replaced, replaced, "{vin:?}");
        }
    }
    let db = Connection::open(&path).unwrap();
    assert_eq!(one::<i64>(&db, "SELECT count(*) FROM logs"), 3);
}

#[test]
fn refuses_databases_it_did_not_make() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("other.db");
    let other = Connection::open(&path).unwrap();
    other.execute_batch("CREATE TABLE mine (x)").unwrap();
    let error = Database::open(&path).err().unwrap();
    assert!(matches!(error, DatabaseError::Foreign));
    assert_eq!(rows(&other, "SELECT name FROM sqlite_schema"), ["mine"]);

    let path = dir.path().join("newer.db");
    Database::open(&path).unwrap();
    let newer = Connection::open(&path).unwrap();
    newer.pragma_update(None, "user_version", 99).unwrap();
    let error = Database::open(&path).err().unwrap();
    assert!(matches!(error, DatabaseError::Version(99)));
}

fn import(db: &Path, logs: &[&Path]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_evoke-obd-report"));
    command.arg("import").arg("--db").arg(db).args(logs);
    command.output().unwrap()
}

#[test]
fn the_program_imports_good_logs_and_never_changes_them() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| -> PathBuf { dir.path().join(name) };
    let (good, bad, db) = (file("1.ldjson"), file("bad.ldjson"), file("cars.db"));
    let text = log(1, Some(VIN));
    fs::write(&good, &text).unwrap();
    fs::write(&bad, "hello\n").unwrap();

    let output = import(&db, &[&bad, &good]);
    assert!(!output.status.success());
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(errors.contains("bad.ldjson: not a log"), "{errors}");
    let shown = String::from_utf8(output.stdout).unwrap();
    assert_eq!(shown, "1.ldjson: 6 readings\n");
    let output = import(&db, &[&good]);
    assert!(output.status.success());
    let shown = String::from_utf8(output.stdout).unwrap();
    assert!(shown.contains("replacing") && !shown.contains(VIN));

    // A log given as the database by mistake.
    for logs in [&[good.as_path()], &[bad.as_path()]] {
        assert!(!import(&good, logs).status.success());
        assert_eq!(fs::read_to_string(&good).unwrap(), text);
    }
}

/// SQLite overwrites and deletes these files.
#[test]
fn a_log_named_like_a_file_of_the_database_is_safe() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| -> PathBuf { dir.path().join(name) };
    let text = log(1, Some(VIN));
    for suffix in ["journal", "wal", "shm"] {
        let path = file(&format!("cars.db-{suffix}"));
        fs::write(&path, &text).unwrap();
        // First without a database, then with one.
        for _ in 0..2 {
            let output = import(&file("cars.db"), &[&path]);
            assert!(!output.status.success(), "{suffix}");
            assert_eq!(fs::read_to_string(&path).unwrap(), text, "{suffix}");
            fs::remove_file(&path).unwrap();
            Database::open(&file("cars.db")).unwrap();
            fs::write(&path, &text).unwrap();
        }
        fs::remove_file(&path).unwrap();
        fs::remove_file(file("cars.db")).unwrap();
    }
}

/// SQLite follows the link, so its files are next to the real database.
#[cfg(unix)]
#[test]
fn a_linked_database_does_not_harm_logs_either() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| -> PathBuf { dir.path().join(name) };
    let (link, log_path) = (file("link.db"), file("cars.db-journal"));
    let text = log(1, Some(VIN));
    symlink(file("cars.db"), &link).unwrap();
    // Before the database exists, and after.
    for _ in 0..2 {
        fs::write(&log_path, &text).unwrap();
        assert!(!import(&link, &[&log_path]).status.success());
        assert_eq!(fs::read_to_string(&log_path).unwrap(), text);
        fs::remove_file(&log_path).unwrap();
        Database::open(&file("cars.db")).unwrap();
    }
}
