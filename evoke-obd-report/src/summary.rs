//! What a log holds, as text for a terminal.

use std::collections::BTreeMap;

use evoke_obd::decode::{Code, Decoded, Misfires, Reading, Value};
use jiff::tz::TimeZone;

use crate::log::{Log, Problems, Sample};

/// Speeds further apart than this don't say how far the car went in between.
const MAX_SPEED_GAP_MS: u64 = 5000;
const SPEED: &str = "vehicle speed";

/// Describe `log`, with dates in `zone`.
pub fn summarize(log: &Log, zone: &TimeZone) -> String {
    let mut out = String::new();
    let mut line = |name: &str, text: String| out += &format!("  {name:<11}{text}\n");

    if let (Some(first), Some(last)) = (log.samples.first(), log.samples.last()) {
        let start = log.clock.at(first.t_ms).to_zoned_datetime(zone.clone());
        let start = start.strftime("%Y-%m-%d %H:%M %Z");
        line("start", format!("{start}{}", clock_note(log)));
        let sessions = log.samples.chunk_by(|a, b| a.session == b.session).count();
        line(
            "length",
            format!(
                "{}, {} replies, {sessions} session{}",
                duration(last.t_ms.saturating_sub(first.t_ms) / 1000),
                log.samples.len(),
                if sessions == 1 { "" } else { "s" }
            ),
        );
    } else {
        line("samples", "none".into());
    }
    if let Some(km) = distance(&log.samples) {
        line("distance", format!("{km:.1} km, worked out from the speed"));
    }

    let stored = log.samples.iter().filter_map(|s| match &s.decoded {
        Decoded::StoredCodes(codes) => Some(codes),
        _ => None,
    });
    line("codes", codes(stored));
    let pending = log.samples.iter().filter_map(|s| match &s.decoded {
        Decoded::PendingCodes(codes) => Some(codes),
        _ => None,
    });
    line("pending", codes(pending));
    let misfires = misfires(&log.samples);
    if !misfires.is_empty() {
        line("misfires", misfires);
    }
    for problem in problems(&log.problems) {
        line("problem", problem);
    }

    out += &signals(&log.samples);
    out += &freeze_frame(&log.samples);
    out
}

fn clock_note(log: &Log) -> String {
    let seconds = log.clock.correction.as_secs();
    if seconds != 0 {
        let direction = if seconds > 0 { "behind" } else { "ahead" };
        let off = duration(seconds.unsigned_abs());
        format!(" (corrected: the clock was {off} {direction})")
    } else if !log.clock.is_set {
        " (uncertain: the clock was never set)".into()
    } else {
        String::new()
    }
}

fn duration(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (h, m) {
        (0, 0) => format!("{s} s"),
        (0, _) => format!("{m} min {s} s"),
        _ => format!("{h} h {m} min"),
    }
}

/// In km. `None` if the speed was never read twice in a row.
fn distance(samples: &[Sample]) -> Option<f64> {
    let speeds: Vec<(&Sample, f64)> = samples
        .iter()
        .filter_map(|s| match &s.decoded {
            Decoded::Live(readings) => Some((s, readings.iter().find(|r| r.name == SPEED)?)),
            _ => None,
        })
        .filter_map(|(s, r)| match r.value {
            Value::Number(speed) => Some((s, speed)),
            Value::Text(_) => None,
        })
        .collect();
    let parts = speeds.windows(2).filter_map(|pair| {
        let [(a, from), (b, to)] = pair else {
            return None;
        };
        let ms = b.t_ms.saturating_sub(a.t_ms);
        let close = a.session == b.session && ms <= MAX_SPEED_GAP_MS;
        close.then_some((from + to) / 2.0 * ms as f64 / 3_600_000.0)
    });
    parts.fold(None, |sum, km| Some(sum.unwrap_or(0.0) + km))
}

/// Every code that was reported at any time. An engine ECU that never answered is not the same
/// as one without codes.
fn codes<'a>(replies: impl Iterator<Item = &'a Vec<Code>>) -> String {
    let mut seen: Option<Vec<String>> = None;
    for codes in replies {
        let seen = seen.get_or_insert_default();
        for code in codes.iter().map(Code::to_string) {
            if !seen.contains(&code) {
                seen.push(code);
            }
        }
    }
    match seen {
        None => "not read".into(),
        Some(codes) if codes.is_empty() => "none".into(),
        Some(codes) => codes.join(", "),
    }
}

