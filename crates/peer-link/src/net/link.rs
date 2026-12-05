//! A `peer-link` connection over one [`Transport`]: frames in and out of
//! the sans-I/O [`Connection`].

use std::collections::VecDeque;
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use super::transport::Transport;
use super::BoxedEntropy;
use crate::connection::LocalPeer;
use crate::frame::{frame, FrameDecoder};
use crate::{Connection, Error, Event, Message, Mode, PeerRecord};

pub struct Link {
    transport: Box<dyn Transport>,
    decoder: FrameDecoder,
    conn: Connection,
    inbox: VecDeque<Event>,
    entropy: BoxedEntropy,
    started: Instant,
    closed: Option<String>,
    /// The error the connection closed with, when it was a handshake or
    /// protocol error (a transport failure has none; see `closed`).
    error: Option<Error>,
}

impl Link {
    /// Connects over TCP to the first address that answers.
    pub fn connect(addresses: &[SocketAddr], local: LocalPeer, mode: Mode, entropy: BoxedEntropy) -> Result<Link, String> {
        let mut last = "no address to connect to".to_owned();
        for address in addresses {
            match TcpStream::connect_timeout(address, Duration::from_secs(3)) {
                Ok(stream) => {
                    stream.set_nodelay(true).ok();
                    return Link::start(Box::new(stream), local, mode, entropy);
                }
                Err(e) => last = format!("{address}: {e}"),
            }
        }
        Err(last)
    }

    /// Wraps an accepted or connected transport; an initiator's `Hello`
    /// goes out now.
    pub fn start(transport: Box<dyn Transport>, local: LocalPeer, mode: Mode, mut entropy: BoxedEntropy) -> Result<Link, String> {
        let (conn, out) = Connection::new(local, mode, entropy.as_mut());
        let mut link = Link { transport, decoder: FrameDecoder::new(), conn, inbox: VecDeque::new(), entropy, started: Instant::now(), closed: None, error: None };
        link.write_records(out.records)?;
        Ok(link)
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn write_records(&mut self, records: Vec<Vec<u8>>) -> Result<(), String> {
        for record in records {
            if let Err(e) = self.transport.send(&frame(&record)) {
                let reason = format!("send: {e}");
                self.mark_closed(reason.clone());
                return Err(reason);
            }
        }
        Ok(())
    }

    /// Reads once (up to `timeout`) and feeds what arrived.
    fn pump(&mut self, timeout: Duration) -> Result<(), String> {
        if let Some(reason) = &self.closed {
            return Err(reason.clone());
        }
        let mut buf = [0u8; 4096];
        let n = match self.transport.recv(&mut buf, timeout) {
            Ok(None) => return Ok(()),
            Ok(Some(0)) => return self.fail("the peer closed the connection".into()),
            Ok(Some(n)) => n,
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
                return self.fail_with(error);
            }
            written?;
        }
        Ok(())
    }

    /// The connection ended with this error (a refusal, a failed pairing):
    /// keeps the structured form for the caller, besides the text.
    fn fail_with(&mut self, error: Error) -> Result<(), String> {
        if self.error.is_none() {
            self.error = Some(error.clone());
        }
        // The connection may have just written its `Abort`: let it arrive.
        let reason = error.to_string();
        if self.closed.is_none() {
            self.closed = Some(reason.clone());
            self.transport.close_after_last_record();
        }
        Err(reason)
    }

    fn mark_closed(&mut self, reason: String) {
        if self.closed.is_none() {
            self.closed = Some(reason);
        }
        self.transport.close();
    }

    fn fail(&mut self, reason: String) -> Result<(), String> {
        self.mark_closed(reason.clone());
        Err(reason)
    }

    /// Closes the transport; later calls fail.
    pub fn close(&mut self) {
        self.mark_closed("closed here".into());
    }

    /// Why the connection ended, when the peer or the protocol ended it:
    /// the peer's `Abort` reason, a failed pairing confirmation, a version
    /// mismatch. `None` while open and after a transport failure or a close
    /// here (those are text only; see the `Err` of [`Link::establish`]).
    pub fn close_error(&self) -> Option<&Error> {
        self.error.as_ref()
    }

    /// See [`Connection::took_pairing_code`].
    pub fn took_pairing_code(&self) -> bool {
        self.conn.took_pairing_code()
    }

    /// The negotiated protocol version (0 before `Hello`).
    pub fn version(&self) -> u8 {
        self.conn.version()
    }

    /// The id the peer sent in its `Hello`, once it did ([`Connection::peer_id`]).
    pub fn peer_id(&self) -> Option<crate::PeerId> {
        self.conn.peer_id()
    }

    /// The authenticated peer, once the handshake finished.
    pub fn peer(&self) -> Option<&PeerRecord> {
        self.conn.peer()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.is_some()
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
        if let Some(m) = self.try_recv() {
            return Ok(Some(m));
        }
        self.pump(timeout)?;
        Ok(self.try_recv())
    }

    /// A message already received and decoded, without reading.
    pub fn try_recv(&mut self) -> Option<Message> {
        while let Some(event) = self.inbox.pop_front() {
            if let Event::Message(m) = event {
                return Some(m);
            }
        }
        None
    }
}
