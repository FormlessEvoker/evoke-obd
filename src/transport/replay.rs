use std::collections::VecDeque;
use std::io;

use super::Transport;
use crate::transcript::Exchange;

/// Plays back a recorded transcript as if it were a live adapter.
///
/// Each command written must match the next recorded command (case-insensitive),
/// otherwise the write fails — so tests catch any change in what we send.
///
/// A timed-out exchange plays back its partial response with no `>` prompt, so the
/// caller times out again. Its late reply, if one was recorded, follows once the caller
/// has given up ([`Transport::timed_out`]). Otherwise the next byte written interrupts it
/// and is answered with a prompt, as on an ELM327.
pub struct ReplayTransport {
    exchanges: VecDeque<Exchange>,
    pending_cmd: Vec<u8>,
    output: VecDeque<u8>,
    late: Option<String>,
    /// The last command timed out for good and hasn't been interrupted.
    stalled: bool,
}

impl ReplayTransport {
    pub fn new(exchanges: Vec<Exchange>) -> Self {
        Self {
            exchanges: exchanges.into(),
            pending_cmd: Vec::new(),
            output: VecDeque::new(),
            late: None,
            stalled: false,
        }
    }

    /// Recorded exchanges not yet consumed.
    pub fn remaining(&self) -> usize {
        self.exchanges.len()
    }
}

impl Transport for ReplayTransport {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        for &b in data {
            if std::mem::take(&mut self.stalled) {
                self.output.push_back(b'>');
                continue;
            }
            if b != b'\r' {
                self.pending_cmd.push(b);
                continue;
            }
            let cmd = String::from_utf8_lossy(&self.pending_cmd)
                .trim()
                .to_string();
            self.pending_cmd.clear();
            let next = self.exchanges.pop_front().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("replay exhausted; unexpected command {cmd:?}"),
                )
            })?;
            if !next.command.eq_ignore_ascii_case(&cmd) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("replay expected {:?}, got {cmd:?}", next.command),
                ));
            }
            self.output.extend(next.response.as_bytes());
            self.stalled = next.timed_out && next.late.is_none();
            self.late = next.late;
            if !next.timed_out {
                self.output.push_back(b'>');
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
        if let Some(late) = self.late.take() {
            self.output.extend(late.as_bytes());
            self.output.push_back(b'>');
        }
    }
}
