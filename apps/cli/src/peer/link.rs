//! A `peer-link` connection over a blocking `TcpStream`: frames in and out
//! of the sans-I/O [`Connection`].

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use peer_link::connection::LocalPeer;
use peer_link::frame::{frame, FrameDecoder};
use peer_link::{Connection, Entropy, Event, Message, Mode, PeerRecord};

pub type BoxedEntropy = Box<dyn Entropy + Send>;

pub struct Link {
    stream: TcpStream,
    decoder: FrameDecoder,
    conn: Connection,
    inbox: VecDeque<Event>,
    entropy: BoxedEntropy,
    started: Instant,
    closed: Option<String>,
}

impl Link {
    /// Connects to the first address that answers.
    pub fn connect(addresses: &[SocketAddr], local: LocalPeer, mode: Mode, entropy: BoxedEntropy) -> Result<Link, String> {
        let mut last = "no address to connect to".to_owned();
        for address in addresses {
            match TcpStream::connect_timeout(address, Duration::from_secs(3)) {
                Ok(stream) => return Link::start(stream, local, mode, entropy),
                Err(e) => last = format!("{address}: {e}"),
            }
        }
        Err(last)
    }

    /// Wraps an accepted or connected stream; an initiator's `Hello` goes
    /// out now.
    pub fn start(stream: TcpStream, local: LocalPeer, mode: Mode, mut entropy: BoxedEntropy) -> Result<Link, String> {
        stream.set_nodelay(true).ok();
        let (conn, out) = Connection::new(local, mode, entropy.as_mut());
        let mut link = Link { stream, decoder: FrameDecoder::new(), conn, inbox: VecDeque::new(), entropy, started: Instant::now(), closed: None };
        link.write_records(out.records)?;
        Ok(link)
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn write_records(&mut self, records: Vec<Vec<u8>>) -> Result<(), String> {
        for record in records {
            self.stream.write_all(&frame(&record)).map_err(|e| format!("send: {e}"))?;
        }
        Ok(())
    }

    /// Reads once (up to `timeout`) and feeds what arrived.
    fn pump(&mut self, timeout: Duration) -> Result<(), String> {
        if let Some(reason) = &self.closed {
            return Err(reason.clone());
        }
        self.stream.set_read_timeout(Some(timeout.max(Duration::from_millis(1)))).map_err(|e| e.to_string())?;
        let mut buf = [0u8; 4096];
        let n = match self.stream.read(&mut buf) {
            Ok(0) => return self.fail("the peer closed the connection".into()),
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => return Ok(()),
            Err(e) => return self.fail(format!("receive: {e}")),
        };
        let records = match self.decoder.push(&buf[..n]) {
            Ok(records) => records,
            Err(e) => return self.fail(e.to_string()),
        };
        for record in records {
            let now = self.now_ms();
            let out = self.conn.receive(&record, now, self.entropy.as_mut());
            let written = self.write_records(out.records);
            self.inbox.extend(out.events);
            if let Some(error) = out.close {
                return self.fail(error.to_string());
            }
            written?;
        }
        Ok(())
    }

    fn fail(&mut self, reason: String) -> Result<(), String> {
        self.closed = Some(reason.clone());
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        Err(reason)
    }

    /// Runs the handshake; returns the authenticated peer and whether this
    /// was a pairing.
    pub fn establish(&mut self, timeout: Duration) -> Result<(PeerRecord, bool), String> {
        let deadline = Instant::now() + timeout;
        loop {
            while let Some(event) = self.inbox.pop_front() {
                if let Event::Established { peer, paired } = event {
                    return Ok((peer, paired));
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let _ = self.fail("handshake timed out".into());
                return Err("handshake timed out".into());
            }
            self.pump(left.min(Duration::from_millis(200)))?;
        }
    }

    pub fn send(&mut self, message: &Message) -> Result<(), String> {
        if let Some(reason) = &self.closed {
            return Err(reason.clone());
        }
        let record = self.conn.send(message).map_err(|e| e.to_string())?;
        self.write_records(vec![record])
    }

    /// The next message, `None` after `timeout`; `Err` once the link is
    /// gone.
    pub fn recv(&mut self, timeout: Duration) -> Result<Option<Message>, String> {
        if let Some(Event::Message(m)) = self.next_message() {
            return Ok(Some(m));
        }
        self.pump(timeout)?;
        Ok(match self.next_message() {
            Some(Event::Message(m)) => Some(m),
            _ => None,
        })
    }

    fn next_message(&mut self) -> Option<Event> {
        while let Some(event) = self.inbox.pop_front() {
            if matches!(event, Event::Message(_)) {
                return Some(event);
            }
        }
        None
    }
}
