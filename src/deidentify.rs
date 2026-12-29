//! Removing what identifies a car from a transcript (`evoke-obd deidentify`).
//!
//! Works by allowlist: anything not known to be harmless is replaced, blanked or removed,
//! and if part of a reply can't be read, nothing is returned ([`Refused`]).
//!
//! - VINs become [`FAKE_VIN`]. Calibration IDs become `TS1CAL...`, `TS2CAL...`; the same ID
//!   gets the same replacement throughout a transcript.
//! - Other vehicle information (mode 09), manufacturer-specific replies and unfamiliar
//!   adapter text are overwritten with zeros. Support masks, message counts and in-use
//!   performance counters are kept.
//! - Comments are removed unless this tool writes them and they name no vehicle or date.
//!
//! Lengths, framing, spacing and timings are kept, so a cleaned transcript still replays.
//! Only ISO-TP (CAN) replies are understood. Readings are kept, except for the odometer.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;

use crate::capture::{Ignition, NO_ECU, NO_FREEZE_FRAME, SECTIONS};
use crate::support::ODOMETER;
use crate::transcript::{self, escape, unescape};

/// The VIN that replaces every real one.
pub const FAKE_VIN: &str = "TESTCAR0000000001";

/// Calibration IDs in fixtures that were cleaned by hand, before this module existed.
const EARLIER_FAKE_IDS: [&[u8]; 2] = [b"TS1CAL0001ID0000", b"TS2CAL0001ID0001"];

const HEADER: [&str; 2] = [
    "# De-identified by `evoke-obd deidentify`: VIN and calibration IDs replaced, other vehicle",
    "# information zeroed, and comments that could name the vehicle or date removed.",
];

/// Adapter commands that may appear, with the most hex digits that can follow each. Others
/// are refused, since a command can hold data too.
const ADAPTER_COMMANDS: &[(&str, usize)] = &[
    ("ATZ", 0),
    ("ATWS", 0),
    ("ATD", 1),
    ("ATI", 0),
    ("AT@1", 0),
    ("AT@2", 0),
    ("ATRV", 0),
    ("ATIGN", 0),
    ("ATDP", 0),
    ("ATDPN", 0),
    ("ATE", 1),
    ("ATL", 1),
    ("ATS", 1),
    ("ATH", 1),
    ("ATM", 1),
    ("ATR", 1),
    ("ATV", 1),
    ("ATCAF", 1),
    ("ATCFC", 1),
    ("ATAL", 0),
    ("ATNL", 0),
    ("ATAT", 1),
    ("ATST", 2),
    ("ATSW", 2),
    ("ATSP", 2),
    ("ATTP", 2),
    ("ATPC", 0),
    ("ATPPS", 0),
    ("ATLP", 0),
    ("ATBD", 0),
    ("ATCS", 0),
    ("ATAR", 0),
    ("ATCP", 2),
    ("ATCEA", 2),
    ("ATSH", 8),
    ("ATCRA", 8),
    ("ATCF", 8),
    ("ATCM", 8),
    ("ATFCSH", 8),
    ("ATFCSM", 1),
    ("STI", 0),
    ("STDI", 0),
    ("STDIX", 0),
    ("STSN", 0),
    ("STMFR", 0),
    ("STP", 2),
    ("STPR", 0),
    ("STPRS", 0),
    ("STPO", 0),
    ("STPC", 0),
    ("STPTO", 5),
    ("STFAC", 0),
];

/// Commands that print all bus traffic, which this can't check.
const MONITOR_COMMANDS: &[&str] = &["ATMA", "ATMR", "ATMT", "ATMP", "STM"];

/// Everything the adapter says that isn't data, apart from `ERRxx` and `SEARCHING...`.
const MESSAGES: &[&str] = &[
    "OK",
    "?",
    "NO DATA",
    "UNABLE TO CONNECT",
    "CAN ERROR",
    "BUS BUSY",
    "BUS ERROR",
    "BUFFER FULL",
    "DATA ERROR",
    "<DATA ERROR",
    "RX ERROR",
    "<RX ERROR",
    "FB ERROR",
    "STOPPED",
    "LV RESET",
    "LP ALERT",
    "ACT ALERT",
    "BUS INIT: OK",
    "BUS INIT: ...OK",
    "BUS INIT: ERROR",
    "BUS INIT: ...ERROR",
];

