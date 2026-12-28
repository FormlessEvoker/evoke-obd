//! Fixtures come from a real car. Fail if one still identifies it.
//!
//! VINs and the vehicle and date lines of a capture header are checked here, separately from
//! the code that removes them. Everything else, such as calibration IDs, is checked by
//! cleaning each fixture again and expecting no change. Failures name the file and line but never print the value, since test
//! output can end up in CI logs.

use evoke_obd::adapter::Response;
use evoke_obd::deidentify::deidentify;
use evoke_obd::transcript::{self, unescape};

/// The VIN every fixture uses in place of the real one.
const FAKE_VIN: &str = "TESTCAR0000000001";

fn is_vin_char(c: char) -> bool {
    matches!(c, '0'..='9' | 'A'..='H' | 'J'..='N' | 'P' | 'R'..='Z')
}

fn is_hex(token: &str, len: usize) -> bool {
    token.len() == len && token.chars().all(|c| c.is_ascii_hexdigit())
}

/// The data bytes of one line of a mode 09 reply, without CAN header, ISO-TP framing or
/// the `0:` index used when headers are off. Empty for a length line such as `014`, the
/// echo and adapter messages. `None` if the line is anything else: it may hold data this
/// can't read.
fn data_bytes(command: &str, line: &str) -> Option<Vec<u8>> {
    // Data can share a line with a message (`7E8 ... <DATA ERROR`), so a message may
    // have no more digits than `ERR94`.
    let digits = line.chars().filter(char::is_ascii_digit).count();
    let is_message = match Response::parse(command, line) {
        Response::Text(lines) => lines.is_empty(),
        _ => true,
    };
    let is_echo = line.trim().eq_ignore_ascii_case(command);
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let data = match tokens.as_slice() {
        _ if is_echo || (is_message && digits <= 2) => return Some(Vec::new()),
        [length] if is_hex(length, 3) => return Some(Vec::new()),
        [index, data @ ..] if index.len() == 2 && index.ends_with(':') => data,
        [header, first, _, data @ ..] if is_hex(header, 3) && first.starts_with('1') => data,
        [header, _, data @ ..] if is_hex(header, 3) => data,
        _ => return None,
    };
    data.iter()
        .map(|t| {
            is_hex(t, 2)
                .then(|| u8::from_str_radix(t, 16).ok())
                .flatten()
        })
        .collect()
}

/// Problems found in a transcript, as `line N: what`.
fn problems(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut command = String::new();
    for (i, line) in text.lines().enumerate() {
        let mut report = |what: &str| found.push(format!("line {}: {what}", i + 1));

        // Unescaped, or the `r` of a `\r` would run into the word after it.
        let plain_vin = unescape(line)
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
            let bytes: Option<Vec<Vec<u8>>> = reply
                .split(['\r', '\n'])
                .map(|l| data_bytes(&command, l))
                .collect();
            // Fail unless it is exactly the fake VIN, so a layout this can't read is
            // reported rather than passed.
            let expected = [&[0x49, 0x02, 0x01], FAKE_VIN.as_bytes()].concat();
            if !bytes.is_some_and(|b| {
                let b = b.concat();
                b.is_empty() || b == expected
            }) {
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

#[test]
fn cleaning_a_fixture_changes_no_reply() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        // Comments may differ: fixtures have handwritten ones.
        let cleaned = deidentify(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let before = transcript::parse(&text).unwrap();
        let after = transcript::parse(&cleaned.text).unwrap();
        // Not assert_eq, which would print the values.
        assert!(before == after, "{name}: has identifying data");
    }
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

#[test]
fn detects_a_vin_missed_in_one_of_several_replies() {
    let [good, _] = vin_replies(FAKE_VIN);
    let [other, _] = vin_replies("1ZZZZ00Z0ZZ000000");
    let other = other.strip_prefix("> 0902\n< ").unwrap();
    let other = other.replace("7E8", "7E9").replace(' ', "");
    let mixed = good.replace(" \\r\\r\n", &format!(" \\r{other}"));
    assert!(mixed.contains("7E9"), "{mixed}");
    assert_eq!(problems(&mixed).len(), 1);
}

#[test]
fn detects_a_vin_next_to_an_escaped_line_break() {
    let reply = "> x\n< \\r1ZZZZ00Z0ZZ000000\\r\\r\n";
    assert_eq!(problems(reply).len(), 1);
}

#[test]
fn adapter_messages_are_not_vins() {
    for reply in [
        "ERR94\\r\\r",
        "0902\\rNO DATA\\r\\r",
        "SEARCHING...\\rUNABLE TO CONNECT\\r\\r",
    ] {
        let found = problems(&format!("> 0902\n< {reply}\n"));
        assert!(found.is_empty(), "{reply}: {found:?}");
    }
    // A message doesn't excuse the data around it.
    let [reply, _] = vin_replies("1ZZZZ00Z0ZZ000000");
    let with_error = reply.replace("\\r\\r", "<DATA ERROR\\rERR94\\r\\r");
    assert_eq!(problems(&with_error).len(), 1);
    let searching = reply
        .replace("< ", "< SEARCHING...")
        .replace("\\r7E8", "\\rSEARCHING...7E8");
    assert_eq!(problems(&searching).len(), 1);
}
