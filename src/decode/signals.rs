//! What the bytes of each live signal mean, from the OBD-II standard (SAE J1979).
//!
//! Signals that aren't listed, or have another length than expected, are returned as the bytes
//! they are, so nothing is lost or guessed.

use super::{Code, Reading, Value};

/// A signal that is one number: `raw * scale + offset`, where `raw` has all its bytes.
struct Number {
    pid: u8,
    bytes: usize,
    name: &'static str,
    unit: &'static str,
    scale: f64,
    offset: f64,
}

const fn number(
    pid: u8,
    bytes: usize,
    name: &'static str,
    unit: &'static str,
    (scale, offset): (f64, f64),
) -> Number {
    Number {
        pid,
        bytes,
        name,
        unit,
        scale,
        offset,
    }
}

const PLAIN: (f64, f64) = (1.0, 0.0);
/// 255 is 100%.
const PERCENT: (f64, f64) = (100.0 / 255.0, 0.0);
/// 128 is 0%, and 0 is -100%.
const TRIM: (f64, f64) = (100.0 / 128.0, -100.0);
const TEMPERATURE: (f64, f64) = (1.0, -40.0);
const CATALYST: (f64, f64) = (0.1, -40.0);
/// 1 is the ideal mixture of air and fuel, and less is rich.
const LAMBDA: f64 = 1.0 / 32768.0;

#[rustfmt::skip]
const NUMBERS: &[Number] = &[
    number(0x04, 1, "engine load", "%", PERCENT),
    number(0x05, 1, "coolant temperature", "°C", TEMPERATURE),
    number(0x06, 1, "short-term fuel trim bank 1", "%", TRIM),
    number(0x07, 1, "long-term fuel trim bank 1", "%", TRIM),
    number(0x08, 1, "short-term fuel trim bank 2", "%", TRIM),
    number(0x09, 1, "long-term fuel trim bank 2", "%", TRIM),
    number(0x0A, 1, "fuel pressure", "kPa", (3.0, 0.0)),
    number(0x0B, 1, "intake manifold pressure", "kPa", PLAIN),
    number(0x0C, 2, "engine speed", "rpm", (0.25, 0.0)),
    number(0x0D, 1, "vehicle speed", "km/h", PLAIN),
    number(0x0E, 1, "timing advance", "°", (0.5, -64.0)),
    number(0x0F, 1, "intake air temperature", "°C", TEMPERATURE),
    number(0x10, 2, "airflow", "g/s", (0.01, 0.0)),
    number(0x11, 1, "throttle position", "%", PERCENT),
    number(0x1F, 2, "time since engine start", "s", PLAIN),
    number(0x21, 2, "distance with check engine light on", "km", PLAIN),
    number(0x22, 2, "fuel rail pressure above manifold", "kPa", (0.079, 0.0)),
    number(0x23, 2, "fuel rail pressure", "kPa", (10.0, 0.0)),
    number(0x2C, 1, "commanded EGR", "%", PERCENT),
    number(0x2D, 1, "EGR error", "%", TRIM),
    number(0x2E, 1, "commanded evaporative purge", "%", PERCENT),
    number(0x2F, 1, "fuel level", "%", PERCENT),
    number(0x30, 1, "warm-ups since codes cleared", "", PLAIN),
    number(0x31, 2, "distance since codes cleared", "km", PLAIN),
    number(0x33, 1, "barometric pressure", "kPa", PLAIN),
    number(0x3C, 2, "catalyst temperature bank 1 sensor 1", "°C", CATALYST),
    number(0x3D, 2, "catalyst temperature bank 2 sensor 1", "°C", CATALYST),
    number(0x3E, 2, "catalyst temperature bank 1 sensor 2", "°C", CATALYST),
    number(0x3F, 2, "catalyst temperature bank 2 sensor 2", "°C", CATALYST),
    number(0x42, 2, "supply voltage", "V", (0.001, 0.0)),
    number(0x43, 2, "absolute engine load", "%", PERCENT),
    number(0x44, 2, "commanded lambda", "", (LAMBDA, 0.0)),
    number(0x45, 1, "relative throttle position", "%", PERCENT),
    number(0x46, 1, "ambient air temperature", "°C", TEMPERATURE),
    number(0x47, 1, "throttle position B", "%", PERCENT),
    number(0x48, 1, "throttle position C", "%", PERCENT),
    number(0x49, 1, "accelerator pedal position D", "%", PERCENT),
    number(0x4A, 1, "accelerator pedal position E", "%", PERCENT),
    number(0x4B, 1, "accelerator pedal position F", "%", PERCENT),
    number(0x4C, 1, "commanded throttle", "%", PERCENT),
    number(0x4D, 2, "time with check engine light on", "min", PLAIN),
    number(0x4E, 2, "time since codes cleared", "min", PLAIN),
    number(0x52, 1, "ethanol in fuel", "%", PERCENT),
    number(0x53, 2, "evaporative system absolute pressure", "kPa", (0.005, 0.0)),
    number(0x59, 2, "fuel rail absolute pressure", "kPa", (10.0, 0.0)),
    number(0x5A, 1, "relative accelerator pedal position", "%", PERCENT),
    number(0x5B, 1, "hybrid battery charge", "%", PERCENT),
    number(0x5C, 1, "oil temperature", "°C", TEMPERATURE),
    number(0x5D, 2, "fuel injection timing", "°", (1.0 / 128.0, -210.0)),
    number(0x5E, 2, "fuel rate", "L/h", (0.05, 0.0)),
    number(0x61, 1, "demanded torque", "%", (1.0, -125.0)),
    number(0x62, 1, "actual torque", "%", (1.0, -125.0)),
    number(0x63, 2, "reference torque", "Nm", PLAIN),
    number(0xA6, 4, "odometer", "km", (0.1, 0.0)),
];