/// What `ATDP` can answer, without the `AUTO, ` before it.
const PROTOCOLS: &[&str] = &[
    "AUTO",
    "SAE J1850 PWM",
    "SAE J1850 VPW",
    "ISO 9141-2",
    "ISO 14230-4 (KWP 5BAUD)",
    "ISO 14230-4 (KWP FAST)",
    "ISO 15765-4 (CAN 11/500)",
    "ISO 15765-4 (CAN 29/500)",
    "ISO 15765-4 (CAN 11/250)",
    "ISO 15765-4 (CAN 29/250)",
    "SAE J1939 (CAN 29/250)",
];

/// A cleaned transcript and what was changed in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleaned {
    pub text: String,
    /// VIN replies replaced (the same VIN can appear in several).
    pub vins: usize,
    /// Calibration IDs replaced, counting every appearance.
    pub calibration_ids: usize,
    /// Other replies overwritten with zeros.
    pub blanked: usize,
    pub comments_removed: usize,
}

/// Something that couldn't be checked. Never quotes the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub line: usize,
    pub reason: &'static str,
}

/// The transcript has parts that can't be checked, so no cleaned version exists.
#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error(transparent)]
    Transcript(#[from] transcript::TranscriptError),
    #[error("can't tell whether this is safe to share:{}", list(.0))]
    Unreadable(Vec<Problem>),
}

fn list(problems: &[Problem]) -> String {
    problems.iter().map(|p| format!("\n  {p}")).collect()
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.reason)
    }
}

/// Clean a transcript, or refuse if any part of it can't be checked.
pub fn deidentify(text: &str) -> Result<Cleaned, Refused> {
    transcript::parse(text)?;

    let mut cleaner = Cleaner::default();
    let mut problems = Vec::new();
    let mut comments_removed = 0;
    let mut out: Vec<String> = HEADER.map(String::from).to_vec();
    let lines: Vec<&str> = text.lines().collect();
    let mut command = String::new();
    for (i, &line) in lines.iter().enumerate() {
        let mut problem = |reason| {
            problems.push(Problem {
                line: i + 1,
                reason,
            })
        };
        if HEADER.contains(&line) {
            continue;
        } else if let Some(comment) = line.strip_prefix('#') {
            if is_harmless_comment(comment.trim()) {
                out.push(line.to_string());
            } else {
                comments_removed += 1;
            }
        } else if let Some(cmd) = line.strip_prefix('>') {
            command = cmd.split_whitespace().collect::<String>().to_uppercase();
            if let Err(reason) = check_command(&command) {
                problem(reason);
            }
            out.push(line.to_string());
        } else if line.starts_with(['<', '!']) {
            // A reply cut by a timeout can break anywhere, even inside a VIN, so it is
            // read together with its late part.
            let late = lines[i + 1..]
                .iter()
                .take_while(|l| !l.starts_with('>'))
                .find(|l| l.starts_with('~'));
            let first = body(line);
            let mut reply: Vec<char> = first.chars().collect();
            let split = reply.len();
            reply.extend(late.map(|l| body(l)).unwrap_or_default().chars());
            if let Err(reason) = cleaner.reply(&command, &mut reply) {
                problem(reason);
            }
            out.push(with_body(line, &reply[..split]));
            cleaner.late = reply[split..].to_vec();
        } else if line.starts_with('~') {
            out.push(with_body(line, &cleaner.late));
        } else {
            out.push(line.to_string());
        }
    }

    if !problems.is_empty() {
        return Err(Refused::Unreadable(problems));
    }
    out.push(String::new());
    Ok(Cleaned {
        text: out.join("\n"),
        vins: cleaner.vins,
        calibration_ids: cleaner.calibration_ids,
        blanked: cleaner.blanked,
        comments_removed,
    })
}

/// What a `<`, `!` or `~` line holds, unescaped.
fn body(line: &str) -> String {
    let rest = &line[1..];
    unescape(rest.strip_prefix(' ').unwrap_or(rest))
}

