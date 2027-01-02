//! Reports on logs, some written by the logger itself and some by hand.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use evoke_obd::adapter::{Reply, Timing};
use evoke_obd::decode::Decoded;
use evoke_obd::poll::{Event, PollConfig};
use evoke_obd::support::ReadRequest;
use evoke_obd_logger::record::{Adapter, ClockStatus};
use evoke_obd_logger::run::{Now, Run};
use evoke_obd_report::log::{Log, LogError};
use evoke_obd_report::{csv, summary};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

const VIN: &str = "TESTCAR0000000001";
const HEADER: &str = r#"{"t_ms":1000,"at":"2026-01-02T03:04:06.000Z","session":1,"type":"header","format":1,"number":1,"run_started":"2026-01-02T03:04:05.000Z","vin":"TESTCAR0000000001","clock":{"checked_ms":1100,"checked_at":"2026-01-02T03:04:06.100Z","hardware":false,"network":true}}"#;

fn sample(t_ms: u64, session: u32, request: &str, reply: &str) -> String {
    let at = "2026-01-02T03:04:05Z".parse::<Timestamp>().unwrap();
    let at = at + SignedDuration::from_millis(t_ms as i64);
    format!(
        r#"{{"t_ms":{t_ms},"at":"{at:.3}","session":{session},"type":"sample","request":"{request}","reply":"{reply} \r\r","sent_ms":{t_ms},"first_data_ms":{t_ms},"complete_ms":{t_ms}}}"#
    )
}

/// A log with these lines after the header, each complete.
fn log(lines: &[String]) -> String {
    format!("{HEADER}\n{}\n", lines.join("\n"))
}

fn parse(text: &str) -> Log {
    Log::parse(text.as_bytes()).unwrap()
}

fn summarize(log: &Log) -> String {
    summary::summarize(log, &TimeZone::UTC)
}

/// A short drive with one combined reply, misfires and a code.
fn drive() -> String {
    log(&[
        sample(
            2000,
            1,
            "0902",
            r"7E8 10 14 49 02 01 54 45 53 \r7E8 21 54 43 41 52 30 30 30 \r7E8 22 30 30 30 30 30 30 31",
        ),
        sample(2200, 1, "0100", "7E8 06 41 00 00 18 00 00"),
        sample(3000, 1, "010C", "7E8 04 41 0C 0A F0"),
        sample(4000, 1, "010D", "7E8 03 41 0D 24"),
        sample(5000, 1, "010C0D", "7E8 06 41 0C 1A F8 0D 48"),
        sample(
            5200,
            1,
            "06A5",
            r"7E8 10 13 46 A5 0B 24 03 1D \r7E8 21 00 00 FF FF A5 0C 24 \r7E8 22 00 44 00 00 FF FF 00",
        ),
        sample(5400, 1, "03", "7E8 04 43 01 03 04"),
        sample(5600, 1, "020200", "7E8 05 42 02 00 03 04"),
        sample(5800, 1, "020C00", "7E8 05 42 0C 00 0C 85"),
    ])
}

