//! Turns raw replies from the engine ECU into values, trouble codes and misfire counts.
//!
//! Replies are kept as received, in logs and by [`crate::poll`], so a mistake here can be fixed
//! and the same data decoded again.
//!
//! ```
//! use evoke_obd::decode::{Decoded, Decoder};
//! use evoke_obd::support::ReadRequest;
//!
//! let mut decoder = Decoder::default();
//! let request = ReadRequest::parse("010C").unwrap();
//! let Ok(Decoded::Live(readings)) = decoder.decode(&request, "7E8 04 41 0C 13 51 \r\r") else {
//!     panic!("not live data");
//! };
//! assert_eq!(readings[0].to_string(), "engine speed: 1236.25 rpm");
//! ```

mod signals;

use std::collections::BTreeMap;
use std::fmt;

use crate::adapter::Response;
pub use crate::message::Problem;
use crate::message::{read, split_signals};
use crate::support::{FREEZE_FRAME_CODE, ReadRequest, VIN};

/// The monitor with the misfire counts of cylinder 1. The next ones follow, up to 12.
const FIRST_MISFIRES: u8 = 0xA2;
const LAST_MISFIRES: u8 = 0xAD;
/// Tests in those monitors, and the unit that says the value is a plain count.
const AVERAGE: u8 = 0x0B;
const THIS_CYCLE: u8 = 0x0C;
const COUNT: u8 = 0x24;

/// Decodes the replies of one polling session, in order.
///
/// A combined reply can only be split by knowing how long each signal is, and cars differ. The
/// lengths are learned from the single replies at the start of the session, so use a new
/// decoder for every session. The same goes for signals that say how others are scaled: on a car
/// that has them, what they apply to stays raw until they are read, and after that too if the
/// scale isn't the usual one.
#[derive(Debug, Clone, Default)]
pub struct Decoder {
    lengths: BTreeMap<u8, usize>,
    rescaled: signals::Rescaled,
}

/// What a reply holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    /// Usually several, as requests are combined and some signals have several parts.
    Live(Vec<Reading>),
    /// The code that stored the freeze frame, or `None` if there is no frame.
    FreezeFrameCode(Option<Code>),
    /// Conditions at the time when that code was set, not when they were read.
    FreezeFrame(Vec<Reading>),
    StoredCodes(Vec<Code>),
    PendingCodes(Vec<Code>),
    Misfires(Misfires),
    Vin(String),
    /// Something else, such as a list of what is supported. Not decoded.
    Other,
}

/// One value of a live or freeze-frame signal.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    /// Always the same for the same signal, and different from all others.
    pub name: String,
    /// Empty if it has none.
    pub unit: &'static str,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Number(f64),
    Text(String),
}

/// A trouble code, such as `P0304`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Code(pub [u8; 2]);

/// Misfires of one cylinder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Misfires {
    pub cylinder: u8,
    /// Counted since this driving cycle began.
    pub this_cycle: Option<u16>,
    /// Average of the last 10 driving cycles.
    pub average: Option<u16>,
}