/// `line` with its contents replaced, or exactly as it was if they haven't changed.
fn with_body(line: &str, new: &[char]) -> String {
    let new: String = new.iter().collect();
    if new == body(line) {
        line.to_string()
    } else {
        format!("{} {}", &line[..1], escape(&new))
    }
}

/// Whether a comment is one this tool writes that says nothing about the car or the date.
/// `discarded:` comments aren't, since they hold parts of replies.
fn is_harmless_comment(comment: &str) -> bool {
    let is_timing = |s: &str| match s.split(' ').collect::<Vec<_>>().as_slice() {
        ["complete", total, "ms"] => is_digits(total, 9),
        ["first", "data", first, "ms,", "complete", total, "ms"] => {
            is_digits(first, 9) && is_digits(total, 9)
        }
        _ => false,
    };
    if let Some(title) = comment
        .strip_prefix("--- ")
        .and_then(|c| c.strip_suffix(" ---"))
    {
        // The last one is from captures before format 5.
        return SECTIONS.contains(&title)
            || matches!(title, "init" | "functional queries (all ECUs)");
    }
    if let Some(ignition) = comment.strip_prefix("ignition: ") {
        return Ignition::ALL
            .iter()
            .any(|i| ignition == format!("{i} ({})", i.description()));
    }
    if let Some(late) = comment.strip_prefix("late reply, ") {
        return late.strip_suffix("; not used").is_some_and(is_timing);
    }
    if let Some(version) = comment.strip_prefix("tool: evoke-obd ") {
        return is_version(version);
    }
    if let Some(format) = comment.strip_prefix("evoke-obd capture (format ") {
        return format.strip_suffix(')').is_some_and(is_version);
    }
    if let Some(adapter) = comment.strip_prefix("adapter: ") {
        return adapter
            .split_once(" / ")
            .is_some_and(|(elm, stn)| is_elm_id(elm) && (stn == "not STN" || is_stn_id(stn)));
    }
    matches!(
        comment,
        "Vehicle and ignition values were entered by the person running the capture."
            | "back in step with the adapter"
            | "restoring adapter state after the error"
            | NO_ECU
            | NO_FREEZE_FRAME
    ) || is_timing(comment)
}

fn is_adapter_command(command: &str) -> bool {
    // STPX sends a request to the car, so its replies are the car's.
    (command.starts_with("AT") || command.starts_with("ST")) && !command.starts_with("STPX")
}

/// `ELM327 v1.4b`
fn is_elm_id(text: &str) -> bool {
    text.strip_prefix("ELM327 v").is_some_and(is_version)
}

/// `STN2232 v5.12.4`
fn is_stn_id(text: &str) -> bool {
    text.strip_prefix("STN")
        .and_then(|s| s.split_once(" v"))
        .is_some_and(|(model, version)| is_digits(model, 4) && is_version(version))
}

/// Up to three short numbers and a letter: `5.12.4`, `1.4b`.
fn is_version(text: &str) -> bool {
    let numbers = text.strip_suffix(|c: char| c.is_ascii_lowercase());
    let parts: Vec<&str> = numbers.unwrap_or(text).split('.').collect();
    parts.len() <= 3 && parts.iter().all(|p| is_digits(p, 3))
}

fn is_digits(text: &str, max: usize) -> bool {
    (1..=max).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
}

