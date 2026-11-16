use std::io::{self, Read, Write};
use std::time::Duration;

use serialport::SerialPort;

use super::Transport;

/// How long a single `read` blocks before reporting "nothing yet".
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// A USB/serial adapter (e.g. OBDLink EX). The OS differences are handled by `serialport`.
///
/// macOS: use `/dev/cu.*`, not `/dev/tty.*` (the latter blocks waiting for carrier detect).
/// Linux: the user typically needs to be in the `dialout` (or `uucp`) group.
pub struct SerialTransport {
    port: Box<dyn SerialPort>,
}

impl SerialTransport {
    pub fn open(path: &str, baud: u32) -> serialport::Result<Self> {
        let port = serialport::new(path, baud).timeout(POLL_INTERVAL).open()?;
        Ok(Self { port })
    }
}

impl Transport for SerialTransport {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.port.write_all(data)?;
        self.port.flush()
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.port.read(buf) {
            Ok(n) => Ok(n),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => Ok(0),
            Err(e) => Err(e),
        }
    }

    fn clear_input(&mut self) -> io::Result<()> {
        self.port
            .clear(serialport::ClearBuffer::Input)
            .map_err(io::Error::from)
    }
}

pub fn list_ports() -> serialport::Result<Vec<serialport::SerialPortInfo>> {
    serialport::available_ports()
}
