//! Decoding what real cars sent, against what the findings say about them.

use std::collections::BTreeMap;
use std::path::Path;

use evoke_obd::decode::{Decoded, Decoder, Reading};
use evoke_obd::support::ReadRequest;
use evoke_obd::transcript;

const FIRST_CAR: &str = "capture_first_vehicle_freeze_frame.txt";
const SECOND_CAR: &str = "capture_second_vehicle_everything.txt";

/// Every reply of the engine ECU in a capture, decoded, with its request.
fn decode(fixture: &str) -> Vec<(String, Decoded)> {
    let dir = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"));
    let mut decoder = Decoder::default();
    let mut all = Vec::new();
    for exchange in transcript::load(&dir.join(fixture)).unwrap() {
        let Some(request) = ReadRequest::parse(&exchange.command) else {
            continue; // For the adapter.
        };
        // Captures ask all ECUs, unlike the logger.
        let engine = exchange.response.split('\r');
        let engine: Vec<&str> = engine.filter(|l| l.starts_with("7E8")).collect();
        // The logger doesn't ask for these, so their replies can't be checked.
        let code = request.as_str();
        let unchecked = code == "0A" || code.starts_with("09") && code != "0902";
        if engine.is_empty() || unchecked {
            continue;
        }
        let decoded = decoder
            .decode(&request, &engine.join("\r"))
            .unwrap_or_else(|e| panic!("{fixture}, {request}: {e}"));
        all.push((request.to_string(), decoded));
    }
    all
}

/// The first live readings by name, without units.
fn live(decoded: &[(String, Decoded)]) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for (_, decoded) in decoded {
        if let Decoded::Live(readings) = decoded {
            for r in readings {
                values
                    .entry(r.name.clone())
                    .or_insert_with(|| r.value.to_string());
            }
        }
    }
    values
}

fn misfires(decoded: &[(String, Decoded)]) -> Vec<(u8, Option<u16>, Option<u16>)> {
    let misfires = decoded.iter().filter_map(|(_, d)| match d {
        Decoded::Misfires(m) => Some((m.cylinder, m.this_cycle, m.average)),
        _ => None,
    });
    misfires.collect()
}

#[test]
fn first_car_with_a_stored_code() {
    let all = decode(FIRST_CAR);
    let values = live(&all);
    for (name, value) in [
        ("check engine light", "on"),
        ("stored code count", "1"),
        ("incomplete monitors", "0"),
        ("engine speed", "0"),
        ("coolant temperature", "31"),
        ("coolant temperature sensor 1", "31"),
        ("supply voltage", "11.584"),
        ("barometric pressure", "100"),
        ("intake air temperature", "15"),
        ("intake air temperature sensor 1", "15"),
        ("distance since codes cleared", "13387"),
    ] {
        assert_eq!(values[name], value, "{name}");
    }
    assert_eq!(
        misfires(&all),
        [
            (1, Some(0), Some(0)),
            (2, Some(0), Some(1)),
            (3, Some(0), Some(1)),
            (4, Some(68), Some(797)),
        ]
    );
    for (_, decoded) in &all {
        match decoded {
            Decoded::StoredCodes(codes) => assert_eq!(codes[0].to_string(), "P0304"),
            Decoded::PendingCodes(codes) => assert!(codes.is_empty()),
            Decoded::FreezeFrameCode(code) => assert_eq!(code.unwrap().to_string(), "P0304"),
            _ => {}
        }
    }
    let frame = all.iter().filter_map(|(_, d)| match d {
        Decoded::FreezeFrame(readings) => Some(readings.iter().map(Reading::to_string)),
        _ => None,
    });
    let frame: Vec<String> = frame.flatten().collect();
    for reading in [
        "engine speed: 801.25 rpm",
        "coolant temperature: 61 °C",
        "vehicle speed: 0 km/h",
        "time since engine start: 790 s",
    ] {
        assert!(frame.contains(&reading.to_string()), "{reading}: {frame:?}");
    }
}

#[test]
fn second_car_without_codes() {
    let all = decode(SECOND_CAR);
    let values = live(&all);
    for (name, value) in [
        ("check engine light", "off"),
        ("engine speed", "1322.5"),
        ("fuel system 1", "closed loop"),
        ("fuel type", "gasoline"),
        ("gear selector", "park or neutral"),
        ("supply voltage", "13.964"),
    ] {
        assert_eq!(values[name], value, "{name}");
    }
    assert!(all.iter().any(|(_, d)| *d == Decoded::StoredCodes(vec![])));
    assert!(
        all.iter()
            .any(|(_, d)| *d == Decoded::FreezeFrameCode(None))
    );
    assert_eq!(misfires(&all).len(), 6);
}

#[test]
fn every_signal_of_both_cars_is_known() {
    for fixture in [FIRST_CAR, SECOND_CAR] {
        let all = decode(fixture);
        let combined = all.iter().filter(|(request, _)| request.len() > 4);
        assert!(combined.count() > 5, "{fixture}");
        for (request, decoded) in &all {
            if let Decoded::Live(readings) | Decoded::FreezeFrame(readings) = decoded {
                let raw = readings.iter().find(|r| r.unit == "raw");
                assert_eq!(raw, None, "{fixture}, {request}");
            }
        }
    }
}
