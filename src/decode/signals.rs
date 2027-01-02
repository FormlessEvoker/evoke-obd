//! What the bytes of each live signal mean, from the OBD-II standard (SAE J1979).
//!
//! Signals that aren't listed, have another length than expected, or may have another scale on
//! this car, are returned as the bytes they are, so nothing is lost or guessed.
//!
//! The formulas were checked against the sources listed in `docs/architecture.md`.

use std::collections::BTreeSet;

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

/// The list of which signals from `41` to `60` the car supports.
const SUPPORTED_41_TO_60: u8 = 0x40;
/// Signals that say how large others can get. If that isn't the usual, neither is their scale.
const FULL_SCALES: u8 = 0x4F;
const FULL_SCALE_AIRFLOW: u8 = 0x50;

/// Signals that can't be decoded with the usual formula, because their scale differs on this
/// car, or may differ and isn't known yet.
#[derive(Debug, Clone, Default)]
pub(super) struct Rescaled(BTreeSet<u8>);

impl Rescaled {
    /// Learn from `data`, the value of signal `pid`, if it says anything about scales.
    pub(super) fn learn(&mut self, pid: u8, data: &[u8]) {
        match (pid, data) {
            // Until their values are read, all they could apply to is in doubt.
            (SUPPORTED_41_TO_60, &[_, b, _, _]) => {
                self.set(rescaled_by([true; 4]), b & 0x02 != 0);
                self.set(vec![0x10], b & 0x01 != 0);
            }
            (FULL_SCALES, &[a, b, c, d]) => {
                self.set(rescaled_by([true; 4]), false);
                // The same as the usual full scale, or 0, changes nothing.
                let usual = [2, 8, 128, 0];
                let maxima = [a, b, c, d];
                let changed = std::array::from_fn(|i| maxima[i] != 0 && maxima[i] != usual[i]);
                self.set(rescaled_by(changed), true);
            }
            // The other bytes are reserved.
            (FULL_SCALE_AIRFLOW, &[a, _, _, _]) => self.set(vec![0x10], a != 0),
            _ => {}
        }
    }

    fn set(&mut self, pids: Vec<u8>, rescaled: bool) {
        for pid in pids {
            if rescaled {
                self.0.insert(pid);
            } else {
                self.0.remove(&pid);
            }
        }
    }
}

/// The signals that hold any of these quantities. The voltage and current are of oxygen sensors,
/// and the pressure is that of the intake manifold.
fn rescaled_by([lambda, voltage, current, pressure]: [bool; 4]) -> Vec<u8> {
    let mut pids = Vec::new();
    if lambda {
        pids.push(0x44);
    }
    if lambda || voltage {
        pids.extend(0x24..=0x2B);
    }
    if lambda || current {
        pids.extend(0x34..=0x3B);
    }
    if pressure {
        pids.push(0x0B);
    }
    pids
}

/// The readings in `data`, the value of signal `pid`. Never empty.
pub(super) fn decode(pid: u8, data: &[u8], rescaled: &Rescaled) -> Vec<Reading> {
    if rescaled.0.contains(&pid) {
        return raw(pid, data);
    }
    if let Some(n) = NUMBERS.iter().find(|n| n.pid == pid) {
        if data.len() == n.bytes {
            return vec![num(n.name, n.unit, unsigned(data) * n.scale + n.offset)];
        }
    } else if let Some(readings) = decode_parts(pid, data) {
        return readings;
    }
    raw(pid, data)
}