#[test]
fn reads_what_the_logger_writes() {
    let dir = tempfile::tempdir().unwrap();
    let wall: Timestamp = "2026-01-02T03:04:05Z".parse().unwrap();
    let start = Instant::now();
    // The clock is set after 10 seconds.
    let now = |seconds: u64| {
        let error = SignedDuration::from_hours(if seconds < 10 { 0 } else { 2 });
        Now {
            monotonic: start + Duration::from_secs(seconds),
            wall: wall + SignedDuration::from_secs(seconds as i64) + error,
        }
    };
    let status = ClockStatus {
        hardware: Some(false),
        network: Some(false),
    };
    let checked = now(1);
    let run = Run {
        started: now(0),
        boot_id: None,
        uptime_ms: None,
        settings: (&PollConfig::default()).into(),
        check_clock: Box::new(move || (status, checked)),
    };
    let mut written = evoke_obd_logger::log::Log::new(dir.path(), run);
    let adapter = Adapter {
        elm_id: "ELM327 v1.4b".into(),
        stn_id: None,
    };
    written.start_session(adapter, now(1)).unwrap();
    let vin = Some(VIN.into());
    written.event(&Event::Vehicle { vin }, now(1)).unwrap();
    for seconds in [2, 12] {
        let sent = now(seconds).monotonic;
        let sample = Event::Sample {
            request: ReadRequest::parse("010C").unwrap(),
            reply: Reply {
                text: "7E8 04 41 0C 1A F8 \r\r".into(),
                timing: Timing {
                    sent,
                    first_data: None,
                    complete: sent,
                },
            },
        };
        written.event(&sample, now(seconds)).unwrap();
    }
    let request = ReadRequest::parse("010D").unwrap();
    let timeout = Event::Timeout {
        request,
        sent: now(13).monotonic,
        partial: String::new(),
    };
    written.event(&timeout, now(18)).unwrap();
    written.end_session(Some("lost".into()), now(19)).unwrap();
    written.error("port gone".into(), now(20)).unwrap();
    let path = written.path().unwrap().to_owned();
    written.finish(now(21)).unwrap();

    let log = Log::read(&path).unwrap();
    assert_eq!(log.samples.len(), 2);
    assert!(log.clock.is_set);
    assert_eq!(log.clock.correction, SignedDuration::from_hours(2));
    // Also those from before the clock was set.
    let first = log.clock.at(log.samples[0].t_ms).to_string();
    assert_eq!(first, "2026-01-02T05:04:07Z");
    assert_eq!(log.problems.timeouts, 1);
    assert_eq!(log.problems.errors, ["lost", "port gone"]);
    assert!(log.problems.undecoded.is_empty() && log.problems.broken_lines.is_empty());
    assert!(!log.problems.cut_short);
}

#[test]
fn an_incomplete_last_line_is_normal_but_other_broken_ones_are_not() {
    let whole = sample(3000, 1, "010C", "7E8 04 41 0C 0A F0");
    for end in [&whole[..40], "\0\0\0\0"] {
        let text = format!("{}{end}", log(std::slice::from_ref(&whole)));
        let log = parse(&text);
        assert_eq!(log.samples.len(), 1);
        assert!(log.problems.cut_short);
        assert!(log.problems.broken_lines.is_empty());
    }
    // Only the line break is missing.
    let log_without_break = parse(&format!("{HEADER}\n{whole}"));
    assert_eq!(log_without_break.samples.len(), 1);
    assert!(!log_without_break.problems.cut_short);

    let log = parse(&log(&[whole[..40].into(), whole.clone()]));
    assert_eq!(log.samples.len(), 1);
    assert_eq!(log.problems.broken_lines, [2]);
    assert!(!log.problems.cut_short);
    assert!(summarize(&log).contains("1 broken lines, the first is line 2"));
}

