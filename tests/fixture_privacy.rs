//! Fixtures come from a real car. Fail if one still identifies it.
//!
//! Covers VINs and the vehicle and date lines of a capture header. Calibration IDs are
//! not checked. Failures name the file and line but never print the value, since test
//! output can end up in CI logs.

use evoke_obd::transcript::unescape;

/// The VIN every fixture uses in place of the real one.
const FAKE_VIN: &str = "TESTCAR0000000001";

fn is_vin_char(c: char) -> bool {
    matches!(c, '0'..='9' | 'A'..='H' | 'J'..='N' | 'P' | 'R'..='Z')
}

/// The data bytes of a mode 09 reply line, without CAN header, ISO-TP framing or the
/// `0:` index used when headers are off. Empty for a length line such as `014`.
fn data_bytes(line: &str) -> Vec<u8> {
    let mut tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.first().is_some_and(|t| t.ends_with(':')) {
        tokens.remove(0);
    } else if tokens.len() > 2 && tokens[0].len() == 3 {
        let framing = if tokens[1].starts_with('1') { 3 } else { 2 };
        tokens.drain(..framing);
    }
    tokens
        .iter()
        .filter(|t| t.len() == 2)
        .filter_map(|t| u8::from_str_radix(t, 16).ok())
        .collect()
}

/// Problems found in a transcript, as `line N: what`.
fn problems(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut command = String::new();
    for (i, line) in text.lines().enumerate() {
        let mut report = |what: &str| found.push(format!("line {}: {what}", i + 1));

        let plain_vin = line
            .split(|c: char| !c.is_ascii_alphanumeric())
            .map(str::to_ascii_uppercase)
            .any(|w| {
                w.len() == 17
                    && w.chars().all(is_vin_char)
                    && w.chars().any(|c| c.is_ascii_digit())
                    && w != FAKE_VIN
            });
        if plain_vin {
            report("looks like a VIN");
        }

        if let Some(comment) = line.strip_prefix('#') {
            let fields = ["make:", "model:", "year:", "date:"];
            if fields.iter().any(|f| comment.trim_start().starts_with(f)) {
                report("capture header names the vehicle or date");
            }
        } else if let Some(cmd) = line.strip_prefix('>') {
            command = cmd.split_whitespace().collect::<String>().to_uppercase();
        } else if line.starts_with(['<', '!', '~']) {
            let reply = unescape(&line[1..]);
            let compact: String = reply.split_whitespace().collect();
            if !command.starts_with("0902") && !compact.contains("490201") {
                continue;
            }
            let bytes: Vec<u8> = reply.split(['\r', '\n']).flat_map(data_bytes).collect();
            // Fail unless it is exactly the fake VIN, so a layout this can't read is
            // reported rather than passed. Only a reply with no digits has no VIN.
            let expected = [&[0x49, 0x02, 0x01], FAKE_VIN.as_bytes()].concat();
            let has_data = compact.chars().any(|c| c.is_ascii_digit());
            if has_data && bytes != expected {
                report("VIN reply is not the fake VIN");
            }
        }
    }
    found
}

#[test]
fn fixtures_do_not_identify_the_car() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    let mut checked = 0;
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        found.extend(problems(&text).iter().map(|p| format!("{name}, {p}")));
        checked += 1;
    }
    assert!(checked > 0, "no fixtures found in {dir}");
    assert!(found.is_empty(), "{found:#?}");
}

/// `vin` as the adapter reports it, with CAN headers on and off.
fn vin_replies(vin: &str) -> [String; 2] {
    let hex: Vec<String> = vin.bytes().map(|b| format!("{b:02X}")).collect();
    let (a, b, c) = (
        hex[..3].join(" "),
        hex[3..10].join(" "),
        hex[10..].join(" "),
    );
    [
        format!("> 0902\n< 7E8 10 14 49 02 01 {a} \\r7E8 21 {b} \\r7E8 22 {c} \\r\\r\n"),
        format!("> 0902\n< 014 \\r0: 49 02 01 {a} \\r1: {b} \\r2: {c} \\r\\r\n"),
    ]
}

#[test]
fn detects_identifying_data() {
    // A made-up VIN, not a real car's.
    let other = "1ZZZZ00Z0ZZ000000";
    for reply in vin_replies(FAKE_VIN) {
        assert!(problems(&reply).is_empty());
    }
    for reply in vin_replies(other) {
        assert_eq!(problems(&reply).len(), 1);
        // Found by its content even if the command differs, or spaces are off.
        assert_eq!(problems(&reply.replace("0902", "09 02 1")).len(), 1);
        assert_eq!(problems(&reply.replace("> 0902", "> x")).len(), 1);
        let (cmd, rest) = reply.split_once('\n').unwrap();
        let unspaced = format!("{cmd}\n{}", rest.replace(' ', ""));
        assert_eq!(problems(&unspaced).len(), 1);
    }
    assert_eq!(problems(&format!("# car {other}\n")).len(), 1);
    assert_eq!(problems("# make: Test\n").len(), 1);
    assert!(problems("> 0902\n< NO DATA\\r\\r\n").is_empty());
    assert!(problems("> 0902\n!\n").is_empty());
}