fn raw(pid: u8, data: &[u8]) -> Vec<Reading> {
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
        // Instead of `13`, on cars with more than two banks.
        (0x1D, &[a]) => {
            let fitted = (0..8).filter(|n| a >> n & 1 == 1);
            let names: Vec<String> = fitted
                .map(|n| format!("B{}S{}", n / 2 + 1, n % 2 + 1))
                .collect();
            vec![text("oxygen sensors fitted (4 banks)", names.join(" "))]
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
        (FULL_SCALES, &[a, b, c, d]) => vec![
            text("full scale of lambda", full_scale(a, 1, "")),
            text("full scale of sensor voltage", full_scale(b, 1, " V")),
            text("full scale of sensor current", full_scale(c, 1, " mA")),
            text("full scale of manifold pressure", full_scale(d, 10, " kPa")),
        ],
        (FULL_SCALE_AIRFLOW, &[a, _, _, _]) => {
            vec![text("full scale of airflow", full_scale(a, 10, " g/s"))]
        }
        (0x51, &[a]) => vec![text("fuel type", fuel_type(a))],
        // Signed, like `32`, but in steps of 1 Pa.
        (0x54, &[a, b]) => {
            let pressure = f64::from(i16::from_be_bytes([a, b]));
            vec![num("evaporative system pressure (wide)", "Pa", pressure)]
        }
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
        (0x66, &[used, a, b, c, d]) if used & 0x03 != 0 => {
            let sensors = [("airflow sensor A", [a, b]), ("airflow sensor B", [c, d])];
            let sensors = sensors.iter().enumerate();
            sensors
                .filter(|(i, _)| used >> i & 1 == 1)
                .map(|(_, (name, raw))| num(*name, "g/s", unsigned(raw) / 32.0))
                .collect()
        }
        (0x67, [used, sensors @ ..]) if sensors.len() == 2 => {
            temperatures("coolant temperature sensor", *used, sensors)?
        }
        (0x68, [used, sensors @ ..]) if sensors.len() == 6 => {
            temperatures("intake air temperature sensor", *used, sensors)?
        }
        (0x9D, &[a, b, c, d]) => vec![
            num("engine fuel rate", "g/s", unsigned(&[a, b]) * 0.02),
            num("vehicle fuel rate", "g/s", unsigned(&[c, d]) * 0.02),
        ],
        (0xA4, &[used, gear, a, b]) if used & 0x03 != 0 => {
            let mut readings = Vec::new();
            if used & 0x01 != 0 {
                // 0 is neutral. Reverse can be reported as 1.
                readings.push(num("gear", "", f64::from(gear >> 4)));
            }
            if used & 0x02 != 0 {
                readings.push(num("gear ratio", "", unsigned(&[a, b]) * 0.001));
            }
            readings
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

/// 0 stands for the usual.
fn full_scale(value: u8, factor: u32, unit: &str) -> String {
    match value {
        0 => "standard".into(),
        _ => format!("{}{unit}", u32::from(value) * factor),
    }
}

fn fuel_system(status: u8) -> String {
    let known = match status {
        0 => "off",
        0x01 => "open loop (cold)",
        0x02 => "closed loop",
        0x04 => "open loop (load or fuel cut)",
        0x08 => "open loop (fault)",
        0x10 => "closed loop (fault)",
        // From newer editions of the standard, for cars that control the banks separately.
        0x20 => "bank 2 open loop (cold)",
        0x40 => "bank 2 open loop (load or fuel cut)",
        0x44 => "both banks open loop (load or fuel cut)",
        0x80 => "bank 2 open loop (fault)",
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
        // The sources disagree on 14 to 16.
        17 => "EMD",
        18 => "EMD+",
        19 => "heavy-duty OBD (partial)",
        20 => "heavy-duty OBD",
        21 => "WWH-OBD",
        23 => "heavy-duty EOBD stage I",
        24 => "heavy-duty EOBD stage I with NOx control",
        25 => "heavy-duty EOBD stage II",
        26 => "heavy-duty EOBD stage II with NOx control",
        27 => "heavy-duty zero emission",
        28 => "Brazil phase 1",
        29 => "Brazil phase 2",
        30 => "Korea",
        31 => "India I",
        32 => "India II",
        33 => "heavy-duty Euro VI",
        34 => "OBD with OBD-II and heavy-duty OBD",
        35 => "Brazil phase 3",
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
        9 => "bi-fuel on gasoline",
        10 => "bi-fuel on methanol",
        11 => "bi-fuel on ethanol",
        12 => "bi-fuel on LPG",
        13 => "bi-fuel on CNG",
        14 => "bi-fuel on propane",
        15 => "bi-fuel on electricity",
        16 => "bi-fuel on electricity and engine",
        17 => "hybrid gasoline",
        18 => "hybrid ethanol",
        19 => "hybrid diesel",
        20 => "hybrid on electricity",
        21 => "hybrid on electricity and engine",
        22 => "hybrid regenerating",
        23 => "bi-fuel on diesel",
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
        show_with(&Rescaled::default(), pid, data)
    }

    fn show_with(rescaled: &Rescaled, pid: u8, data: &[u8]) -> Vec<String> {
        let readings = decode(pid, data, rescaled);
        readings.iter().map(Reading::to_string).collect()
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
            (
                0x03,
                &[0x44, 0x12],
                &[
                    "fuel system 1: both banks open loop (load or fuel cut)",
                    "fuel system 2: unknown (12)",
                ],
            ),
            (0x1C, &[0x21], &["OBD standard: heavy-duty Euro VI"]),
            (0x1C, &[0x0E], &["OBD standard: unknown (14)"]),
            (
                0x1D,
                &[0x87],
                &["oxygen sensors fitted (4 banks): B1S1 B1S2 B2S1 B4S2"],
            ),
            (
                0x4F,
                &[0x00, 0x08, 0x00, 0x28],
                &[
                    "full scale of lambda: standard",
                    "full scale of sensor voltage: 8 V",
                    "full scale of sensor current: standard",
                    "full scale of manifold pressure: 400 kPa",
                ],
            ),
            (
                0x50,
                &[0x64, 0x00, 0x00, 0x00],
                &["full scale of airflow: 1000 g/s"],
            ),
            (0x51, &[0x11], &["fuel type: hybrid gasoline"]),
            (
                0x54,
                &[0xFF, 0x38],
                &["evaporative system pressure (wide): -200 Pa"],
            ),
            (
                0x66,
                &[0x01, 0x01, 0x90, 0xFF, 0xFF],
                &["airflow sensor A: 12.5 g/s"],
            ),
            (
                0x66,
                &[0x03, 0x01, 0x90, 0x00, 0x20],
                &["airflow sensor A: 12.5 g/s", "airflow sensor B: 1 g/s"],
            ),
            (
                0x9D,
                &[0x00, 0x32, 0x00, 0x64],
                &["engine fuel rate: 1 g/s", "vehicle fuel rate: 2 g/s"],
            ),
            (
                0xA4,
                &[0x03, 0x30, 0x05, 0xDC],
                &["gear: 3", "gear ratio: 1.5"],
            ),
            (0xA4, &[0x02, 0x30, 0x05, 0xDC], &["gear ratio: 1.5"]),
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

    #[test]
    fn signals_with_another_scale_stay_raw() {
        let lambda_and_volts = [0x80, 0x00, 0x80, 0x00];
        let is_raw = |rescaled: &Rescaled, pid| {
            let data: &[u8] = match pid {
                0x0B => &[0x64],
                0x10 | 0x44 => &[0x80, 0x00],
                _ => &lambda_and_volts,
            };
            decode(pid, data, rescaled)[0].unit == "raw"
        };
        let all = [0x0B, 0x10, 0x24, 0x2B, 0x34, 0x3B, 0x44];
        let raw = |rescaled: &Rescaled| -> Vec<u8> {
            all.into_iter().filter(|&p| is_raw(rescaled, p)).collect()
        };

        // Neither of the two that change scales is supported, as on both cars tested.
        let mut rescaled = Rescaled::default();
        rescaled.learn(0x40, &[0xFE, 0xD0, 0x0C, 0x01]);
        assert_eq!(raw(&rescaled), []);

        // Both are, so nothing is certain until they are read.
        rescaled.learn(0x40, &[0xFE, 0xD3, 0x0C, 0x01]);
        assert_eq!(raw(&rescaled), all);
        for (maxima, expected) in [
            ([0, 0, 0, 0], &[0x10][..]),
            ([2, 8, 128, 0], &[0x10]),
            ([4, 0, 0, 0], &[0x10, 0x24, 0x2B, 0x34, 0x3B, 0x44]),
            ([0, 5, 0, 0], &[0x10, 0x24, 0x2B]),
            ([0, 0, 64, 0], &[0x10, 0x34, 0x3B]),
            ([0, 0, 0, 40], &[0x0B, 0x10]),
        ] {
            rescaled.learn(0x4F, &maxima);
            assert_eq!(raw(&rescaled), expected, "{maxima:?}");
        }
        rescaled.learn(0x50, &[0, 0, 0, 0]);
        assert_eq!(raw(&rescaled), [0x0B]);
        rescaled.learn(0x50, &[100, 0, 0, 0]);
        assert_eq!(raw(&rescaled), [0x0B, 0x10]);
        assert_eq!(show_with(&rescaled, 0x0B, &[0x64]), ["signal 0B: 64 raw"]);
    }

    /// A name that two signals share would mix them up in an export.
    #[test]
    fn every_signal_has_its_own_names() {
        let mut names = BTreeSet::new();
        for pid in 0..=0xFF {
            // The length that is decoded to the most readings, with everything in use.
            let by_length = (1..=7).map(|n| decode(pid, &vec![0x7F; n], &Rescaled::default()));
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