fn is_hex(text: &str, max: usize) -> bool {
    text.len() <= max && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `line` is what the adapter should answer to `command`. Such replies describe only
/// the adapter model, voltage or protocol.
fn is_expected_adapter_reply(command: &str, line: &str) -> bool {
    match command {
        "ATZ" | "ATWS" | "ATI" => is_elm_id(line),
        "STI" => is_stn_id(line),
        "ATRV" => line
            .strip_suffix('V')
            .and_then(|v| v.split_once('.'))
            .is_some_and(|(whole, tenths)| is_digits(whole, 2) && is_digits(tenths, 2)),
        "ATIGN" => matches!(line, "ON" | "OFF"),
        "ATDP" => PROTOCOLS.contains(&line.strip_prefix("AUTO, ").unwrap_or(line)),
        "ATDPN" => is_hex(line.strip_prefix('A').unwrap_or(line), 1),
        _ => false,
    }
}

fn check_command(command: &str) -> Result<(), &'static str> {
    if MONITOR_COMMANDS.iter().any(|m| command.starts_with(m)) {
        return Err("bus monitoring can show anything the car sends");
    }
    let known = if let Some(options) = command.strip_prefix("STPX") {
        options
            .split(',')
            .all(|option| match option.split_once(':') {
                Some(("H", header)) => is_hex(header, 8),
                Some(("D", data)) => is_known_request(data),
                Some(("R" | "T" | "L", number)) => is_digits(number, 5),
                _ => false,
            })
    } else if is_adapter_command(command) {
        ADAPTER_COMMANDS.iter().any(|(name, max)| {
            command
                .strip_prefix(name)
                .is_some_and(|arg| is_hex(arg, *max))
        })
    } else {
        is_known_request(command)
    };
    if known {
        Ok(())
    } else {
        Err("unfamiliar command, which may hold data")
    }
}

/// Whether `request` is a read whose parameters only say what to read.
fn is_known_request(request: &str) -> bool {
    if !is_hex(request, usize::MAX) || request.len() < 2 {
        return false;
    }
    let (mode, parameters) = request.split_at(2);
    // An odd digit at the end is the number of replies to wait for.
    let count = parameters.len() / 2;
    match mode {
        "03" | "04" | "07" | "0A" => count == 0,
        "01" | "02" | "06" => (1..=6).contains(&count),
        "05" | "22" => count == 2,
        "08" | "09" | "1A" | "21" => count == 1,
        _ => false,
    }
}

/// One data byte and the positions of its two digits in the reply.
#[derive(Debug, Clone, Copy)]
struct Byte {
    value: u8,
    at: [usize; 2],
}

/// One line of a reply.
#[derive(Debug)]
enum Line {
    /// Empty, or one of the adapter's messages.
    Message,
    /// `014`: the length of a multi-frame reply, with headers off.
    Length(usize),
    /// `0: 49 02 ...`: one frame of it.
    Indexed(u8, Vec<Byte>),
    /// `7E8 10 14 ...` or `18 DA F1 10 10 14 ...`: a frame with its CAN ID.
    Headed(String, Vec<Byte>),
    /// `41 0C ...`: a whole reply, with headers off.
    Bare(Vec<Byte>),
    Other,
}

/// Read the line at `start..end` of `reply`.
fn read_line(reply: &[char], mut start: usize, end: usize) -> Line {
    let text = |from: usize| reply[from..end].iter().collect::<String>();
    // The answer can follow on the same line.
    if let Some(rest) = text(start).strip_prefix("SEARCHING") {
        start += "SEARCHING".len() + rest.chars().take_while(|&c| c == '.').count();
    }
    let line = text(start);
    let line = line.trim();
    let is_error_code = line.strip_prefix("ERR").is_some_and(|n| is_digits(n, 2));
    if line.is_empty() || MESSAGES.contains(&line) || is_error_code {
        return Line::Message;
    }

    let mut index = None;
    if line.as_bytes().get(1) == Some(&b':') {
        index = line.chars().next().and_then(|c| c.to_digit(16));
        if index.is_none() {
            return Line::Other;
        }
        start = (start..end).find(|&i| reply[i] == ':').unwrap_or(end) + 1;
    }
    let digits: Vec<usize> = (start..end)
        .filter(|&i| !reply[i].is_whitespace())
        .collect();
    if !digits.iter().all(|&i| reply[i].is_ascii_hexdigit()) {
        return Line::Other;
    }
    // With spaces, every byte is on its own, after a header of three digits if any.
    // Anything else, such as the length digit ATD1 adds, isn't understood.
    let line = text(start);
    let widths: Vec<usize> = line.split_whitespace().map(str::len).collect();
    let spaced = widths.len() > 1;
    let odd = digits.len() % 2 == 1;
    if spaced && (widths[1..].iter().any(|&w| w != 2) || widths[0] != if odd { 3 } else { 2 }) {
        return Line::Other;
    }

    let bytes = |digits: &[usize]| -> Vec<Byte> {
        digits
            .as_chunks::<2>()
            .0
            .iter()
            .map(|d| {
                let nibble = |i: usize| reply[i].to_digit(16).unwrap_or(0) as u8;
                Byte {
                    value: nibble(d[0]) << 4 | nibble(d[1]),
                    at: [d[0], d[1]],
                }
            })
            .collect()
    };
    let header = |n: usize| digits[..n].iter().map(|&i| reply[i]).collect::<String>();
    match (index, digits.len()) {
        (Some(_), _) if odd => Line::Other,
        (Some(i), _) => Line::Indexed(i as u8, bytes(&digits)),
        (None, 3) => Line::Length(usize::from_str_radix(&header(3), 16).expect("three hex digits")),
        (None, n) if odd && n > 3 => Line::Headed(header(3), bytes(&digits[3..])),
        (None, n) if !odd && n > 8 && header(4).eq_ignore_ascii_case("18DA") => {
            Line::Headed(header(8), bytes(&digits[8..]))
        }
        (None, n) if !odd && n > 0 => Line::Bare(bytes(&digits)),
        _ => Line::Other,
    }
}

