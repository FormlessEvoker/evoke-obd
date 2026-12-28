//! Plain-text transcripts of adapter exchanges: record real sessions, replay them in tests.
//!
//! One exchange per `>` / `<` line pair. The response is everything the adapter sent
//! before its `>` prompt, with `\r`, `\n` and `\\` escaped so it fits on one line and
//! round-trips byte-for-byte. A command that got no prompt before the timeout has a `!`
//! line instead, holding whatever partial response arrived (often nothing). If the rest
//! turned up later, before anything else was sent, a `~` line after it holds the rest.
//!
//! ```text
//! # comments and blank lines are ignored
//! > ATI
//! < ELM327 v1.4b\r\r
//! > 0904
//! !
//! > 010C
//! ! 7E8 04
//! ~  41 0C 09 EC \r\r
//! ```

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub command: String,
    /// Everything before the `>` prompt or, if `timed_out`, everything that arrived.
    pub response: String,
    /// No `>` prompt arrived before the timeout.
    pub timed_out: bool,
    /// Only if `timed_out`: what arrived after the timeout, up to the `>` prompt.
    pub late: Option<String>,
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
        } else if let Some(resp) = line.strip_prefix('<').or_else(|| line.strip_prefix('!')) {
            let command = pending
                .take()
                .ok_or_else(|| err(n, "response without a command"))?;
            let resp = resp.strip_prefix(' ').unwrap_or(resp);
            out.push(Exchange {
                command,
                response: unescape(resp),
                timed_out: line.starts_with('!'),
                late: None,
            });
        } else if let Some(rest) = line.strip_prefix('~') {
            let last = out
                .last_mut()
                .filter(|ex: &&mut Exchange| pending.is_none() && ex.timed_out && ex.late.is_none())
                .ok_or_else(|| err(n, "late reply without a timeout"))?;
            last.late = Some(unescape(rest.strip_prefix(' ').unwrap_or(rest)));
        } else {
            return Err(err(
                n,
                "expected a line starting with '>', '<', '!', '~' or '#'",
            ));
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

/// Appends exchanges to a transcript as they happen.
pub struct Recorder {
    out: Box<dyn Write + Send>,
}

impl Recorder {
    /// Records to any writer. For files, use [`Recorder::append`] or
    /// [`Recorder::create_new`].
    pub fn new(out: impl Write + Send + 'static) -> Self {
        Self { out: Box::new(out) }
    }

    /// Opens `path` for appending (never truncates an existing recording).
    pub fn append(path: &Path) -> io::Result<Self> {
        let out = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self::new(out))
    }

    /// Creates `path`, failing if it already exists (never overwrites a recording).
    pub fn create_new(path: &Path) -> io::Result<Self> {
        let out = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Self::new(out))
    }

    /// Writes `text` as `#` comment lines (one per line of `text`); the parser skips them.
    pub fn comment(&mut self, text: &str) -> io::Result<()> {
        for line in text.lines() {
            if line.is_empty() {
                writeln!(self.out, "#")?;
            } else {
                writeln!(self.out, "# {line}")?;
            }
        }
        self.out.flush()
    }

    pub fn record(&mut self, ex: &Exchange) -> io::Result<()> {
        let marker = if ex.timed_out { '!' } else { '<' };
        writeln!(self.out, "> {}", ex.command)?;
        writeln!(self.out, "{marker} {}", escape(&ex.response))?;
        if let Some(late) = &ex.late {
            writeln!(self.out, "~ {}", escape(late))?;
        }
        self.out.flush()
    }

    /// Completes the last recorded exchange, a timeout, with what arrived afterwards.
    pub fn record_late(&mut self, rest: &str) -> io::Result<()> {
        writeln!(self.out, "~ {}", escape(rest))?;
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
    fn comments_round_trip_as_ignored_lines() {
        let dir = std::env::temp_dir().join(format!("evoke-obd-rec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.txt");
        let _ = std::fs::remove_file(&path);
        {
            let mut rec = Recorder::create_new(&path).unwrap();
            rec.comment("make: Test\n\nyear: 2001").unwrap();
            rec.record(&Exchange {
                command: "ATI".into(),
                response: "ELM327 v1.4b\r\r".into(),
                timed_out: false,
                late: None,
            })
            .unwrap();
        }
        assert!(Recorder::create_new(&path).is_err(), "must not overwrite");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# make: Test\n#\n# year: 2001\n"));
        assert_eq!(parse(&text).unwrap().len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_timeouts() {
        let ex = parse("> 0904\n!\n> 010C\n! 41 0C\\r\n").unwrap();
        assert_eq!(ex.len(), 2);
        assert!(ex.iter().all(|e| e.timed_out));
        assert_eq!(ex[0].response, "");
        assert_eq!(ex[1].response, "41 0C\r");
    }

    #[test]
    fn parses_late_replies() {
        let ex = parse("> 010C\n! 41\n# comment\n~  0C\\r\n> ATI\n< x\n").unwrap();
        assert_eq!(ex.len(), 2);
        assert_eq!(ex[0].response, "41");
        assert_eq!(ex[0].late.as_deref(), Some(" 0C\r"));
        assert_eq!(ex[1].late, None);
    }

    #[test]
    fn rejects_orphans() {
        assert!(parse("~ x\n").is_err());
        assert!(parse("> ATI\n< x\n~ y\n").is_err());
        assert!(parse("> ATI\n!\n~ x\n~ y\n").is_err());
        assert!(parse("> ATI\n!\n> ATI\n~ y\n").is_err());
        assert!(parse("< OK\n").is_err());
        assert!(parse("!\n").is_err());
        assert!(parse("> ATI\n> ATRV\n").is_err());
        assert!(parse("> ATI\n").is_err());
    }
}
