//! Which data each ECU offers, and requests that can only read.
//!
//! An ECU describes what it supports in 4-byte masks, one per range of 32 IDs. The last
//! bit of a mask says whether to ask for the next range.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::adapter::Response;

/// The most live signals one CAN request can ask for.
pub const MAX_COMBINED: usize = 6;

/// The freeze-frame item with the code that stored the frame, or zero if there is none.
pub const FREEZE_FRAME_CODE: u8 = 0x02;

/// The vehicle information item with the VIN.
pub(crate) const VIN: u8 = 0x02;

/// The odometer. Requested alone, never combined with other signals, so that it can be
/// found and removed when a capture is de-identified.
pub(crate) const ODOMETER: u8 = 0xA6;

/// OBD-II services that list what they support. All of them only read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Service {
    /// Mode 01.
    LiveData,
    /// Mode 02: conditions stored when a code was set.
    FreezeFrame,
    /// Mode 06: on-board monitor results, such as misfires per cylinder.
    Monitors,
    /// Mode 09: VIN, calibration IDs and similar.
    VehicleInfo,
}

impl Service {
    pub const ALL: [Service; 4] = [
        Service::LiveData,
        Service::FreezeFrame,
        Service::Monitors,
        Service::VehicleInfo,
    ];

    fn mode(self) -> u8 {
        match self {
            Service::LiveData => 0x01,
            Service::FreezeFrame => 0x02,
            Service::Monitors => 0x06,
            Service::VehicleInfo => 0x09,
        }
    }
}

/// A request that reads. There is no way to build one that changes anything in the car,
/// such as mode `04`, which clears codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRequest(String);

impl ReadRequest {
    /// One item of a service. For [`Service::FreezeFrame`], of the first stored frame.
    pub fn item(service: Service, id: u8) -> Self {
        let frame = match service {
            Service::FreezeFrame => "00",
            _ => "",
        };
        Self(format!("{:02X}{id:02X}{frame}", service.mode()))
    }

    /// Several live signals at once. `None` unless there are 1 to [`MAX_COMBINED`].
    pub fn live_data(pids: &[u8]) -> Option<Self> {
        (1..=MAX_COMBINED).contains(&pids.len()).then(|| {
            let pids: String = pids.iter().map(|p| format!("{p:02X}")).collect();
            Self(format!("01{pids}"))
        })
    }

    pub fn stored_codes() -> Self {
        Self("03".into())
    }
    pub fn pending_codes() -> Self {
        Self("07".into())
    }
    pub fn permanent_codes() -> Self {
        Self("0A".into())
    }

    /// A request as written in a log, such as `010C0D`. `None` if it isn't one that the
    /// functions above could have built.
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.as_bytes().chunks(2).map(std::str::from_utf8);
        let bytes: Vec<u8> = digits
            .map(|d| u8::from_str_radix(d.ok()?, 16).ok())
            .collect::<Option<_>>()?;
        let request = match bytes.as_slice() {
            [0x01, pids @ ..] => Self::live_data(pids)?,
            [0x02, id, 0x00] => Self::item(Service::FreezeFrame, *id),
            [0x03] => Self::stored_codes(),
            [0x06, id] => Self::item(Service::Monitors, *id),
            [0x07] => Self::pending_codes(),
            [0x09, id] => Self::item(Service::VehicleInfo, *id),
            [0x0A] => Self::permanent_codes(),
            _ => return None,
        };
        // Otherwise it was written in another way, such as in lower case.
        (request.0 == text).then_some(request)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The bytes sent to the car: the mode, then what is asked for.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let byte = |i| u8::from_str_radix(&self.0[i..i + 2], 16).expect("requests are hex");
        (0..self.0.len()).step_by(2).map(byte).collect()
    }
}