/// A multi-frame reply being put back together.
#[derive(Debug)]
struct Partial {
    length: usize,
    data: Vec<Byte>,
    /// Index of the next frame, modulo 16.
    next: u8,
}

/// A complete reply from one ECU, and the unused bytes after it in its last frame.
#[derive(Debug)]
struct Message {
    data: Vec<Byte>,
    padding: Vec<Byte>,
}

impl Partial {
    fn add(&mut self, bytes: Vec<Byte>) {
        self.data.extend(bytes);
        self.next = (self.next + 1) % 16;
    }

    /// The mode and the item it answers with.
    fn kind(&self) -> Vec<u8> {
        self.data.iter().take(2).map(|b| b.value).collect()
    }

    fn is_complete(&self) -> bool {
        self.data.len() >= self.length
    }

    fn finish(mut self) -> Message {
        let padding = self.data.split_off(self.length);
        Message {
            data: self.data,
            padding,
        }
    }
}

/// Put the replies in `lines` back together.
fn reassemble(lines: Vec<Line>) -> Result<Vec<Message>, &'static str> {
    const UNREADABLE: &str = "part of the reply can't be read";
    const INCOMPLETE: &str = "a reply of several parts is incomplete or out of order";

    let mut done = Vec::new();
    let mut by_header: BTreeMap<String, Partial> = BTreeMap::new();
    // With headers off, frames don't say which ECU sent them. They are taken in order, which
    // may mix up two ECUs. That is only safe if both answers are of the same kind, so that
    // every byte is treated the same either way.
    let mut unnamed: Vec<Partial> = Vec::new();
    let mut lengths = VecDeque::new();
    for line in lines {
        match line {
            Line::Message => {}
            Line::Other => return Err(UNREADABLE),
            Line::Bare(data) => done.push(Message {
                data,
                padding: Vec::new(),
            }),
            Line::Length(n) => lengths.push_back(n),
            Line::Indexed(0, data) if !lengths.is_empty() => {
                let length = lengths.pop_front().unwrap_or(0);
                unnamed.push(Partial {
                    length,
                    data,
                    next: 1,
                });
            }
            Line::Indexed(index, data) => {
                let mut waiting = unnamed
                    .iter_mut()
                    .filter(|p| !p.is_complete() && p.next == index);
                let partial = waiting.next().ok_or(INCOMPLETE)?;
                if waiting.any(|p| p.kind() != partial.kind()) {
                    return Err("different replies are mixed together, with headers off");
                }
                partial.add(data);
            }
            Line::Headed(header, frame) => {
                let first = frame.first().ok_or(UNREADABLE)?.value;
                let low = usize::from(first & 0x0F);
                match first >> 4 {
                    0 if low > 0 && frame.len() > low => {
                        let mut data = frame[1..].to_vec();
                        let padding = data.split_off(low);
                        done.push(Message { data, padding });
                    }
                    1 if frame.len() > 2 => {
                        let partial = Partial {
                            length: low << 8 | usize::from(frame[1].value),
                            data: frame[2..].to_vec(),
                            next: 1,
                        };
                        if by_header.insert(header, partial).is_some() {
                            return Err(INCOMPLETE);
                        }
                    }
                    2 => {
                        let partial = by_header
                            .get_mut(&header)
                            .filter(|p| usize::from(p.next) == low)
                            .ok_or(INCOMPLETE)?;
                        partial.add(frame[1..].to_vec());
                        if partial.is_complete() {
                            done.extend(by_header.remove(&header).map(Partial::finish));
                        }
                    }
                    _ => return Err(UNREADABLE),
                }
            }
        }
    }
    if !by_header.is_empty() || !lengths.is_empty() || unnamed.iter().any(|p| !p.is_complete()) {
        return Err(INCOMPLETE);
    }
    done.extend(unnamed.into_iter().map(Partial::finish));
    Ok(done)
}