#[test]
fn refuses_other_files() {
    for text in ["", "hello\n", "{}\n"] {
        let error = Log::parse(text.as_bytes()).unwrap_err();
        assert!(matches!(error, LogError::NoHeader), "{text}");
    }
    let newer = HEADER.replace(r#""format":1"#, r#""format":2"#);
    let error = Log::parse(newer.as_bytes()).unwrap_err();
    assert!(matches!(error, LogError::Format(2)));
}

#[test]
fn signal_lengths_are_not_carried_over_to_another_session() {
    let log = parse(&log(&[
        sample(2000, 1, "010C", "7E8 04 41 0C 0A F0"),
        sample(3000, 1, "010D", "7E8 03 41 0D 24"),
        sample(4000, 1, "010C0D", "7E8 06 41 0C 1A F8 0D 48"),
        sample(5000, 2, "010C0D", "7E8 06 41 0C 1A F8 0D 48"),
        sample(6000, 2, "ATZ", "ELM327"),
    ]));
    assert_eq!(log.samples.len(), 3);
    assert_eq!(
        log.problems.undecoded,
        [
            "line 5: 010C0D: the reply doesn't hold what was asked for",
            "line 6: ATZ: unknown request",
        ]
    );
}

#[test]
fn says_if_the_clock_was_never_set() {
    let text = drive().replace(r#""network":true"#, r#""network":false"#);
    let log = parse(&text);
    assert!(!log.clock.is_set);
    assert!(summarize(&log).contains("(uncertain: the clock was never set)"));
    assert!(!summarize(&parse(&drive())).contains("uncertain"));
}

/// The header's time is from before its clock check, and records noted before the file was created
/// come after it.
#[test]
fn the_latest_look_at_the_clock_counts() {
    let header = HEADER.replace("03:04:06.100Z", "05:04:06.100Z");
    let older = sample(500, 1, "010C", "7E8 04 41 0C 0A F0");
    for text in [
        format!("{header}\n"),
        format!("{header}\n{older}\n"),
        // It moved, so it was set, even if the status missed that.
        format!("{header}\n{older}\n").replace(r#""network":true"#, r#""network":false"#),
    ] {
        let log = parse(&text);
        assert!(log.clock.is_set);
        assert_eq!(log.clock.correction, SignedDuration::from_hours(2));
        assert_eq!(log.clock.at(500).to_string(), "2026-01-02T05:04:05.5Z");
    }
    // Something later still counts more.
    let newer = sample(3000, 1, "010C", "7E8 04 41 0C 0A F0");
    let log = parse(&format!("{header}\n{newer}\n"));
    assert_eq!(log.clock.correction, SignedDuration::ZERO);
}

#[test]
fn exports_a_column_per_signal() {
    let expected = "\
time (UTC),seconds,session,engine speed [rpm],vehicle speed [km/h],misfires cylinder 4 this cycle,misfires cylinder 4 average,stored codes
2026-01-02 03:04:08.000,3.000,1,700,,,,
2026-01-02 03:04:09.000,4.000,1,,36,,,
2026-01-02 03:04:10.000,5.000,1,1726,72,,,
2026-01-02 03:04:10.200,5.200,1,,,68,797,
2026-01-02 03:04:10.400,5.400,1,,,,,P0304
";
    assert_eq!(csv::export(&parse(&drive())), expected);
}

#[test]
fn summarizes_a_drive() {
    let log = parse(&drive());
    assert!(
        log.samples
            .iter()
            .any(|s| s.decoded == Decoded::Vin(VIN.into()))
    );
    let text = summarize(&log);
    for line in [
        "  start      2026-01-02 03:04 UTC\n",
        "  length     3 s, 9 replies, 1 session\n",
        // From 36 to 72 km/h within a second.
        "  distance   0.0 km, worked out from the speed\n",
        "  codes      P0304\n",
        "  pending    not read\n",
        "  misfires   68 this driving cycle, 797 on average over 10 (cylinders 4)\n",
        "  engine speed        700      1213      1726      1726 rpm\n",
        "  conditions when P0304 was stored\n    engine speed: 801.3 rpm\n",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
    assert!(!text.contains(VIN));
    assert!(!text.contains("problem"));
}

#[test]
fn distance_leaves_out_gaps() {
    // A minute at 60 km/h is a kilometer.
    let mut lines: Vec<String> = (0..=60)
        .map(|s| sample(2000 + s * 1000, 1, "010D", "7E8 03 41 0D 3C"))
        .collect();
    let text = summarize(&parse(&log(&lines)));
    assert!(text.contains("distance   1.0 km"), "{text}");
    lines.push(sample(3_600_000, 1, "010D", "7E8 03 41 0D 3C"));
    let text = summarize(&parse(&log(&lines)));
    assert!(text.contains("distance   1.0 km"), "{text}");
}

fn run(args: &[&str], files: &[&Path]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_evoke-obd-report"));
    command.args(args).args(files).output().unwrap()
}

#[test]
fn the_program_never_overwrites_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| -> PathBuf { dir.path().join(name) };
    let (good, bad) = (file("000001_x.ldjson"), file("notes.ldjson"));
    fs::write(&good, drive()).unwrap();
    fs::write(&bad, "hello\n").unwrap();

    // The bad one comes first, and the good one is still exported.
    let output = run(&["export"], &[&bad, &good]);
    assert!(!output.status.success());
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(errors.contains("notes.ldjson: not a log"), "{errors}");
    let table = fs::read_to_string(file("000001_x.csv")).unwrap();
    assert!(table.starts_with("time (UTC)") && !table.contains(VIN));

    fs::write(file("000001_x.csv"), "mine").unwrap();
    assert!(!run(&["export"], &[&good]).status.success());
    assert_eq!(fs::read_to_string(file("000001_x.csv")).unwrap(), "mine");
    assert!(run(&["export", "--force"], &[&good]).status.success());
    assert_eq!(fs::read_to_string(file("000001_x.csv")).unwrap(), table);

    // Nor the log, whatever it is called.
    let odd = file("log.csv");
    fs::write(&odd, drive()).unwrap();
    assert!(!run(&["export", "--force"], &[&odd]).status.success());
    assert_eq!(fs::read_to_string(&odd).unwrap(), drive());

    let output = run(&["summary"], &[&good]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with("000001_x.ldjson\n") && !text.contains(VIN));
    assert_eq!(fs::read_to_string(&good).unwrap(), drive());
}

/// Whatever the file to write is called, and however the log is reached.
#[test]
fn force_never_harms_a_log() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| -> PathBuf { dir.path().join(name) };
    fs::create_dir(file("sub")).unwrap();

    // The same file by another path.
    let odd = file("log.csv");
    fs::write(&odd, drive()).unwrap();
    let detour = file("sub").join("..");
    let detour = detour.to_str().unwrap();
    assert!(
        !run(&["export", "--force", "--dir", detour], &[&odd])
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&odd).unwrap(), drive());

    // Another of the logs.
    let log = file("log.ldjson");
    fs::write(&log, drive()).unwrap();
    assert!(!run(&["export", "--force"], &[&log, &odd]).status.success());
    assert_eq!(fs::read_to_string(&odd).unwrap(), drive());

    // A hard link is replaced, and the log it shared its contents with is kept.
    let (linked, table) = (file("linked.ldjson"), file("linked.csv"));
    fs::write(&linked, drive()).unwrap();
    fs::hard_link(&linked, &table).unwrap();
    assert!(run(&["export", "--force"], &[&linked]).status.success());
    assert_eq!(fs::read_to_string(&linked).unwrap(), drive());
    assert!(
        fs::read_to_string(&table)
            .unwrap()
            .starts_with("time (UTC)")
    );
}

#[cfg(unix)]
#[test]
fn force_never_writes_through_a_link() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| -> PathBuf { dir.path().join(name) };
    let (log, other) = (file("a.ldjson"), file("other.ldjson"));
    fs::write(&log, drive()).unwrap();
    fs::write(&other, drive()).unwrap();

    symlink(&log, file("a.csv")).unwrap();
    assert!(!run(&["export", "--force"], &[&log]).status.success());
    assert_eq!(fs::read_to_string(&log).unwrap(), drive());

    // To a log that isn't among those to export, so only the link is replaced.
    fs::remove_file(file("a.csv")).unwrap();
    symlink(&other, file("a.csv")).unwrap();
    assert!(run(&["export", "--force"], &[&log]).status.success());
    assert_eq!(fs::read_to_string(&other).unwrap(), drive());
    assert!(!file("a.csv").is_symlink());
}
