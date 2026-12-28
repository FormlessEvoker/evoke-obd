//! All identifiers here are made up, not from a real car.

use evoke_obd::deidentify::{Cleaned, FAKE_VIN, Refused, deidentify};
use evoke_obd::transcript;

const VIN: &str = "1ZZZZ00Z0ZZ000000";
const ID: &[u8] = b"ZZ-9876\0\0\0\0\0\0\0\0\0";
const OTHER_ID: &[u8] = b"QQ-1234-LONGER\0\0";

fn hex(bytes: &[u8]) -> Vec<String> {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// `payload` as ISO-TP frames from `header`, one per line, padded with `pad`.
fn frames(header: &str, payload: &[u8], pad: u8) -> Vec<String> {
    let mut frames = vec![[&[0x10, payload.len() as u8], &payload[..6]].concat()];
    for (i, chunk) in payload[6..].chunks(7).enumerate() {
        frames.push([&[0x20 | ((i as u8 + 1) % 16)], chunk].concat());
    }
    frames
        .into_iter()
        .map(|mut f| {
            f.resize(8, pad);
            format!("{header} {} ", hex(&f).join(" "))
        })
        .collect()
}

/// The same with headers off: a length line, then numbered frames.
fn numbered(payload: &[u8]) -> Vec<String> {
    let mut lines = vec![format!("{:03X} ", payload.len())];
    lines.push(format!("0: {} ", hex(&payload[..6]).join(" ")));
    for (i, chunk) in payload[6..].chunks(7).enumerate() {
        let mut chunk = chunk.to_vec();
        chunk.resize(7, 0);
        lines.push(format!("{:X}: {} ", (i + 1) % 16, hex(&chunk).join(" ")));
    }
    lines
}

fn exchange(command: &str, lines: &[String]) -> String {
    format!("> {command}\n< {}\\r\\r\n", lines.join("\\r"))
}

fn vin_payload(vin: &str) -> Vec<u8> {
    [&[0x49, 0x02, 0x01], vin.as_bytes()].concat()
}

fn id_payload(ids: &[&[u8]]) -> Vec<u8> {
    [&[0x49, 0x04, ids.len() as u8], ids.concat().as_slice()].concat()
}

/// Cleaned text without the comment at the top, after checking what always holds.
fn clean(text: &str) -> (String, Cleaned) {
    let cleaned = deidentify(text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    let again = deidentify(&cleaned.text).unwrap();
    assert_eq!(again.text, cleaned.text, "cleaning twice changes nothing");
    let (before, after) = (
        transcript::parse(text).unwrap(),
        transcript::parse(&cleaned.text).unwrap(),
    );
    assert_eq!(before.len(), after.len());
    for (b, a) in before.iter().zip(&after) {
        assert_eq!(b.command, a.command);
        assert_eq!(b.response.len(), a.response.len(), "length is kept");
    }
    let body = cleaned.text.lines().skip(2).map(|l| format!("{l}\n"));
    (body.collect(), cleaned)
}

fn refused_lines(text: &str) -> Vec<usize> {
    match deidentify(text) {
        Err(Refused::Unreadable(p)) => p.iter().map(|p| p.line).collect(),
        other => panic!("expected a refusal: {other:?}\n{text}"),
    }
}

#[test]
fn replaces_the_vin_in_every_layout() {
    type Layout = fn(&str) -> Vec<String>;
    let layouts: [Layout; 5] = [
        |v| frames("7E8", &vin_payload(v), 0),
        |v| frames("18 DA F1 10", &vin_payload(v), 0),
        |v| numbered(&vin_payload(v)),
        |v| {
            let lines = frames("7E8", &vin_payload(v), 0);
            lines.iter().map(|l| l.replace(' ', "")).collect()
        },
        |v| {
            let lines = frames("18DAF110", &vin_payload(v), 0);
            lines.iter().map(|l| l.replace(' ', "")).collect()
        },
    ];
    for layout in layouts {
        // Recognized by its content, whatever the request looked like.
        for command in ["0902", "09 02 1", "STPX H:7E0, D:0902"] {
            let (text, cleaned) = clean(&exchange(command, &layout(VIN)));
            assert_eq!(text, exchange(command, &layout(FAKE_VIN)));
            assert_eq!(cleaned.vins, 1);
        }
    }
}

#[test]
fn replaces_calibration_ids_from_interleaved_ecus() {
    let build = |a: &[u8], b: &[u8]| {
        let two = frames("7E8", &id_payload(&[a, b]), 0);
        let one = frames("7E9", &id_payload(&[b]), 0);
        let mut lines = vec![two[0].clone(), one[0].clone()];
        lines.extend([&two[1], &one[1], &two[2], &two[3], &one[2]].map(String::clone));
        lines.extend(two[4..].iter().cloned());
        exchange("0904", &lines)
    };
    let (text, cleaned) = clean(&build(ID, OTHER_ID));
    // The same ID gets the same replacement, numbered by which reply is complete first.
    let expected = build(b"TS2CAL0\0\0\0\0\0\0\0\0\0", b"TS1CAL00000000\0\0");
    assert_eq!(text, expected);
    assert_eq!(cleaned.calibration_ids, 3);
}

#[test]
fn replaces_calibration_ids_with_headers_off() {
    let (a, b) = (
        numbered(&id_payload(&[ID])),
        numbered(&id_payload(&[OTHER_ID])),
    );
    let lines = [&a[0], &a[1], &b[0], &b[1], &b[2], &a[2], &a[3], &b[3]].map(String::clone);
    let (text, cleaned) = clean(&exchange("0904", &lines));
    assert_eq!(cleaned.calibration_ids, 2);
    for part in ["39 38", "2D 31", "4C 4F", "51", "5A"] {
        assert!(!text.contains(part), "{part} left in {text}");
    }
}

#[test]
fn replaces_a_vin_split_by_a_timeout() {
    let whole = |vin| format!("{}\\r\\r", frames("7E8", &vin_payload(vin), 0).join("\\r"));
    // Everywhere it can break, except inside an escape.
    for at in (0..whole(VIN).len()).filter(|&at| !whole(VIN)[..at].ends_with('\\')) {
        let split = |vin| {
            let text = whole(vin);
            format!(
                "> 0902\n! {}\n# late reply, complete 6000 ms; not used\n~ {}\n",
                &text[..at],
                &text[at..]
            )
        };
        assert_eq!(clean(&split(VIN)).0, split(FAKE_VIN));
        // Without the rest, it's refused unless every byte had arrived.
        if at > 0 && at < whole(VIN).trim_end_matches("\\r").trim_end().len() {
            assert_eq!(
                refused_lines(&format!("> 0902\n! {}\n", &whole(VIN)[..at])),
                [2]
            );
        }
    }
    clean("> 0902\n!\n");
}

#[test]
fn zeroes_vehicle_information_it_does_not_know() {
    for (command, reply, expected) in [
        (
            "0906",
            "7E8 07 49 06 01 12 34 56 78 ",
            "7E8 07 49 06 00 00 00 00 00 ",
        ),
        ("090D", "49 0D 01 41 42 ", "49 0D 00 00 00 "),
        (
            "22F190",
            "7E8 05 62 F1 90 31 5A AA AA ",
            "7E8 05 62 F1 90 00 00 00 00 ",
        ),
        (
            "STPX D:22F190, H:0315A5A0",
            "62 F1 90 31 5A 5A ",
            "62 F1 90 00 00 00 ",
        ),
        ("STSN", "110012345678", "000000000000"),
        // The odometer.
        (
            "01A6",
            "7E8 06 41 A6 00 12 34 56 ",
            "7E8 06 41 A6 00 00 00 00 ",
        ),
        ("02A600", "42 A6 00 00 12 34 56 ", "42 A6 00 00 00 00 00 "),
        (
            "010DA6",
            "41 0D 32 A6 00 12 34 56 ",
            "41 0D 00 00 00 00 00 00 ",
        ),
        ("AT@2", "MY CAR", "00 000"),
        (
            "ATI",
            "ELM327 v1.4b / MY CAR / ZZ-9876",
            "000000 00.00 / 00 000 / 00-0000",
        ),
        ("ATI", VIN, "00000000000000000"),
        ("ATI", "7E8 21 5A 5A ", "000 00 00 00 "),
        ("ATDP", "MY CAR", "00 000"),
    ] {
        let (text, cleaned) = clean(&exchange(command, &[reply.into()]));
        assert_eq!(text, exchange(command, &[expected.into()]));
        assert_eq!(cleaned.blanked, 1);
    }
}

#[test]
fn keeps_harmless_replies() {
    for (command, reply) in [
        ("0900", "7E8 06 49 00 55 40 00 00 "),
        ("0901", "49 01 05 "),
        ("0908", "49 08 01 00 02 "),
        ("0101", "7E8 06 41 01 81 07 E5 00 00 "),
        ("010C0D", "SEARCHING...41 0C 0E 04 0D 00 "),
        ("03", "7E8 04 43 01 03 04 \\r7E9 02 43 00 "),
        ("22F190", "7E8 03 7F 22 31 "),
        ("0902", "0902\\rNO DATA"),
        ("0902", "ERR94"),
        ("ATDPN", "A6"),
        ("ATRV", "14.2V"),
        ("ATI", "ELM327 v1.4b"),
        ("ATSTFF", "?"),
        ("ATDP", "AUTO, ISO 15765-4 (CAN 11/500)"),
        ("ATIGN", "ON"),
        ("STI", "STN2232 v5.12.4"),
        ("0100", "BUS INIT: ...ERROR"),
        ("0100", "SEARCHING...\\rSTOPPED"),
    ] {
        let text = exchange(command, &[reply.into()]);
        assert_eq!(clean(&text).0, text);
    }
}

#[test]
fn zeroes_leftovers_in_unused_bytes() {
    // The end of a VIN reply, left in the ECU's buffer.
    for left in ["39 38 37 36", "39 39 39 39", "39"] {
        let reply = |unused: &str| exchange("010D", &[format!("7E8 03 41 0D 00 {unused} ")]);
        let zeros = vec!["00"; left.split(' ').count()].join(" ");
        assert_eq!(clean(&reply(left)).0, reply(&zeros));
    }
}

#[test]
fn refuses_what_it_cannot_read() {
    let vin = frames("7E8", &vin_payload(VIN), 0);
    let joined = vin.join("\\r");
    for (command, reply) in [
        ("0902", vin[..2].join("\\r")),
        ("0902", vin[1..].join("\\r")),
        ("0902", [&*vin[0], &vin[2], &vin[1]].join("\\r")),
        ("0902", format!("{joined}<DATA ERROR")),
        ("0902", joined.replace("7E8 ", "7E8 8 ")),
        ("0902", joined.replace("7E8", "48 6B 10")),
        ("0101", "48 6B 10 41 01 81 07 E5 00 9A ".into()),
        ("0101", "48 6B 10 49 02 01 00 00 00 31 9A ".into()),
        ("0902", "49 02 01 00 00 00 31 ".into()),
        ("0902", "AB CD <DATA ERROR".into()),
        ("0902", "something else".into()),
        ("010C", "7E8 04 62 0C 0E 04 ".into()),
        ("0902", "BUS INIT: MY CAR OK".into()),
        ("0902", "BUS INIT: MY CAR ERROR".into()),
        ("0902", "SEARCHING MY CAR".into()),
        ("0902", "7F 09 31 31 5A 5A 5A 5A ".into()),
        ("0902", "7F 01 31 ".into()),
        ("0908", "49 08 ".into()),
        ("0908", "49 08 02 00 01 00 ".into()),
        (
            "0908",
            numbered(&[&[0x49, 0x08, 0x08], VIN.as_bytes()].concat()).join("\\r"),
        ),
        ("AT@2", "Café".into()),
        ("0800", "48 6B 10 48 00 00 00 00 00 9A ".into()),
    ] {
        assert_eq!(
            refused_lines(&exchange(command, &[reply])),
            [2],
            "{command}"
        );
    }
    for command in [
        "ATMA",
        "STMA",
        "AT@3 MYCAR",
        "ATMYCAR",
        VIN,
        "my car",
        "2EF190414C494345",
        "2EF19031",
        "0101414C49434531",
        "STPX H:7E0, D:2EF190315A5A5A5A",
        "STPX H:7E0, D:0902, X:MYCAR",
    ] {
        assert_eq!(refused_lines(&exchange(command, &["?".into()])), [1]);
    }
    assert!(matches!(
        deidentify("not a transcript"),
        Err(Refused::Transcript(_))
    ));
}

#[test]
fn a_refusal_does_not_quote_the_transcript() {
    let error = deidentify(&exchange("0902", &[VIN.into()])).unwrap_err();
    let shown = format!("{error} {error:?}");
    assert!(shown.contains("line 2"), "{shown}");
    assert!(!shown.contains(VIN), "{shown}");
}

#[test]
fn keeps_only_known_comments() {
    let kept = "# evoke-obd capture (format 4)
# Vehicle and ignition values were entered by the person running the capture.
# ignition: on (key on, engine off)
# tool: evoke-obd 0.1.0
# --- init ---
# --- identity ---
# --- live data (mode 01) ---
# --- functional queries (all ECUs) ---
# first data 15 ms, complete 47 ms
# complete 5000 ms
# late reply, complete 6000 ms; not used
# back in step with the adapter
# adapter: ELM327 v1.4b / STN2232 v5.12.4
# adapter: ELM327 v1.5 / not STN
";
    let dropped = "# make: Test
# model: Test
# year: 2001
# date: 2001-02-03T04:05:06-08:00
# 2001
# my car
# --- my car ---
# ignition: on (my car)
# tool: evoke-obd my car
# adapter: my car
# adapter: ELM327 v1.4b / my car
# discarded: 7E8 21 5A 5A
";
    let (text, cleaned) = clean(&format!("{kept}{dropped}"));
    assert_eq!(text, kept);
    assert_eq!(cleaned.comments_removed, dropped.lines().count());
}

#[test]
fn command_writes_a_new_file_and_keeps_the_original() {
    let dir = std::env::temp_dir().join(format!("evoke-obd-deid-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("2001_test_car.txt");
    let run = |text: &str, extra: &[&str]| {
        std::fs::write(&input, text).unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_evoke-obd"))
            .arg("deidentify")
            .arg(&input)
            .args(extra)
            .output()
            .unwrap();
        assert_eq!(std::fs::read_to_string(&input).unwrap(), text);
        out
    };
    let count = || std::fs::read_dir(&dir).unwrap().count();

    let good = exchange("0902", &frames("7E8", &vin_payload(VIN), 0));
    for name in ["deidentified.txt", "deidentified-2.txt"] {
        assert!(run(&good, &[]).status.success());
        let text = std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(text, deidentify(&good).unwrap().text);
    }
    assert_eq!(count(), 3);

    // Neither an existing file nor the original is replaced.
    let same = input.to_str().unwrap();
    assert!(!run(&good, &["-o", same]).status.success());

    let out = run(&exchange("0902", &[VIN.into()]), &[]);
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains(VIN));
    assert_eq!(count(), 3, "nothing written after a refusal");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn refuses_different_replies_mixed_together_with_headers_off() {
    let counters = numbered(&[&[0x49, 0x08, 0x08][..], &[0; 17]].concat());
    let vin = numbered(&vin_payload(VIN));
    let lines = [
        &counters[0],
        &counters[1],
        &vin[0],
        &vin[1],
        &vin[2],
        &counters[2],
    ];
    let lines: Vec<String> = lines
        .into_iter()
        .chain([&vin[3], &counters[3]])
        .cloned()
        .collect();
    assert_eq!(refused_lines(&exchange("0902", &lines)), [2]);
}

#[test]
fn cleaning_twice_changes_nothing_with_many_calibration_ids() {
    let text: String = (0..120)
        .map(|i| {
            let id = format!("ZZ-{i:03}-LONG-ID00");
            exchange(
                "0904",
                &frames("7E8", &id_payload(&[&id.as_bytes()[..16]]), 0),
            )
        })
        .collect();
    assert_eq!(clean(&text).1.calibration_ids, 120);
}
