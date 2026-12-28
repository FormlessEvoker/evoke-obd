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
//! Only ISO-TP (CAN) replies are understood. Readings such as distances are kept.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;

use crate::adapter::Response;
use crate::capture::{Ignition, PLAN};
use crate::transcript::{self, escape, unescape};

/// The VIN that replaces every real one.
pub const FAKE_VIN: &str = "TESTCAR0000000001";

/// Calibration IDs in fixtures that were cleaned by hand, before this module existed.
const EARLIER_FAKE_IDS: [&[u8]; 2] = [b"TS1CAL0001ID0000", b"TS2CAL0001ID0001"];

const HEADER: [&str; 2] = [
    "# De-identified by `evoke-obd deidentify`: VIN and calibration IDs replaced, other vehicle",
    "# information zeroed, and comments that could name the vehicle or date removed.",
];

/// Adapter commands whose replies describe only the adapter model, voltage or protocol.
const HARMLESS_ADAPTER_REPLIES: &[&str] = &[
    "ATZ", "ATWS", "ATD", "ATI", "AT@1", "ATRV", "ATIGN", "ATDP", "ATDPN", "STI", "STDI",
];

/// Commands that print all bus traffic, which this can't check.
const MONITOR_COMMANDS: &[&str] = &["ATMA", "ATMR", "ATMT", "ATMP", "STM"];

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
    let is_number = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let is_timing = |s: &str| match s.split(' ').collect::<Vec<_>>().as_slice() {
        ["complete", total, "ms"] => is_number(total),
        ["first", "data", first, "ms,", "complete", total, "ms"] => {
            is_number(first) && is_number(total)
        }
        _ => false,
    };
    if let Some(title) = comment
        .strip_prefix("--- ")
        .and_then(|c| c.strip_suffix(" ---"))
    {
        return title == "init" || PLAN.iter().any(|s| s.title == title);
    }
    if let Some(ignition) = comment.strip_prefix("ignition: ") {
        return Ignition::ALL
            .iter()
            .any(|i| ignition == format!("{i} ({})", i.description()));
    }
    if let Some(late) = comment.strip_prefix("late reply, ") {
        return late.strip_suffix("; not used").is_some_and(is_timing);
    }
    // Versions only: no room for a name.
    let is_version = |s: &str| s.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if let Some(version) = comment.strip_prefix("tool: evoke-obd ") {
        return is_version(version);
    }
    if let Some(format) = comment.strip_prefix("evoke-obd capture (format ") {
        return format.strip_suffix(')').is_some_and(is_version);
    }
    if let Some(adapter) = comment.strip_prefix("adapter: ELM327 v") {
        let (elm, stn) = adapter.split_once(" / ").unwrap_or((adapter, "not STN"));
        let is_model = |s: &str| {
            s.len() <= 8
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || b".vabc".contains(&b))
        };
        return is_model(elm)
            && (stn == "not STN"
                || stn
                    .strip_prefix("STN")
                    .is_some_and(|s| s.split(' ').all(is_model)));
    }
    matches!(
        comment,
        "Vehicle and ignition values were entered by the person running the capture."
            | "back in step with the adapter"
            | "restoring adapter state after the error"
    ) || is_timing(comment)
}

fn is_adapter_command(command: &str) -> bool {
    // STPX sends a request to the car, so its replies are the car's.
    (command.starts_with("AT") || command.starts_with("ST")) && !command.starts_with("STPX")
}

fn check_command(command: &str) -> Result<(), &'static str> {
    if MONITOR_COMMANDS.iter().any(|m| command.starts_with(m)) {
        return Err("bus monitoring can show anything the car sends");
    }
    // AT@3 stores text in the adapter; other long commands may hold data too.
    let readable = if command.starts_with("STPX") {
        !has_plain_vin(command)
    } else if is_adapter_command(command) {
        !command.starts_with("AT@3") && command.len() <= 20
    } else {
        // At most 8 data bytes, and an optional digit for the expected reply count.
        command.len() <= 17 && command.bytes().all(|b| b.is_ascii_hexdigit())
    };
    if readable && !has_plain_vin_text(command) {
        Ok(())
    } else {
        Err("unfamiliar command, which may hold data")
    }
}