#[derive(Default)]
struct Cleaner {
    /// The number given to each real calibration ID.
    ids: HashMap<Vec<u8>, usize>,
    /// The cleaned second part of a reply split by a timeout.
    late: Vec<char>,
    vins: usize,
    calibration_ids: usize,
    blanked: usize,
}

impl Cleaner {
    /// Clean one reply in place, keeping its length.
    fn reply(&mut self, command: &str, reply: &mut [char]) -> Result<(), &'static str> {
        let mut spans = Vec::new();
        let mut start = 0;
        for i in 0..=reply.len() {
            if i == reply.len() || matches!(reply[i], '\r' | '\n') {
                if reply[start..i].iter().any(|c| !c.is_whitespace()) {
                    spans.push((start, i));
                }
                start = i + 1;
            }
        }
        // The adapter repeats the command until ATE0.
        let is_echo = |&(start, end): &(usize, usize)| {
            let line = reply[start..end].iter().filter(|c| !c.is_whitespace());
            line.map(char::to_ascii_uppercase).eq(command.chars())
        };
        if spans.first().is_some_and(is_echo) {
            spans.remove(0);
        }

        if !is_adapter_command(command) {
            let lines = spans.iter().map(|&(s, e)| read_line(reply, s, e));
            for message in reassemble(lines.collect())? {
                self.message(command, reply, &message)?;
            }
            return Ok(());
        }