impl fmt::Display for ReadRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the ECUs said they support.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Support {
    /// IDs per service and ECU (its CAN ID, e.g. `7E8`), without the masks' own IDs.
    ids: BTreeMap<(Service, String), BTreeSet<u8>>,
    /// Mask requests that got no usable answer. What they cover is unknown, which is not
    /// the same as unsupported.
    pub unknown: Vec<ReadRequest>,
}

impl Support {
    /// Ask for the masks of `service`, following them from range to range. Needs headers on.
    ///
    /// `send` returns `None` if the request timed out. A request without a usable answer is
    /// sent once more. If that fails too, it is noted in [`Support::unknown`] and the next
    /// range is asked for anyway. `NO DATA` means nothing is supported.
    pub fn discover<E>(
        &mut self,
        service: Service,
        mut send: impl FnMut(&ReadRequest) -> Result<Option<Response>, E>,
    ) -> Result<(), E> {
        for base in (0..=0xE0).step_by(0x20) {
            let request = ReadRequest::item(service, base);
            let mut more = None;
            for _attempt in 0..2 {
                more = send(&request)?.and_then(|r| self.add(service, base, &r));
                if more.is_some() {
                    break;
                }
            }
            match more {
                Some(true) => {}
                Some(false) => break,
                None => self.unknown.push(request),
            }
        }
        Ok(())
    }

    /// Note a reply to a mask request. Returns whether any ECU has more ranges, or `None`
    /// if the reply isn't usable.
    fn add(&mut self, service: Service, base: u8, reply: &Response) -> Option<bool> {
        let lines = match reply {
            Response::NoData => return Some(false),
            Response::Text(lines) => lines,
            _ => return None,
        };
        let mut more = None;
        for (ecu, mask) in lines.iter().filter_map(|l| parse_mask(service, base, l)) {
            let ids = self.ids.entry((service, ecu)).or_default();
            // The first bit is the ID after `base`, the last one the next range's mask.
            ids.extend(
                (1..0x20)
                    .filter(|n| mask >> (32 - n) & 1 == 1)
                    .map(|n| base + n as u8),
            );
            *more.get_or_insert(false) |= mask & 1 == 1;
        }
        more
    }

    /// Everything at least one ECU supports.
    pub fn ids(&self, service: Service) -> BTreeSet<u8> {
        let of_service = self.ids.iter().filter(|((s, _), _)| *s == service);
        of_service.flat_map(|(_, ids)| ids).copied().collect()
    }

    /// Whether `reply`, to [`FREEZE_FRAME_CODE`], shows that no ECU has a freeze frame.
    ///
    /// Every ECU that lists freeze-frame data has to say so. `false` if one is missing, a
    /// line can't be read, or it isn't known which ECUs to expect.
    pub fn no_freeze_frame(&self, reply: &Response) -> bool {
        let service = Service::FreezeFrame;
        let mask_lost = self.unknown.iter().any(|r| r.0.starts_with("02"));
        let expected: BTreeSet<&str> = self
            .ids
            .keys()
            .filter(|(s, _)| *s == service)
            .map(|(_, ecu)| ecu.as_str())
            .collect();
        let Response::Text(lines) = reply else {
            return false;
        };
        let empty: Option<Vec<String>> = lines
            .iter()
            .map(|l| {
                let (ecu, data) = parse_reply(service, FREEZE_FRAME_CODE, l)?;
                (data == [0, 0]).then_some(ecu)
            })
            .collect();
        !mask_lost
            && !expected.is_empty()
            && empty.is_some_and(|ecus| expected.iter().all(|e| ecus.iter().any(|x| x == e)))
    }

    /// What one ECU supports.
    pub fn ids_of(&self, service: Service, ecu: &str) -> BTreeSet<u8> {
        let ids = self.ids.get(&(service, ecu.to_string()));
        ids.cloned().unwrap_or_default()
    }
}

