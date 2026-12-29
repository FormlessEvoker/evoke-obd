//! A simulated car, shared by the tests.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::Path;

use evoke_obd::transcript;
use evoke_obd::transport::Transport;

/// A car and adapter that answer in any order with what real ones did, and `NO DATA` to
/// requests that weren't recorded.
#[allow(dead_code)] // not every test file uses everything
pub struct Car {
    pub replies: HashMap<String, String>,
    /// Commands that get no answer, each the given number of times.
    pub silent: HashMap<&'static str, usize>,
    /// The link drops for a moment as this is sent, after the adapter received it.
    pub drops_on: Option<&'static str>,
    pub sent: Vec<String>,
    line: Vec<u8>,
    output: VecDeque<u8>,
    busy: bool,
    /// A command whose reply arrives in parts: at once, after the timeout, and when
    /// interrupted. The one with the `>` completes it.
    pub delayed: Option<(&'static str, [&'static str; 3])>,
    after_timeout: &'static str,
    when_interrupted: &'static str,
    pub only_engine: bool,
    /// Answer combined requests that weren't recorded, using the recorded single replies.
    pub combines: bool,
    /// The engine ECU stops answering after this request.
    pub asleep_after: Option<&'static str>,
    asleep: bool,
    /// The adapter restarts unnoticed after this command: echo on, headers and filter off.
    pub restarts_after: Option<&'static str>,
    restarted: bool,
}

#[allow(dead_code)]
impl Car {
    pub fn new(fixtures: &[&str]) -> Self {
        let mut replies = HashMap::new();
        // The tests of other crates in this workspace use this file too.
        let mut dirs = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors();
        let dir = dirs.find_map(|d| Some(d.join("tests/fixtures")).filter(|d| d.is_dir()));
        let dir = dir.expect("find the fixtures");
        for name in fixtures {
            for ex in transcript::load(&dir.join(format!("{name}.txt"))).expect("load fixture") {
                // The first one, sent to all ECUs.
                replies.entry(ex.command).or_insert(ex.response);
            }
        }
        Self {
            replies,
            silent: HashMap::new(),
            drops_on: None,
            sent: Vec::new(),
            line: Vec::new(),
            output: VecDeque::new(),
            busy: false,
            delayed: None,
            after_timeout: "",
            when_interrupted: ">",
            only_engine: false,
            combines: false,
            asleep_after: None,
            asleep: false,
            restarts_after: None,
            restarted: false,
        }
    }

    pub fn four_cylinders() -> Self {
        Self::new(&["capture_engine_running", "combined_requests"])
    }

    pub fn six_cylinders() -> Self {
        Self::new(&["capture_second_vehicle_running"])
    }

    /// The engine ECU's reply to a request for several live signals.
    fn combined(&self, command: &str) -> Option<String> {
        let pids = command.strip_prefix("01").filter(|p| p.len() > 2)?;
        if !self.combines {
            return None;
        }
        let mut payload = vec!["41".to_string()];
        for i in (0..pids.len()).step_by(2) {
            let reply = self.replies.get(&format!("01{}", &pids[i..i + 2]))?;
            let lines = reply.split('\r').filter(|l| l.starts_with("7E8"));
            let lines: Vec<Vec<&str>> = lines.map(|l| l.split_whitespace().collect()).collect();
            // After the header: a length, or `10`, a length and numbered further frames.
            let long = lines[0][1] == "10";
            let at = if long { 2 } else { 1 };
            let length = usize::from_str_radix(lines[0][at], 16).unwrap();
            let further = lines[1..].iter().flat_map(|l| &l[2..]);
            let bytes = lines[0][at + 1..].iter().chain(further).take(length);
            payload.extend(bytes.skip(1).map(|b| b.to_string()));
        }
        let length = payload.len();
        if length <= 7 {
            return Some(format!("7E8 {length:02X} {} \r\r", payload.join(" ")));
        }
        let mut reply = format!("7E8 10 {length:02X} {} \r", payload[..6].join(" "));
        for (i, chunk) in payload[6..].chunks(7).enumerate() {
            let mut chunk = chunk.to_vec();
            chunk.resize(7, "00".into());
            reply += &format!("7E8 {:02X} {} \r", 0x20 + (i + 1) % 16, chunk.join(" "));
        }
        Some(reply + "\r")
    }

    fn answer(&mut self, command: &str) {
        match command {
            "ATCRA 7E8" => self.only_engine = true,
            "ATAR" => self.only_engine = false,
            _ => {}
        }
        if let Some(times) = self.silent.get_mut(command).filter(|n| **n > 0) {
            *times -= 1;
            self.busy = true;
            return;
        }
        if let Some((_, parts)) = self.delayed.take_if(|(c, _)| *c == command) {
            let [at_once, after_timeout, when_interrupted] = parts;
            self.output.extend(at_once.bytes());
            self.after_timeout = after_timeout;
            self.when_interrupted = when_interrupted;
            self.busy = true;
            return;
        }
        let recorded = self.replies.get(command).cloned();
        let reply = recorded.or_else(|| self.combined(command));
        let mut reply = reply.unwrap_or_else(|| "NO DATA\r\r".into());
        if self.only_engine {
            let lines = reply.split('\r').filter(|l| !l.starts_with("7E9"));
            reply = lines.collect::<Vec<_>>().join("\r");
            if reply.trim().is_empty() {
                reply = "NO DATA\r\r".into();
            }
        }
        if self.asleep && !command.starts_with("AT") {
            reply = "NO DATA\r\r".into();
        }
        self.asleep |= self.asleep_after == Some(command);
        if self.restarted {
            reply = format!("{command}\r{}", reply.replace("7E8 ", ""));
        }
        self.output.extend(reply.bytes());
        self.output.push_back(b'>');
    }
}

impl Transport for Car {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        for &b in data {
            if std::mem::take(&mut self.busy) {
                let text = std::mem::replace(&mut self.when_interrupted, ">");
                self.output.extend(text.bytes());
            } else if b != b'\r' {
                self.line.push(b);
            } else {
                let command = String::from_utf8(std::mem::take(&mut self.line)).unwrap();
                let command = command.trim().to_string();
                self.sent.push(command.clone());
                self.answer(&command);
                if self.restarts_after == Some(command.as_str()) {
                    self.restarted = true;
                    self.only_engine = false;
                }
                if self.drops_on.take_if(|c| *c == command).is_some() {
                    self.output.clear();
                    return Err(io::Error::other("link dropped"));
                }
            }
        }
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.output.len());
        for (slot, b) in buf.iter_mut().zip(self.output.drain(..n)) {
            *slot = b;
        }
        Ok(n)
    }
    fn clear_input(&mut self) -> io::Result<()> {
        self.output.clear();
        Ok(())
    }
    fn timed_out(&mut self) {
        let text = std::mem::take(&mut self.after_timeout);
        self.output.extend(text.bytes());
        self.busy &= !text.contains('>');
    }
}
