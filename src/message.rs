//! Checks a reply from the engine ECU and takes it out of its CAN frames.
//!
//! Replies don't say which request they answer, so one counts only if it comes from the engine
//! ECU, is complete, and holds exactly what was asked for.

use std::collections::BTreeMap;

use crate::adapter::{AdapterError, Response};
use crate::support::{FREEZE_FRAME_CODE, ReadRequest, VIN};

/// CAN ID of the engine ECU's replies.
pub(crate) const ENGINE: &str = "7E8";

/// Why a reply isn't a reading.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    #[error("no data")]
    NoData,
    #[error("adapter error: {0:?}")]
    Adapter(AdapterError),
    #[error("not a reply from the engine ECU")]
    NotFromEngine,
    #[error("incomplete or damaged reply")]
    Damaged,
    #[error("the reply doesn't hold what was asked for")]
    Mismatch,
}

/// The engine ECU's message, if it is what `request` asked for.
pub(crate) fn read(
    request: &ReadRequest,
    response: &Response,
    lengths: &BTreeMap<u8, usize>,
) -> Result<Vec<u8>, Problem> {
    let lines = match response {
        Response::Text(lines) => lines,
        Response::NoData => return Err(Problem::NoData),
        Response::Error(e) => return Err(Problem::Adapter(e.clone())),
        Response::Ok | Response::Unknown => return Err(Problem::NotFromEngine),
    };
    let payload = reassemble(lines)?;
    if !answers(&request.bytes(), &payload, lengths) {
        return Err(Problem::Mismatch);
    }
    Ok(payload)
}

/// Put together the one message (ISO-TP) in `lines`, all of which must be the engine ECU's.
///
/// A CAN frame has 8 bytes, the first of which is the length or number. Only the last
/// frame may be shorter, or padded.
fn reassemble(lines: &[String]) -> Result<Vec<u8>, Problem> {
    let mut frames = Vec::new();
    for line in lines {
        let mut tokens = line.split_whitespace();
        if tokens.next() != Some(ENGINE) {
            return Err(Problem::NotFromEngine);
        }
        let byte = |t| u8::from_str_radix(t, 16).map_err(|_| Problem::Damaged);
        frames.push(tokens.map(byte).collect::<Result<Vec<u8>, _>>()?);
    }
    let (first, rest) = frames.split_first().ok_or(Problem::Damaged)?;
    match first.as_slice() {
        // Unused bytes may follow.
        [length @ 1..=7, data @ ..] if rest.is_empty() && data.len() <= 7 => {
            let data = data.get(..usize::from(*length)).ok_or(Problem::Damaged)?;
            Ok(data.to_vec())
        }
        [high @ 0x10..=0x1F, low, data @ ..] if data.len() == 6 => {
            let length = usize::from(high & 0x0F) << 8 | usize::from(*low);
            if length <= 7 || rest.len() != (length - 6).div_ceil(7) {
                return Err(Problem::Damaged);
            }
            let mut payload = data.to_vec();
            for (i, frame) in rest.iter().enumerate() {
                match frame.split_first() {
                    // Numbered from 1, starting over after 15.
                    Some((&n, data))
                        if usize::from(n) == 0x20 + (i + 1) % 16
                            && (data.len() == 7 || data.len() < 7 && i + 1 == rest.len()) =>
                    {
                        payload.extend(data)
                    }
                    _ => return Err(Problem::Damaged),
                }
            }
            if payload.len() < length {
                return Err(Problem::Damaged);
            }
            payload.truncate(length);
            Ok(payload)
        }
        _ => Err(Problem::Damaged),
    }
}

/// Whether `payload` holds exactly what `request` asked for.
fn answers(request: &[u8], payload: &[u8], lengths: &BTreeMap<u8, usize>) -> bool {
    let (Some((&mode, items)), Some((&reply, data))) =
        (request.split_first(), payload.split_first())
    else {
        return false;
    };
    if reply != mode + 0x40 {
        return false;
    }
    match (mode, items) {
        (0x01, &[pid]) => match data.split_first() {
            Some((&p, value)) => p == pid && is_value(pid, value, lengths),
            None => false,
        },
        (0x01, pids) => split_signals(pids, data, lengths).is_some(),
        // The same signals as live data, except for the code that stored the frame.
        (0x02, &[pid, frame]) => match data.strip_prefix(&[pid, frame]) {
            Some(value) if pid == FREEZE_FRAME_CODE => value.len() == 2,
            Some(value) => is_value(pid, value, lengths),
            None => false,
        },
        // The number of codes, then two bytes each.
        (0x03 | 0x07, []) => data
            .split_first()
            .is_some_and(|(&n, codes)| codes.len() == 2 * usize::from(n)),
        // A mask, or results of nine bytes that each start with the monitor's ID.
        (0x06, &[id]) if id % 0x20 == 0 => data.len() == 5 && data[0] == id,
        (0x06, &[id]) => {
            !data.is_empty()
                && data.len().is_multiple_of(9)
                && data.chunks(9).all(|result| result[0] == id)
        }
        // One VIN. ECUs without one may send zeros, as bytes or as text, or other filler.
        (0x09, &[VIN]) => data.strip_prefix(&[VIN, 1]).is_some_and(|vin| {
            vin.len() == 17
                && vin.iter().all(u8::is_ascii_alphanumeric)
                && vin.iter().any(|&c| c != b'0')
        }),
        _ => false,
    }
}

