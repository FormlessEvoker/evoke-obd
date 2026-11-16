//! Plain-text transcripts of adapter exchanges: record real sessions, replay them in tests.
//!
//! One exchange per `>` / `<` line pair. The response is everything the adapter sent
//! before its `>` prompt, with `\r`, `\n` and `\\` escaped so it fits on one line and
//! round-trips byte-for-byte.
//!
//! ```text
//! # comments and blank lines are ignored
//! > ATI
//! < ELM327 v1.4b\r\r
//! ```

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub command: String,
    pub response: String,
}

#[derive(Debug, thiserror::Error)]
pub enum TranscriptError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("line {line}: {msg}")]
    Parse { line: usize, msg: String },
}

pub fn load(path: &Path) -> Result<Vec<Exchange>, TranscriptError> {
    parse(&std::fs::read_to_string(path)?)
}

pub fn parse(text: &str) -> Result<Vec<Exchange>, TranscriptError> {
    let mut out = Vec::new();
    let mut pending: Option<String> = None;
    let err = |line, msg: &str| TranscriptError::Parse {
        line,
        msg: msg.into(),
    };

    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(cmd) = line.strip_prefix('>') {
            if pending.is_some() {
                return Err(err(n, "command without a response"));
            }
            pending = Some(cmd.trim().to_string());
        } else if let Some(resp) = line.strip_prefix('<') {
            let command = pending
                .take()
                .ok_or_else(|| err(n, "response without a command"))?;
            let resp = resp.strip_prefix(' ').unwrap_or(resp);
            out.push(Exchange {
                command,
                response: unescape(resp),
            });
        } else {
            return Err(err(n, "expected a line starting with '>', '<' or '#'"));
        }
    }
    if pending.is_some() {
        return Err(err(
            text.lines().count(),
            "trailing command without a response",
        ));
    }
    Ok(out)
}

/// Appends exchanges to a transcript file as they happen.
pub struct Recorder {
    out: File,
}

impl Recorder {
    /// Opens `path` for appending (never truncates an existing recording).
    pub fn append(path: &Path) -> io::Result<Self> {
        let out = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self { out })
    }

    pub fn record(&mut self, ex: &Exchange) -> io::Result<()> {
        writeln!(self.out, "> {}", ex.command)?;
        writeln!(self.out, "< {}", escape(&ex.response))?;
        self.out.flush()
    }
}

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_round_trips() {
        let raw = "ATZ\r\r\rELM327 v1.4b\r\n\\x\r\r";
        assert_eq!(unescape(&escape(raw)), raw);
    }

    #[test]
    fn parses_pairs_and_skips_comments() {
        let t = "# hi\n\n> ATI\n< ELM327 v1.4b\\r\\r\n> ATRV\n<\n";
        let ex = parse(t).unwrap();
        assert_eq!(ex.len(), 2);
        assert_eq!(ex[0].response, "ELM327 v1.4b\r\r");
        assert_eq!(ex[1].response, "");
    }

    #[test]
    fn rejects_orphans() {
        assert!(parse("< OK\n").is_err());
        assert!(parse("> ATI\n> ATRV\n").is_err());
        assert!(parse("> ATI\n").is_err());
    }
}