/// The readings in `data`, the value of signal `pid`. Never empty.
pub(super) fn decode(pid: u8, data: &[u8]) -> Vec<Reading> {
    if let Some(n) = NUMBERS.iter().find(|n| n.pid == pid) {
        if data.len() == n.bytes {
            return vec![num(n.name, n.unit, unsigned(data) * n.scale + n.offset)];
        }
    } else if let Some(readings) = decode_parts(pid, data) {
        return readings;
    }
    let hex: Vec<String> = data.iter().map(|b| format!("{b:02X}")).collect();
    vec![Reading {
        name: format!("signal {pid:02X}"),
        unit: "raw",
        value: Value::Text(hex.join(" ")),
    }]
}

/// Signals that have several parts or aren't numbers.
fn decode_parts(pid: u8, data: &[u8]) -> Option<Vec<Reading>> {
    Some(match (pid, data) {
        (0x01, &[a, b, c, d]) => vec![
            text("check engine light", on_off(a & 0x80 != 0)),
            num("stored code count", "", f64::from(a & 0x7F)),
            num("incomplete monitors", "", incomplete(b, c, d)),
        ],
        (0x02, &[0, 0]) => vec![text("freeze frame code", "none")],
        (0x02, &[a, b]) => vec![text("freeze frame code", Code([a, b]).to_string())],
        (0x03, &[a, b]) => vec![
            text("fuel system 1", fuel_system(a)),
            text("fuel system 2", fuel_system(b)),
        ],
        (0x13, &[a]) => {
            let fitted = (0..8).filter(|n| a >> n & 1 == 1);
            let names: Vec<String> = fitted
                .map(|n| format!("B{}S{}", n / 4 + 1, n % 4 + 1))
                .collect();
            vec![text("oxygen sensors fitted", names.join(" "))]
        }
        // Which bank these belong to depends on how the car numbers them.
        (0x14..=0x1B, &[volts, trim]) => {
            let sensor = format!("oxygen sensor {}", pid - 0x13);
            let mut readings = vec![num(
                format!("{sensor} voltage"),
                "V",
                f64::from(volts) * 0.005,
            )];
            // Otherwise the sensor isn't used for the trim.
            if trim != 0xFF {
                let trim = f64::from(trim) * TRIM.0 + TRIM.1;
                readings.push(num(format!("{sensor} fuel trim"), "%", trim));
            }
            readings
        }
        (0x1C, &[a]) => vec![text("OBD standard", obd_standard(a))],
        (0x24..=0x2B, &[a, b, c, d]) => {
            let sensor = format!("wideband sensor {}", pid - 0x23);
            let volts = unsigned(&[c, d]) * 8.0 / 65536.0;
            vec![
                num(format!("{sensor} lambda"), "", unsigned(&[a, b]) * LAMBDA),
                num(format!("{sensor} voltage"), "V", volts),
            ]
        }
        (0x32, &[a, b]) => {
            let pressure = f64::from(i16::from_be_bytes([a, b])) * 0.25;
            vec![num("evaporative system pressure", "Pa", pressure)]
        }
        (0x34..=0x3B, &[a, b, c, d]) => {
            let sensor = format!("wideband sensor {}", pid - 0x33);
            let current = unsigned(&[c, d]) / 256.0 - 128.0;
            vec![
                // The same quantity as in the signals above, but measured at another moment.
                num(
                    format!("{sensor} lambda (with current)"),
                    "",
                    unsigned(&[a, b]) * LAMBDA,
                ),
                num(format!("{sensor} current"), "mA", current),
            ]
        }
        (0x41, &[_, b, c, d]) => vec![num(
            "incomplete monitors this cycle",
            "",
            incomplete(b, c, d),
        )],
        (0x51, &[a]) => vec![text("fuel type", fuel_type(a))],
        // The second byte is for a third or fourth bank, and some cars leave it out.
        (0x55..=0x58, [first, rest @ ..]) if rest.len() <= 1 => {
            let term = if pid % 2 == 1 { "short" } else { "long" };
            let bank = if pid < 0x57 { 1 } else { 2 };
            let trim = |bank, raw: u8| {
                let name = format!("secondary {term}-term fuel trim bank {bank}");
                num(name, "%", f64::from(raw) * TRIM.0 + TRIM.1)
            };
            let mut readings = vec![trim(bank, *first)];
            readings.extend(rest.iter().map(|&raw| trim(bank + 2, raw)));
            readings
        }
        // The first byte says which of the others are in use.
        (0x65, &[used, status]) if used & 0x02 != 0 => {
            let gear = if status & 0x02 != 0 {
                "in gear"
            } else {
                "park or neutral"
            };
            vec![text("gear selector", gear)]
        }
        (0x67, [used, sensors @ ..]) if sensors.len() == 2 => {
            temperatures("coolant temperature sensor", *used, sensors)?
        }
        (0x68, [used, sensors @ ..]) if sensors.len() == 6 => {
            temperatures("intake air temperature sensor", *used, sensors)?
        }
        _ => return None,
    })
}