impl Decoder {
    /// Decode `reply`, the text that the adapter sent for `request`. Checks it in the same way
    /// as [`crate::poll`] does before it reports a sample.
    pub fn decode(&mut self, request: &ReadRequest, reply: &str) -> Result<Decoded, Problem> {
        let response = Response::parse(request.as_str(), reply);
        let payload = read(request, &response, &self.lengths)?;
        // The checks made sure that the payload starts with the mode, and has what follows.
        Ok(match (request.bytes().as_slice(), &payload[1..]) {
            ([0x01, pid], [_, mask @ ..]) if pid % 0x20 == 0 => {
                self.rescaled.learn(*pid, mask);
                Decoded::Other
            }
            ([0x01 | 0x02 | 0x06, id, ..], _) if id % 0x20 == 0 => Decoded::Other,
            ([0x01, pid], [_, value @ ..]) => {
                self.lengths.insert(*pid, value.len());
                self.rescaled.learn(*pid, value);
                Decoded::Live(signals::decode(*pid, value, &self.rescaled))
            }
            ([0x01, pids @ ..], data) => {
                let signals = split_signals(pids, data, &self.lengths).ok_or(Problem::Mismatch)?;
                for (pid, value) in &signals {
                    self.rescaled.learn(*pid, value);
                }
                let readings = signals.iter();
                let readings =
                    readings.flat_map(|(pid, v)| signals::decode(*pid, v, &self.rescaled));
                Decoded::Live(readings.collect())
            }
            ([0x02, FREEZE_FRAME_CODE, _], [_, _, a, b]) => {
                Decoded::FreezeFrameCode(Some(Code([*a, *b])).filter(|c| c.0 != [0, 0]))
            }
            ([0x02, pid, _], [_, _, value @ ..]) => {
                Decoded::FreezeFrame(signals::decode(*pid, value, &self.rescaled))
            }
            ([0x03], [_, codes @ ..]) => Decoded::StoredCodes(Code::list(codes)),
            ([0x07], [_, codes @ ..]) => Decoded::PendingCodes(Code::list(codes)),
            ([0x06, id @ FIRST_MISFIRES..=LAST_MISFIRES], results) => {
                Decoded::Misfires(Misfires::new(id - FIRST_MISFIRES + 1, results))
            }
            ([0x09, VIN], [_, _, vin @ ..]) => {
                Decoded::Vin(String::from_utf8_lossy(vin).into_owned())
            }
            _ => Decoded::Other,
        })
    }
}

impl Misfires {
    /// From results of 9 bytes: monitor, test, unit, then value, minimum and maximum.
    fn new(cylinder: u8, results: &[u8]) -> Self {
        let count = |test| {
            let (results, _) = results.as_chunks::<9>();
            let result = results.iter().find(|r| r[1] == test && r[2] == COUNT)?;
            Some(u16::from_be_bytes([result[3], result[4]]))
        };
        Self {
            cylinder,
            this_cycle: count(THIS_CYCLE),
            average: count(AVERAGE),
        }
    }
}

impl Code {
    fn list(bytes: &[u8]) -> Vec<Self> {
        let (codes, _) = bytes.as_chunks::<2>();
        let codes = codes.iter().map(|&c| Self(c));
        // Some ECUs fill up the message with zeros.
        codes.filter(|c| c.0 != [0, 0]).collect()
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b] = self.0;
        let system = ['P', 'C', 'B', 'U'][usize::from(a >> 6)];
        write!(f, "{system}{:X}{:X}{b:02X}", a >> 4 & 0x3, a & 0xF)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // At most 4 decimals, which is finer than any signal needs. Adding 0 avoids `-0`.
            Value::Number(n) => write!(f, "{}", (n * 1e4).round() / 1e4 + 0.0),
            Value::Text(text) => f.write_str(text),
        }
    }
}