/// Whether `value` is as long as a mask or, if its length is known, the signal `pid`.
fn is_value(pid: u8, value: &[u8], lengths: &BTreeMap<u8, usize>) -> bool {
    let expected = if pid.is_multiple_of(0x20) {
        Some(4)
    } else {
        lengths.get(&pid).copied()
    };
    expected.map_or(!value.is_empty(), |n| value.len() == n)
}

/// Split a reply's `data` into signals. `None` unless it holds each of `pids` once, followed by
/// its value, and nothing else.
pub(crate) fn split_signals<'a>(
    pids: &[u8],
    mut data: &'a [u8],
    lengths: &BTreeMap<u8, usize>,
) -> Option<Vec<(u8, &'a [u8])>> {
    let mut missing = pids.to_vec();
    let mut signals = Vec::new();
    while let Some((&pid, rest)) = data.split_first() {
        let at = missing.iter().position(|&p| p == pid)?;
        missing.swap_remove(at);
        let (value, rest) = rest.split_at_checked(*lengths.get(&pid)?)?;
        signals.push((pid, value));
        data = rest;
    }
    missing.is_empty().then_some(signals)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::Service;

    fn check(request: &ReadRequest, reply: &str) -> Result<Vec<u8>, Problem> {
        let lengths = BTreeMap::from([(0x04, 1), (0x0C, 2), (0x0D, 1)]);
        let response = Response::parse(request.as_str(), reply);
        read(request, &response, &lengths)
    }

    #[test]
    fn accepts_only_complete_combined_replies() {
        let request = ReadRequest::live_data(&[0x0C, 0x0D, 0x04]).unwrap();
        let check = |reply| check(&request, reply);
        let good = "7E8 10 08 41 0C 13 1B 0D 00 \r7E8 21 04 50 00 00 00 00 00 \r\r";
        let payload = [0x41, 0x0C, 0x13, 0x1B, 0x0D, 0x00, 0x04, 0x50];
        assert_eq!(check(good), Ok(payload.to_vec()));
        let other_order = "7E8 10 08 41 04 50 0C 13 1B \r7E8 21 0D 00 00 00 00 00 00 \r\r";
        assert!(check(other_order).is_ok());

        for (reply, problem) in [
            ("NO DATA\r\r", Problem::NoData),
            ("CAN ERROR\r\r", Problem::Adapter(AdapterError::CanError)),
            ("?\r\r", Problem::NotFromEngine),
            ("41 0C 13 1B 0D 00 04 50 \r\r", Problem::NotFromEngine),
            ("7E9 04 41 0C 13 1B \r\r", Problem::NotFromEngine),
            // The second frame is missing, out of order or cut off.
            ("7E8 10 08 41 0C 13 1B 0D 00 \r\r", Problem::Damaged),
            (
                "7E8 10 08 41 0C 13 1B 0D 00 \r7E8 22 04 50 00 00 00 00 00 \r\r",
                Problem::Damaged,
            ),
            (
                "7E8 10 08 41 0C 13 1B 0D 00 \r7E8 21 04 \r\r",
                Problem::Damaged,
            ),
            ("7E8 05 41 0C 13\r\r", Problem::Damaged),
            ("\r\r", Problem::Damaged),
            // Only some of the signals, one too many, or a refusal.
            ("7E8 06 41 0C 13 1B 0D 00 \r\r", Problem::Mismatch),
            (
                "7E8 10 0A 41 0C 13 1B 0D 00 \r7E8 21 04 50 05 50 00 00 00 \r\r",
                Problem::Mismatch,
            ),
            ("7E8 03 7F 01 12 \r\r", Problem::Mismatch),
        ] {
            assert_eq!(check(reply), Err(problem), "{reply}");
        }
    }

    #[test]
    fn checks_every_kind_of_request() {
        let live = |pid| ReadRequest::item(Service::LiveData, pid);
        let misfires = ReadRequest::item(Service::Monitors, 0xA5);
        let frame = |pid| ReadRequest::item(Service::FreezeFrame, pid);
        for (request, good, bad) in [
            (live(0x0C), "7E8 04 41 0C 13 51", "7E8 03 41 0C 13"),
            (live(0x05), "7E8 03 41 05 47", "7E8 03 41 0D 47"),
            (
                live(0x20),
                "7E8 06 41 20 A0 07 F0 11",
                "7E8 05 41 20 A0 07 F0",
            ),
            (
                frame(0x0C),
                "7E8 05 42 0C 00 0C 85",
                "7E8 05 42 0C 01 0C 85",
            ),
            (frame(0x0C), "7E8 05 42 0C 00 0C 85", "7E8 04 42 0C 00 0C"),
            // Its length isn't known.
            (frame(0x05), "7E8 04 42 05 00 47", "7E8 03 42 05 00"),
            (
                frame(FREEZE_FRAME_CODE),
                "7E8 05 42 02 00 00 00",
                "7E8 04 42 02 00 00",
            ),
            (
                frame(0x00),
                "7E8 07 42 00 00 7F 9F 88 82",
                "7E8 06 42 00 00 7F 9F 88",
            ),
            (
                ReadRequest::stored_codes(),
                "7E8 04 43 01 03 04",
                "7E8 04 43 02 03 04",
            ),
            (ReadRequest::pending_codes(), "7E8 02 47 00", "7E8 02 43 00"),
            (
                misfires,
                "7E8 10 0A 46 A5 0B 24 03 1D\r7E8 21 00 00 FF FF 00 00 00",
                "7E8 10 0A 46 A4 0B 24 03 1D\r7E8 21 00 00 FF FF 00 00 00",
            ),
            (
                ReadRequest::item(Service::VehicleInfo, VIN),
                "7E8 10 14 49 02 01 54 45 53\r7E8 21 54 43 41 52 30 30 30\r7E8 22 30 30 30 30 30 30 31",
                "7E8 10 14 49 02 01 00 00 00\r7E8 21 00 00 00 00 00 00 00\r7E8 22 00 00 00 00 00 00 00",
            ),
            // Mostly zeros is fine, only zeros isn't.
            (
                ReadRequest::item(Service::VehicleInfo, VIN),
                "7E8 10 14 49 02 01 30 30 30\r7E8 21 30 30 30 30 30 30 30\r7E8 22 30 30 30 30 30 30 31",
                "7E8 10 14 49 02 01 30 30 30\r7E8 21 30 30 30 30 30 30 30\r7E8 22 30 30 30 30 30 30 30",
            ),
        ] {
            assert!(check(&request, good).is_ok(), "{good}");
            assert_eq!(check(&request, bad), Err(Problem::Mismatch), "{bad}");
        }
    }

    #[test]
    fn only_the_last_frame_may_be_short() {
        let codes = ReadRequest::stored_codes();
        let first = "7E8 10 10 43 07 01 01 01 02";
        let full = "7E8 21 01 03 01 04 01 05 01";
        for last in ["7E8 22 06 01 07", "7E8 22 06 01 07 00 00 00 00"] {
            assert!(check(&codes, &format!("{first}\r{full}\r{last}\r\r")).is_ok());
        }
        for rest in [
            // The first is a byte short, which the padding of the second would make up for.
            "7E8 21 01 03 01 04 01 05\r7E8 22 06 01 07 00 00 00 00",
            "7E8 21 01 03 01 04 01 05 01 00\r7E8 22 06 01 07 00 00 00 00",
            "7E8 21 01 03 01 04 01 05 01\r7E8 22 06 01 07 00 00 00 00 00",
            "7E8 21 01 03 01 04 01 05 01\r7E8 22 06 01",
        ] {
            let reply = format!("{first}\r{rest}\r\r");
            assert_eq!(check(&codes, &reply), Err(Problem::Damaged), "{rest}");
        }
        let too_long = "7E8 02 43 00 00 00 00 00 00 00";
        assert_eq!(check(&codes, too_long), Err(Problem::Damaged));
    }

    #[test]
    fn frame_numbers_start_over_after_fifteen() {
        // 6 bytes in the first frame, then 17 frames of 7.
        let mut lines = vec!["7E8 10 7D 00 00 00 00 00 00".to_string()];
        lines.extend((1..=17).map(|i| format!("7E8 {:02X} 1 2 3 4 5 6 7", 0x20 + i % 16)));
        assert_eq!(reassemble(&lines).unwrap().len(), 0x7D);
        lines.swap(3, 4);
        assert_eq!(reassemble(&lines), Err(Problem::Damaged));
    }
}