/// Of the sensors whose bit is set in `used`. `None` if there are none.
fn temperatures(name: &str, used: u8, sensors: &[u8]) -> Option<Vec<Reading>> {
    let sensors = sensors.iter().enumerate();
    let readings: Vec<Reading> = sensors
        .filter(|(i, _)| used >> i & 1 == 1)
        .map(|(i, &raw)| num(format!("{name} {}", i + 1), "°C", f64::from(raw) - 40.0))
        .collect();
    (!readings.is_empty()).then_some(readings)
}

/// How many of the car's self-tests haven't finished. Three have their bits in `b`: whether they
/// apply in the lower half, and whether they are unfinished in the upper. For the others, those
/// are `c` and `d`.
fn incomplete(b: u8, c: u8, d: u8) -> f64 {
    f64::from((b & b >> 4 & 0x07).count_ones() + (c & d).count_ones())
}

fn fuel_system(status: u8) -> String {
    let known = match status {
        0 => "off",
        0x01 => "open loop (cold)",
        0x02 => "closed loop",
        0x04 => "open loop (load or fuel cut)",
        0x08 => "open loop (fault)",
        0x10 => "closed loop (fault)",
        _ => return format!("unknown ({status:02X})"),
    };
    known.into()
}

fn obd_standard(code: u8) -> String {
    let known = match code {
        1 => "OBD-II (California)",
        2 => "OBD (US federal)",
        3 => "OBD and OBD-II",
        4 => "OBD-I",
        5 => "none",
        6 => "EOBD",
        7 => "EOBD and OBD-II",
        8 => "EOBD and OBD",
        9 => "EOBD with OBD and OBD-II",
        10 => "JOBD",
        11 => "JOBD and OBD-II",
        12 => "JOBD and EOBD",
        13 => "JOBD with EOBD and OBD-II",
        _ => return format!("unknown ({code})"),
    };
    known.into()
}