impl fmt::Display for Reading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.value)?;
        if !self.unit.is_empty() {
            write!(f, " {}", self.unit)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(request: &str, reply: &str) -> Result<Decoded, Problem> {
        Decoder::default().decode(&ReadRequest::parse(request).unwrap(), reply)
    }

    #[test]
    fn names_codes_of_all_systems() {
        for (bytes, name) in [
            ([0x03, 0x04], "P0304"),
            ([0x1A, 0xBC], "P1ABC"),
            ([0x41, 0x23], "C0123"),
            ([0x92, 0x34], "B1234"),
            ([0xC1, 0x00], "U0100"),
            ([0xF0, 0x01], "U3001"),
        ] {
            assert_eq!(Code(bytes).to_string(), name);
        }
    }

    #[test]
    fn reads_codes_spread_over_several_frames() {
        let reply = "7E8 10 08 43 03 03 04 01 71 \r7E8 21 C1 00 00 00 00 00 00 \r\r";
        let codes = vec![Code([0x03, 0x04]), Code([0x01, 0x71]), Code([0xC1, 0x00])];
        assert_eq!(decode("03", reply), Ok(Decoded::StoredCodes(codes)));
        let none = Ok(Decoded::PendingCodes(Vec::new()));
        assert_eq!(decode("07", "7E8 02 47 00 \r\r"), none);
    }

    #[test]
    fn counts_misfires() {
        let reply = "7E8 10 13 46 A5 0B 24 03 1D \r7E8 21 00 00 FF FF A5 0C 24 \r7E8 22 02 4F 00 00 FF FF 00 \r\r";
        let misfires = Misfires {
            cylinder: 4,
            this_cycle: Some(591),
            average: Some(797),
        };
        assert_eq!(decode("06A5", reply), Ok(Decoded::Misfires(misfires)));
        // Another unit, so not a count.
        let other = reply.replace("0C 24", "0C 01");
        let Ok(Decoded::Misfires(misfires)) = decode("06A5", &other) else {
            panic!("not misfires");
        };
        assert_eq!((misfires.this_cycle, misfires.average), (None, Some(797)));
    }

    #[test]
    fn combined_replies_need_the_lengths_from_single_ones() {
        let request = ReadRequest::parse("010C0D").unwrap();
        let reply = "7E8 06 41 0C 13 51 0D 20 \r\r";
        let mut decoder = Decoder::default();
        assert_eq!(decoder.decode(&request, reply), Err(Problem::Mismatch));
        for (single, reply) in [
            ("010C", "7E8 04 41 0C 00 00 \r\r"),
            ("010D", "7E8 03 41 0D 00 \r\r"),
        ] {
            let single = ReadRequest::parse(single).unwrap();
            decoder.decode(&single, reply).unwrap();
        }
        let Ok(Decoded::Live(readings)) = decoder.decode(&request, reply) else {
            panic!("not live data");
        };
        let readings: Vec<String> = readings.iter().map(Reading::to_string).collect();
        assert_eq!(
            readings,
            ["engine speed: 1236.25 rpm", "vehicle speed: 32 km/h"]
        );
    }

    /// Manifold pressure is read before the signal that may change its scale.
    #[test]
    fn waits_for_the_scale_if_the_car_may_change_it() {
        let mut decoder = Decoder::default();
        let mut units = |request: &str, reply: &str| -> Vec<&str> {
            let request = ReadRequest::parse(request).unwrap();
            match decoder.decode(&request, reply).unwrap() {
                Decoded::Live(r) | Decoded::FreezeFrame(r) => r.iter().map(|r| r.unit).collect(),
                _ => Vec::new(),
            }
        };
        let (pressure, reply) = ("010B", "7E8 03 41 0B 64 \r\r");
        assert_eq!(units(pressure, reply), ["kPa"]);
        assert!(units("0140", "7E8 06 41 40 00 02 00 00 \r\r").is_empty());
        assert_eq!(units(pressure, reply), ["raw"]);
        units("014F", "7E8 06 41 4F 00 00 00 00 \r\r");
        assert_eq!(units(pressure, reply), ["kPa"]);
        // Also within one reply, and for the freeze frame.
        let both = "7E8 10 08 41 0B 64 4F 00 00 \r7E8 21 00 28 00 00 00 00 00 \r\r";
        assert_eq!(units("010B4F", both), ["raw", "", "", "", ""]);
        assert_eq!(units("020B00", "7E8 04 42 0B 00 64 \r\r"), ["raw"]);
    }

    #[test]
    fn doubtful_replies_are_errors() {
        for (reply, problem) in [
            ("NO DATA\r\r", Problem::NoData),
            ("7E9 04 41 0C 13 51 \r\r", Problem::NotFromEngine),
            ("7E8 04 41 0C 13 \r\r", Problem::Damaged),
            ("7E8 03 41 0D 13 \r\r", Problem::Mismatch),
        ] {
            assert_eq!(decode("010C", reply), Err(problem), "{reply}");
        }
    }

    #[test]
    fn lists_of_what_is_supported_are_not_values() {
        for (request, reply) in [
            ("0100", "7E8 06 41 00 BF 9F A8 93 \r\r"),
            ("020000", "7E8 07 42 00 00 7F 9F 88 83 \r\r"),
            ("06A0", "7E8 06 46 A0 FE 00 00 00 \r\r"),
        ] {
            assert_eq!(decode(request, reply), Ok(Decoded::Other));
        }
    }
}