/// The last counts of each cylinder.
fn misfires(samples: &[Sample]) -> String {
    let mut last: BTreeMap<u8, &Misfires> = BTreeMap::new();
    for sample in samples {
        if let Decoded::Misfires(m) = &sample.decoded {
            last.insert(m.cylinder, m);
        }
    }
    let count = |n: Option<u16>| n.map_or("?".into(), |n| n.to_string());
    let all = |counts: fn(&Misfires) -> Option<u16>| {
        let counts = last.values().map(|m| count(counts(m)));
        counts.collect::<Vec<_>>().join(" ")
    };
    if last.is_empty() {
        return String::new();
    }
    let cylinders: Vec<String> = last.keys().map(u8::to_string).collect();
    format!(
        "{} this driving cycle, {} on average over 10 (cylinders {})",
        all(|m| m.this_cycle),
        all(|m| m.average),
        cylinders.join(" ")
    )
}

fn problems(problems: &Problems) -> Vec<String> {
    let mut found = Vec::new();
    for (count, what) in [
        (problems.rejected, "replies rejected while logging"),
        (problems.timeouts, "requests without a reply in time"),
        (problems.dropped, "records dropped by the logger"),
    ] {
        if count > 0 {
            found.push(format!("{count} {what}"));
        }
    }
    found.extend(problems.errors.iter().cloned());
    if let Some(first) = problems.undecoded.first() {
        let count = problems.undecoded.len();
        found.push(format!("{count} replies not decoded, the first in {first}"));
    }
    if let Some(first) = problems.broken_lines.first() {
        let count = problems.broken_lines.len();
        found.push(format!(
            "{count} broken lines, the first is line {first}. The SD card may be damaged"
        ));
    }
    if problems.cut_short {
        found.push("the last line is incomplete, as is normal after a power cut".into());
    }
    found
}

/// What a signal did over the whole log.
enum Course {
    Numbers(Range),
    /// The different values, in the order they first appeared.
    Texts(Vec<String>),
}

struct Range {
    min: f64,
    max: f64,
    sum: f64,
    count: u32,
    last: f64,
}

impl Course {
    fn new(value: &Value) -> Self {
        match value {
            Value::Number(n) => Self::Numbers(Range {
                min: *n,
                max: *n,
                sum: *n,
                count: 1,
                last: *n,
            }),
            Value::Text(text) => Self::Texts(vec![text.clone()]),
        }
    }

    fn add(&mut self, value: &Value) {
        match (self, value) {
            (Self::Numbers(range), Value::Number(n)) => {
                range.min = range.min.min(*n);
                range.max = range.max.max(*n);
                range.sum += n;
                range.count += 1;
                range.last = *n;
            }
            (Self::Texts(texts), Value::Text(text)) if !texts.contains(text) => {
                texts.push(text.clone());
            }
            // A text that was there before. A signal never changes from one kind to the other.
            _ => {}
        }
    }
}

fn signals(samples: &[Sample]) -> String {
    let mut signals: Vec<(&Reading, Course)> = Vec::new();
    let readings = samples.iter().filter_map(|s| match &s.decoded {
        Decoded::Live(readings) => Some(readings),
        _ => None,
    });
    for reading in readings.flatten() {
        match signals.iter_mut().find(|(r, _)| r.name == reading.name) {
            Some((_, course)) => course.add(&reading.value),
            None => signals.push((reading, Course::new(&reading.value))),
        }
    }
    let Some(width) = signals.iter().map(|(r, _)| r.name.chars().count()).max() else {
        return String::new();
    };

    let mut out = format!(
        "\n  {:<width$} {:>9} {:>9} {:>9} {:>9}\n",
        "signal", "lowest", "average", "highest", "last"
    );
    for (reading, course) in &signals {
        let values = match course {
            Course::Numbers(r) => {
                let average = r.sum / f64::from(r.count);
                let [min, average, max, last] =
                    [r.min, average, r.max, r.last].map(|n| Value::Number(round(n)).to_string());
                let unit = reading.unit;
                format!("{min:>9} {average:>9} {max:>9} {last:>9} {unit}")
            }
            Course::Texts(texts) => format!("  {}", texts.join(", ")),
        };
        out += format!("  {:<width$} {values}", reading.name).trim_end();
        out.push('\n');
    }
    out
}

/// To what is useful at a glance.
fn round(n: f64) -> f64 {
    let scale = if n.abs() < 10.0 { 100.0 } else { 10.0 };
    (n * scale).round() / scale
}

/// The first one. It doesn't change unless codes are cleared.
fn freeze_frame(samples: &[Sample]) -> String {
    let code = samples.iter().find_map(|s| match &s.decoded {
        Decoded::FreezeFrameCode(Some(code)) => Some((s.session, code)),
        _ => None,
    });
    let Some((session, code)) = code else {
        return String::new();
    };
    let mut out = format!("\n  conditions when {code} was stored\n");
    for sample in samples.iter().filter(|s| s.session == session) {
        if let Decoded::FreezeFrame(readings) = &sample.decoded {
            for reading in readings {
                let mut reading = reading.clone();
                if let Value::Number(n) = &mut reading.value {
                    *n = round(*n);
                }
                out += &format!("    {reading}\n");
            }
        }
    }
    out
}