fn has_plain_vin(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| {
        w.len() == 17
            && w != FAKE_VIN
            && w.bytes().any(|b| b.is_ascii_digit())
            && w.bytes()
                .all(|b| b.is_ascii_alphanumeric() && !b"IOQioq".contains(&b))
    })
}

/// Like [`has_plain_vin`], but a plain request of hex digits isn't a VIN.
fn has_plain_vin_text(text: &str) -> bool {
    has_plain_vin(text) && !text.bytes().all(|b| b.is_ascii_hexdigit())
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
    const SEARCHING: &str = "SEARCHING...";
    let text = |from: usize| reply[from..end].iter().collect::<String>();
    // The answer can follow on the same line.
    if text(start).starts_with(SEARCHING) {
        start += SEARCHING.len();
    }
    let line = text(start);
    let line = line.trim();
    let is_message = !matches!(Response::parse("", line), Response::Text(l) if !l.is_empty());
    // Data can share a line with a message (`7E8 ... <DATA ERROR`). A message on its own has
    // no more digits than `ERR94`.
    let is_message = is_message && line.find('<').unwrap_or(0) == 0;
    if is_message && line.bytes().filter(u8::is_ascii_digit).count() <= 2 {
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
    // With headers off, frames don't say which ECU sent them. Taking them in order may mix
    // up two ECUs, but their bytes are all accounted for either way.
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
                let partial = unnamed
                    .iter_mut()
                    .find(|p| !p.is_complete() && p.next == index)
                    .ok_or(INCOMPLETE)?;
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

        let lines = spans.iter().map(|&(s, e)| read_line(reply, s, e));
        if !is_adapter_command(command) {
            for message in reassemble(lines.collect())? {
                self.message(command, reply, &message)?;
            }
            return Ok(());
        }

        let lines: Vec<Line> = lines.collect();
        let is_harmless = HARMLESS_ADAPTER_REPLIES.contains(&command);
        let mut changed = false;
        for (line, &(start, end)) in lines.iter().zip(&spans) {
            match line {
                Line::Message => {}
                _ if !is_harmless => {
                    for c in &mut reply[start..end] {
                        if c.is_alphanumeric() && *c != '0' {
                            *c = '0';
                            changed = true;
                        }
                    }
                }
                Line::Headed(..) | Line::Indexed(..) => {
                    return Err("vehicle data in reply to an adapter command");
                }
                // `ATDPN` answers `A6`.
                Line::Bare(bytes) if bytes.len() > 1 => {
                    return Err("vehicle data in reply to an adapter command");
                }
                _ if has_plain_vin(&reply[start..end].iter().collect::<String>()) => {
                    return Err("looks like a VIN");
                }
                _ => {}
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
            Some((_, data)) if command.starts_with("STPX") => data,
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

        let mut new = values.clone();
        let mut identifying = true;
        match values.as_slice() {
            // Support masks: a multiple of 0x20, then four bytes, possibly repeated.
            [0x49, masks @ ..]
                if !masks.is_empty()
                    && masks.len() % 5 == 0
                    && masks.chunks(5).all(|m| m[0] % 0x20 == 0) =>
            {
                identifying = false;
            }
            // How many messages the next item takes, and in-use performance counters.
            [0x49, 0x01 | 0x03 | 0x05 | 0x07 | 0x09, _] | [0x49, 0x08 | 0x0B, ..] => {
                identifying = false;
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
            [0x41..=0x47 | 0x4A | 0x7F, ..] => identifying = false,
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
        if identifying || padding.windows(2).any(|p| p[0].value != p[1].value) {
            for byte in padding {
                byte.write(reply, 0);
            }
        }
        Ok(())
    }

    /// Replace one ID, keeping the zeros after it.
    fn calibration_id(&mut self, id: &mut [u8]) {
        let used = id.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        let id = &mut id[..used];
        let is_fake = EARLIER_FAKE_IDS.iter().any(|&f| f == id)
            || (1..100).any(|n| fake_calibration_id(n)[..used] == *id);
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