fn fuel_type(code: u8) -> String {
    let known = match code {
        1 => "gasoline",
        2 => "methanol",
        3 => "ethanol",
        4 => "diesel",
        5 => "LPG",
        6 => "CNG",
        7 => "propane",
        8 => "electric",
        _ => return format!("unknown ({code})"),
    };
    known.into()
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn unsigned(bytes: &[u8]) -> f64 {
    bytes.iter().fold(0.0, |n, &b| n * 256.0 + f64::from(b))
}

fn num(name: impl Into<String>, unit: &'static str, value: f64) -> Reading {
    Reading {
        name: name.into(),
        unit,
        value: Value::Number(value),
    }
}

fn text(name: &str, value: impl Into<String>) -> Reading {
    Reading {
        name: name.into(),
        unit: "",
        value: Value::Text(value.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn show(pid: u8, data: &[u8]) -> Vec<String> {
        decode(pid, data).iter().map(Reading::to_string).collect()
    }

    /// Worked out by hand from the standard's formulas.
    #[test]
    fn decodes_known_values() {
        let cases: &[(u8, &[u8], &[&str])] = &[
            (0x04, &[0xFF], &["engine load: 100 %"]),
            (0x05, &[0x00], &["coolant temperature: -40 °C"]),
            (0x06, &[0x80], &["short-term fuel trim bank 1: 0 %"]),
            (0x07, &[0x00], &["long-term fuel trim bank 1: -100 %"]),
            (0x0C, &[0x1A, 0xF8], &["engine speed: 1726 rpm"]),
            (0x0E, &[0x97], &["timing advance: 11.5 °"]),
            (0x10, &[0x01, 0x9A], &["airflow: 4.1 g/s"]),
            (0x23, &[0x03, 0xA4], &["fuel rail pressure: 9320 kPa"]),
            (0x32, &[0xFF, 0xFC], &["evaporative system pressure: -1 Pa"]),
            (
                0x3C,
                &[0x08, 0x11],
                &["catalyst temperature bank 1 sensor 1: 166.5 °C"],
            ),
            (0x42, &[0x34, 0x2F], &["supply voltage: 13.359 V"]),
            (0x44, &[0x80, 0x00], &["commanded lambda: 1"]),
            (0xA6, &[0x00, 0x01, 0x00, 0x05], &["odometer: 6554.1 km"]),
            (
                0x01,
                &[0x81, 0x07, 0xE5, 0x21],
                &[
                    "check engine light: on",
                    "stored code count: 1",
                    "incomplete monitors: 2",
                ],
            ),
            (
                0x01,
                &[0x00, 0x77, 0x00, 0xFF],
                &[
                    "check engine light: off",
                    "stored code count: 0",
                    "incomplete monitors: 3",
                ],
            ),
            (0x02, &[0x03, 0x04], &["freeze frame code: P0304"]),
            (
                0x03,
                &[0x02, 0x00],
                &["fuel system 1: closed loop", "fuel system 2: off"],
            ),
            (
                0x13,
                &[0x33],
                &["oxygen sensors fitted: B1S1 B1S2 B2S1 B2S2"],
            ),
            (0x15, &[0x80, 0xFF], &["oxygen sensor 2 voltage: 0.64 V"]),
            (
                0x14,
                &[0x80, 0x80],
                &[
                    "oxygen sensor 1 voltage: 0.64 V",
                    "oxygen sensor 1 fuel trim: 0 %",
                ],
            ),
            (
                0x24,
                &[0x80, 0x00, 0x80, 0x00],
                &[
                    "wideband sensor 1 lambda: 1",
                    "wideband sensor 1 voltage: 4 V",
                ],
            ),
            (
                0x38,
                &[0x80, 0x00, 0x7F, 0x00],
                &[
                    "wideband sensor 5 lambda (with current): 1",
                    "wideband sensor 5 current: -1 mA",
                ],
            ),
            (
                0x55,
                &[0x80],
                &["secondary short-term fuel trim bank 1: 0 %"],
            ),
            (
                0x58,
                &[0x80, 0x00],
                &[
                    "secondary long-term fuel trim bank 2: 0 %",
                    "secondary long-term fuel trim bank 4: -100 %",
                ],
            ),
            (0x65, &[0x02, 0x00], &["gear selector: park or neutral"]),
            (0x65, &[0x02, 0x02], &["gear selector: in gear"]),
            (
                0x68,
                &[0x05, 0x37, 0x00, 0x38, 0x00, 0x00, 0x00],
                &[
                    "intake air temperature sensor 1: 15 °C",
                    "intake air temperature sensor 3: 16 °C",
                ],
            ),
        ];
        for (pid, data, expected) in cases {
            assert_eq!(show(*pid, data), *expected, "{pid:02X}");
        }
    }

    #[test]
    fn what_it_cannot_decode_stays_raw() {
        // Not in the table, the wrong length, and nothing marked as in use.
        assert_eq!(show(0x9F, &[0x01, 0xAB]), ["signal 9F: 01 AB raw"]);
        assert_eq!(show(0x0C, &[0x13]), ["signal 0C: 13 raw"]);
        assert_eq!(show(0x65, &[0x01, 0x01]), ["signal 65: 01 01 raw"]);
        assert_eq!(show(0x67, &[0x00, 0x47, 0x3B]), ["signal 67: 00 47 3B raw"]);
    }

    /// A name that two signals share would mix them up in an export.
    #[test]
    fn every_signal_has_its_own_names() {
        let mut names = BTreeSet::new();
        for pid in 0..=0xFF {
            // The length that is decoded to the most readings, with everything in use.
            let by_length = (1..=7).map(|n| decode(pid, &vec![0x7F; n]));
            let readings = by_length
                .max_by_key(|r| (r.len(), r[0].unit != "raw"))
                .unwrap();
            for reading in readings {
                assert!(!reading.name.contains([',', '"']), "{}", reading.name);
                assert!(names.insert(reading.name.clone()), "{}", reading.name);
            }
        }
    }
}