/// The ECU and mask in a line such as `7E8 06 41 00 BE 3F A8 13` or, with 29-bit IDs,
/// `18 DA F1 10 06 41 00 BE 3F A8 13`. `None` for anything else.
fn parse_mask(service: Service, base: u8, line: &str) -> Option<(String, u32)> {
    let (ecu, mask) = parse_reply(service, base, line)?;
    Some((ecu, u32::from_be_bytes(mask.try_into().ok()?)))
}

/// The ECU and the data in a single-frame reply to a request for `id`.
fn parse_reply(service: Service, id: u8, line: &str) -> Option<(String, Vec<u8>)> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let header = match tokens.first()?.len() {
        3 => 1,
        _ if tokens.starts_with(&["18", "DA"]) => 4,
        _ => return None,
    };
    let (header, frame) = tokens.split_at_checked(header)?;
    let hex = |t: &&str| u8::from_str_radix(t, 16).ok();
    let frame: Vec<u8> = frame.iter().map(hex).collect::<Option<_>>()?;
    let (&length, data) = frame.split_first()?;
    let answer: &[u8] = match service {
        Service::FreezeFrame => &[0x42, id, 0x00],
        _ => &[service.mode() + 0x40, id],
    };
    // Unused bytes may follow.
    let data = data.get(..usize::from(length))?.strip_prefix(answer)?;
    Some((header.join(" "), data.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[&str]) -> Response {
        Response::Text(lines.iter().map(|l| l.to_string()).collect())
    }

    /// Discover with `answer` for each request; returns what was sent too.
    fn discover(
        service: Service,
        mut answer: impl FnMut(&str) -> Option<Response>,
    ) -> (Support, Vec<String>) {
        let mut support = Support::default();
        let mut sent = Vec::new();
        let result: Result<(), ()> = support.discover(service, |r| {
            sent.push(r.to_string());
            Ok(answer(r.as_str()))
        });
        result.unwrap();
        (support, sent)
    }

    #[test]
    fn follows_the_masks_and_keeps_ecus_apart() {
        let (support, sent) = discover(Service::LiveData, |r| {
            Some(match r {
                "0100" => text(&["7E9 06 41 00 80 00 00 00", "7E8 06 41 00 00 18 00 01"]),
                "0120" => text(&["7E8 06 41 20 00 00 00 02 AA"]),
                _ => panic!("{r} isn't supported"),
            })
        });
        assert_eq!(sent, ["0100", "0120"]);
        let ids = |ecu| Vec::from_iter(support.ids_of(Service::LiveData, ecu));
        assert_eq!(ids("7E8"), [0x0C, 0x0D, 0x3F]);
        assert_eq!(ids("7E9"), [0x01]);
        assert_eq!(support.ids(Service::LiveData).len(), 4);
        assert!(support.ids(Service::Monitors).is_empty());
        assert!(support.unknown.is_empty());
    }

    #[test]
    fn asks_twice_and_carries_on_without_an_answer() {
        let mut lost = 1;
        let (support, sent) = discover(Service::Monitors, |r| match r {
            "0600" if lost > 0 => {
                lost -= 1;
                None
            }
            "0600" => Some(text(&["7E8 06 46 00 80 00 00 01"])),
            "0620" => Some(text(&["7E8 06 46 20 80 00 00"])),
            _ => Some(Response::NoData),
        });
        assert_eq!(sent, ["0600", "0600", "0620", "0620", "0640"]);
        assert_eq!(Vec::from_iter(support.ids(Service::Monitors)), [0x01]);
        assert_eq!(
            support.unknown,
            [ReadRequest::item(Service::Monitors, 0x20)]
        );
    }

    #[test]
    fn stops_after_the_last_range() {
        for service in Service::ALL {
            let (support, sent) = discover(service, |r| {
                let id = &r[2..4];
                let mode = service.mode() + 0x40;
                Some(text(&[&match service {
                    Service::FreezeFrame => format!("7E8 07 {mode:02X} {id} 00 FF FF FF FF"),
                    _ => format!("7E8 06 {mode:02X} {id} FF FF FF FF"),
                }]))
            });
            assert_eq!(sent.len(), 8);
            let ids = support.ids(service);
            assert_eq!(ids.len(), 8 * 31);
            assert!(ids.iter().all(|id| id % 0x20 != 0), "masks aren't data");
        }
    }

    #[test]
    fn reads_masks_only_from_matching_replies() {
        let parse = |line| parse_mask(Service::LiveData, 0x00, line);
        let mask = 0xBE3F_A813;
        assert_eq!(
            parse("7E8 06 41 00 BE 3F A8 13"),
            Some(("7E8".into(), mask))
        );
        assert_eq!(
            parse("18 DA F1 10 06 41 00 BE 3F A8 13"),
            Some(("18 DA F1 10".into(), mask))
        );
        for line in [
            "7E8 06 41 20 BE 3F A8 13",
            "7E8 06 49 00 BE 3F A8 13",
            "7E8 05 41 00 BE 3F A8",
            "7E8 03 7F 01 12",
            "41 00 BE 3F A8 13",
            "48 6B 10 41 00 BE 3F A8 13 9A",
            "7E8",
            "",
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
    }

    #[test]
    fn a_missing_freeze_frame_has_to_be_certain() {
        let masks = |lines: &'static [&'static str]| {
            discover(Service::FreezeFrame, move |_| Some(text(lines))).0
        };
        let both = masks(&["7E8 07 42 00 00 7F 9F 88 82", "7E9 07 42 00 00 58 1A 80 02"]);
        let (e8, e9) = ("7E8 05 42 02 00 00 00", "7E9 05 42 02 00 00 00");
        assert!(both.no_freeze_frame(&text(&[e8, e9])));
        assert!(both.no_freeze_frame(&text(&[e9, e8])));
        for reply in [
            text(&["7E8 05 42 02 00 03 04", e9]),
            text(&[e8]),
            text(&[e8, "7E9 03 7F 02 12"]),
            text(&[e8, e9, "7EA 05 42"]),
            Response::NoData,
        ] {
            assert!(!both.no_freeze_frame(&reply), "{reply:?}");
        }
        assert!(!Support::default().no_freeze_frame(&text(&[e8, e9])));
        let mut lost = both.clone();
        lost.unknown
            .push(ReadRequest::item(Service::FreezeFrame, 0x20));
        assert!(!lost.no_freeze_frame(&text(&[e8, e9])));
    }

    #[test]
    fn requests_only_read() {
        for service in Service::ALL {
            for id in 0..=0xFF {
                let request = ReadRequest::item(service, id);
                assert!(["01", "02", "06", "09"].contains(&&request.as_str()[..2]));
            }
        }
        assert_eq!(
            ReadRequest::item(Service::FreezeFrame, 0x0C).as_str(),
            "020C00"
        );
        let combined = ReadRequest::live_data(&[0x0C, 0x0D]).unwrap();
        assert_eq!(combined.as_str(), "010C0D");
        assert_eq!(ReadRequest::live_data(&[]), None);
        assert_eq!(ReadRequest::live_data(&[1; 7]), None);
        let codes = [
            ReadRequest::stored_codes(),
            ReadRequest::pending_codes(),
            ReadRequest::permanent_codes(),
        ];
        assert_eq!(codes.map(|c| c.0), ["03", "07", "0A"]);
    }

    #[test]
    fn reads_back_only_requests_it_can_build() {
        for text in ["010C", "010C0D", "020C00", "03", "06A5", "07", "0902", "0A"] {
            assert_eq!(ReadRequest::parse(text).unwrap().as_str(), text);
        }
        for text in [
            "",
            "0",
            "01",
            "04",
            "0400",
            "020C",
            "020C01",
            "0300",
            "010c",
            "10C",
            "01 0C",
            "+1+C",
            "ATZ",
            "010C0D040B10110F",
            "é",
        ] {
            assert_eq!(ReadRequest::parse(text), None, "{text}");
        }
    }
}
