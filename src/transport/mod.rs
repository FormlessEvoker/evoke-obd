//! Byte-level transports to an adapter.

use std::io;

mod replay;
mod serial;

pub use replay::ReplayTransport;
pub use serial::{SerialTransport, list_ports};

/// A byte pipe to an adapter.
///
/// `read` should return `Ok(0)` when nothing arrived within the implementation's
/// poll interval — a timeout is not an error at this layer.
pub trait Transport {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()>;
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    /// Discard unread input (stale bytes from a previous exchange).
    fn clear_input(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// The caller stopped waiting for a reply. Real links ignore this; a replay uses it
    /// to release a late reply at the right moment.
    fn timed_out(&mut self) {}
}

impl<T: Transport + ?Sized> Transport for Box<T> {
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        (**self).write_all(data)
    }
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (**self).read(buf)
    }
    fn clear_input(&mut self) -> io::Result<()> {
        (**self).clear_input()
    }
    fn timed_out(&mut self) {
        (**self).timed_out()
    }
}
