//! A table with a row per reply and a column per signal.
//!
//! A cell is empty unless that reply held the signal: nothing is carried over from earlier rows,
//! so values in one row were always read together.

use evoke_obd::decode::{Code, Decoded};

use crate::log::Log;

/// All live readings, misfire counts and codes of `log`. Times are in UTC.
///
/// The freeze frame is left out, because it was recorded at some earlier time.
pub fn export(log: &Log) -> String {
    let mut columns: Vec<String> = Vec::new();
    let mut rows = Vec::new();
    for sample in &log.samples {
        let cells = cells(&sample.decoded);
        if cells.is_empty() {
            continue;
        }
        let mut row = vec![String::new(); columns.len()];
        for (name, value) in cells {
            match columns.iter().position(|c| *c == name) {
                Some(at) => row[at] = value,
                None => {
                    columns.push(name);
                    row.push(value);
                }
            }
        }
        rows.push((sample, row));
    }

    let mut out = format!("time (UTC),seconds,session,{}\n", columns.join(","));
    for (sample, mut row) in rows {
        row.resize(columns.len(), String::new());
        // Spreadsheets recognize this way of writing it as a date.
        let time = log.clock.at(sample.t_ms).strftime("%Y-%m-%d %H:%M:%S%.3f");
        let seconds = sample.t_ms as f64 / 1000.0;
        out += &format!("{time},{seconds:.3},{},{}\n", sample.session, row.join(","));
    }
    out
}

/// Column names and values. Neither has commas or quotes in it.
fn cells(decoded: &Decoded) -> Vec<(String, String)> {
    match decoded {
        Decoded::Live(readings) => {
            let cell = |r: &evoke_obd::decode::Reading| {
                let name = if r.unit.is_empty() {
                    r.name.clone()
                } else {
                    format!("{} [{}]", r.name, r.unit)
                };
                (name, r.value.to_string())
            };
            readings.iter().map(cell).collect()
        }
        Decoded::Misfires(m) => {
            let column = |what| format!("misfires cylinder {} {what}", m.cylinder);
            let this_cycle = m.this_cycle.map(|n| (column("this cycle"), n.to_string()));
            let average = m.average.map(|n| (column("average"), n.to_string()));
            this_cycle.into_iter().chain(average).collect()
        }
        Decoded::StoredCodes(codes) => vec![("stored codes".into(), list(codes))],
        Decoded::PendingCodes(codes) => vec![("pending codes".into(), list(codes))],
        Decoded::FreezeFrameCode(_)
        | Decoded::FreezeFrame(_)
        | Decoded::Vin(_)
        | Decoded::Other => Vec::new(),
    }
}

fn list(codes: &[Code]) -> String {
    if codes.is_empty() {
        return "none".into();
    }
    let codes: Vec<String> = codes.iter().map(Code::to_string).collect();
    codes.join(" ")
}
