//! Byte pipes a [`Link`](super::Link) runs over: TCP in production, an
//! in-memory pair in tests (the fake transport).

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

/// A reliable, ordered byte stream.
pub trait Transport: Send {
    /// Reads what has arrived, waiting up to `timeout`. `Ok(None)`: nothing
    /// yet; `Ok(Some(0))`: the other end closed.
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<usize>>;
    fn send(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Closes both directions; the other end reads end-of-stream.
    fn close(&mut self);
    /// Closes after a last record (an `Abort`) went out, so the other end
    /// reads that record before the end of the stream: a plain close with
    /// bytes of the peer's still unread turns into a reset on some systems
    /// (Windows), and the reset can discard the record on the other side.
    fn close_after_last_record(&mut self) {
        self.close();
    }
}

/// How long a closing end keeps reading the peer's bytes after its last
/// record (see [`Transport::close_after_last_record`]).
const LINGER: Duration = Duration::from_millis(500);

impl Transport for TcpStream {
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<usize>> {
        self.set_read_timeout(Some(timeout.max(Duration::from_millis(1))))?;
        match self.read(buf) {
            Ok(n) => Ok(Some(n)),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.write_all(bytes)
    }

    fn close(&mut self) {
        let _ = self.shutdown(Shutdown::Both);
    }

    fn close_after_last_record(&mut self) {
        // Send our end of the stream after the record, then read (and drop)
        // what the peer still sends until it closes too, or a short while
        // passes: nothing unread is left to turn the close into a reset.
        if self.shutdown(Shutdown::Write).is_ok() {
            let deadline = std::time::Instant::now() + LINGER;
            let mut buf = [0u8; 1024];
            while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
                match Transport::recv(self, &mut buf, left) {
                    Ok(Some(n)) if n > 0 => continue,
                    Ok(None) => continue,
                    _ => break,
                }
            }
        }
        let _ = self.shutdown(Shutdown::Both);
    }
}

/// One end of an in-memory byte pipe ([`memory_pair`]).
pub struct MemoryTransport {
    tx: Option<Sender<Vec<u8>>>,
    rx: Receiver<Vec<u8>>,
    pending: Vec<u8>,
    closed: bool,
}

/// Two connected ends: what one sends, the other receives, in order.
pub fn memory_pair() -> (MemoryTransport, MemoryTransport) {
    let (a_tx, b_rx) = channel();
    let (b_tx, a_rx) = channel();
    let end = |tx, rx| MemoryTransport { tx: Some(tx), rx, pending: Vec::new(), closed: false };
    (end(a_tx, a_rx), end(b_tx, b_rx))
}

impl Transport for MemoryTransport {
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<usize>> {
        if self.closed {
            return Ok(Some(0));
        }
        if self.pending.is_empty() {
            match self.rx.recv_timeout(timeout) {
                Ok(bytes) => self.pending = bytes,
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => return Ok(Some(0)),
            }
        }
        let n = self.pending.len().min(buf.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(Some(n))
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        let tx = self.tx.as_ref().ok_or_else(|| io::Error::from(ErrorKind::BrokenPipe))?;
        tx.send(bytes.to_vec()).map_err(|_| io::Error::from(ErrorKind::BrokenPipe))
    }

    fn close(&mut self) {
        self.tx = None;
        // Drop the receiving side too, so the other end's sends fail.
        self.rx = channel().1;
        self.pending.clear();
        self.closed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_pair_carries_bytes_in_order_and_reports_close() {
        let (mut a, mut b) = memory_pair();
        a.send(b"hello ").unwrap();
        a.send(b"world").unwrap();
        let mut buf = [0u8; 4];
        let mut got = Vec::new();
        while got.len() < 11 {
            let n = b.recv(&mut buf, Duration::from_millis(100)).unwrap().unwrap();
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, b"hello world");
        assert_eq!(b.recv(&mut buf, Duration::from_millis(1)).unwrap(), None);
        a.close();
        assert_eq!(b.recv(&mut buf, Duration::from_millis(100)).unwrap(), Some(0));
        assert!(b.send(b"x").is_err());
        assert!(a.send(b"x").is_err());
    }
}