        let mut changed = false;
        for &(start, end) in &spans {
            let line: String = reply[start..end].iter().collect();
            if matches!(read_line(reply, start, end), Line::Message)
                || is_expected_adapter_reply(command, line.trim())
            {
                continue;
            }
            // A zero takes fewer bytes than such a letter, so the length would change.
            if line.chars().any(|c| c.is_alphanumeric() && !c.is_ascii()) {
                return Err("adapter reply has unexpected characters");
            }
            for c in &mut reply[start..end] {
                if c.is_alphanumeric() && *c != '0' {
                    *c = '0';
                    changed = true;
                }
            }
        }
        self.blanked += usize::from(changed);
        Ok(())
    }

    /// Clean what one ECU answered.
    fn message(
        &mut self,
        command: &str,
        reply: &mut [char],
        message: &Message,
    ) -> Result<(), &'static str> {
        let Message { data, padding } = message;
        let values: Vec<u8> = data.iter().map(|b| b.value).collect();
        let sent = match command.split_once("D:") {
            // Only that option: digits of a later one aren't part of the request.
            Some((_, rest)) if command.starts_with("STPX") => {
                rest.split_once(',').map_or(rest, |(data, _)| data)
            }
            _ => command,
        };
        let request: Vec<u8> = (0..sent.len() / 2)
            .filter_map(|i| u8::from_str_radix(sent.get(2 * i..2 * i + 2)?, 16).ok())
            .collect();

        // On older, non-CAN cars a line can start with a header such as `48 6B 10`, which must
        // not pass for a reply to mode 08. Mode 09 is recognized whatever was asked.
        let sid = *values.first().ok_or("empty reply")?;
        let answers_request = request
            .first()
            .is_some_and(|mode| sid == mode.wrapping_add(0x40));
        if !answers_request && !matches!(sid, 0x49 | 0x7F) {
            return Err("reply doesn't match the request");
        }
        if values.starts_with(&[0x48, 0x6B]) {
            return Err("replies from non-CAN cars can't be read");
        }

        let mut new = values.clone();
        match values.as_slice() {
            // Support masks: a multiple of 0x20, then four bytes, possibly repeated.
            [0x49, masks @ ..]
                if !masks.is_empty()
                    && masks.len() % 5 == 0
                    && masks.chunks(5).all(|m| m[0] % 0x20 == 0) => {}
            // How many messages the next item takes.
            [0x49, 0x01 | 0x03 | 0x05 | 0x07 | 0x09, _] => {}
            // In-use performance counters: how many, then two bytes each.
            [0x49, 0x08 | 0x0B, count, counters @ ..]
                if counters.len() == 2 * usize::from(*count) => {}
            [0x49, 0x08 | 0x0B, ..] => {
                return Err("performance counters aren't laid out as expected");
            }
            [0x49, 0x02, rest @ ..] => {
                if rest.len() != 18 || rest[0] != 1 {
                    return Err("VIN reply isn't laid out as expected");
                }
                new[3..].copy_from_slice(FAKE_VIN.as_bytes());
                self.vins += usize::from(new != values);
            }
            [0x49, 0x04, rest @ ..] => {
                if rest.is_empty() || rest.len() - 1 != 16 * usize::from(rest[0]) {
                    return Err("calibration ID reply isn't laid out as expected");
                }
                for id in new[3..].chunks_mut(16) {
                    self.calibration_id(id);
                }
            }
            // An odometer reading is close to unique. If it was asked for together with other
            // signals, there is no telling where it is, so they are all zeroed.
            [0x41 | 0x42, rest @ ..]
                if rest.first() != Some(&ODOMETER) && !request[1..].contains(&ODOMETER) => {}
            [0x43..=0x47 | 0x4A, ..] => {}
            // The ECU's error reply: the mode asked for and a reason.
            [0x7F, mode, _] if request.first() == Some(mode) => {}
            [0x7F, ..] => return Err("error reply isn't laid out as expected"),
            _ => {
                // Keep the mode, what repeats the request, and zero the rest.
                let kept = values[1..]
                    .iter()
                    .zip(request.iter().skip(1))
                    .take_while(|(a, b)| a == b)
                    .count();
                new[1 + kept..].fill(0);
                self.blanked += usize::from(new != values);
            }
        }

        for (byte, value) in data.iter().zip(new) {
            byte.write(reply, value);
        }
        // Unused bytes can be left over from the ECU's previous reply.
        for byte in padding {
            byte.write(reply, 0);
        }
        Ok(())
    }

    /// Replace one ID, keeping the zeros after it.
    fn calibration_id(&mut self, id: &mut [u8]) {
        let used = id.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        let id = &mut id[..used];
        // The number may be cut short, along with the rest.
        let number = id.strip_prefix(b"TS").unwrap_or_default();
        let number = number.iter().take_while(|b| b.is_ascii_digit());
        let number = String::from_utf8_lossy(&number.copied().collect::<Vec<_>>()).parse();
        let is_fake = EARLIER_FAKE_IDS.iter().any(|&f| f == id)
            || fake_calibration_id(number.unwrap_or(1))[..used] == *id;
        if is_fake {
            return;
        }
        let next = self.ids.len() + 1;
        let n = *self.ids.entry(id.to_vec()).or_insert(next);
        id.copy_from_slice(&fake_calibration_id(n)[..used]);
        self.calibration_ids += 1;
    }
}

impl Byte {
    fn write(self, reply: &mut [char], value: u8) {
        if value != self.value {
            let digits = format!("{value:02X}");
            for (at, c) in self.at.into_iter().zip(digits.chars()) {
                reply[at] = c;
            }
        }
    }
}

fn fake_calibration_id(n: usize) -> [u8; 16] {
    let mut id = [b'0'; 16];
    for (slot, b) in id.iter_mut().zip(format!("TS{n}CAL").bytes()) {
        *slot = b;
    }
    id
}
