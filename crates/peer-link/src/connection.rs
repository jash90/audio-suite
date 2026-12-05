//! One `peer-link` connection, sans I/O: handshake (pairing or session)
//! and then sealed messages (`docs/m8-spec.md`, sections 4 and 5).
//!
//! The caller moves records between this state machine and the socket:
//! records out of [`Output::records`] are framed with [`crate::frame::frame`],
//! records read with [`crate::frame::FrameDecoder`] go into
//! [`Connection::receive`]. When [`Output::close`] is set the caller sends
//! the remaining records (an `Abort`, if any) and closes the socket.

use crate::entropy::Entropy;
use crate::message::{Message, PlainMessage, Purpose, Reason, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};
use crate::pairing::{OneTimeCode, PairRole, PairSecrets, PairStart, PairingWindow};
use crate::session::{SessionCipher, Side, RECORD_PLAIN, RECORD_SEALED};
use crate::store::{PairingKey, PeerRecord};
use crate::{Error, PeerId};

/// This computer as the peer sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPeer {
    pub id: PeerId,
    pub name: String,
    /// Supported version range; defaults to this build's.
    pub min_version: u8,
    pub max_version: u8,
}

impl LocalPeer {
    pub fn new(id: PeerId, name: impl Into<String>) -> Self {
        Self { id, name: name.into(), min_version: MIN_PROTOCOL_VERSION, max_version: PROTOCOL_VERSION }
    }
}

/// What the connection should do.
pub enum Mode {
    /// Connect and pair with the code the user typed.
    PairInitiator { code: OneTimeCode },
    /// Connect to a paired peer.
    SessionInitiator { expected: PeerRecord },
    /// Accept a connection: sessions from `known` peers, pairing only while
    /// `window` is open.
    Responder { window: Option<PairingWindow>, known: Vec<PeerRecord> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The peer is authenticated. `paired` is true after a pairing run;
    /// the caller then stores `peer`.
    Established { peer: PeerRecord, paired: bool },
    Message(Message),
}

#[derive(Debug, Default)]
pub struct Output {
    /// Records to frame and send, in order.
    pub records: Vec<Vec<u8>>,
    pub events: Vec<Event>,
    /// Set when the connection is over; send `records`, then close.
    pub close: Option<Error>,
}

enum State {
    AwaitHello,
    AwaitPairMessage(PairStart),
    AwaitConfirm(PairSecrets),
    AwaitPeerInfo { key: PairingKey, paired: bool },
    Open(PeerRecord),
    Closed,
}

pub struct Connection {
    side: Side,
    local: LocalPeer,
    mode: Mode,
    state: State,
    nonce: [u8; 32],
    hello_i: Vec<u8>,
    hello_r: Vec<u8>,
    version: u8,
    peer_id: Option<PeerId>,
    cipher: Option<SessionCipher>,
    /// This responder used up the pairing window's code.
    took_code: bool,
}

fn plain(message: &PlainMessage) -> Vec<u8> {
    let mut r = vec![RECORD_PLAIN];
    r.extend(message.encode());
    r
}

/// The agreed version, if the ranges overlap.
fn negotiate(local: &LocalPeer, min: u8, max: u8) -> Option<u8> {
    let version = local.max_version.min(max);
    (version >= local.min_version.max(min) && min <= max).then_some(version)
}

/// The message set is fixed per version (`docs/m8-spec.md`, section 4.5):
/// a message from a newer version than the session's is a protocol error,
/// in both directions. An old peer that got one would not know the code.
fn check_version(session: u8, message: &Message) -> Result<(), Error> {
    if message.since_version() > session {
        return Err(Error::Protocol("the message needs a newer protocol version than this session's"));
    }
    Ok(())
}

impl Connection {
    /// Creates the connection; an initiator's `Hello` is in the output.
    pub fn new(local: LocalPeer, mode: Mode, entropy: &mut dyn Entropy) -> (Self, Output) {
        let side = match mode {
            Mode::Responder { .. } => Side::Responder,
            _ => Side::Initiator,
        };
        let mut nonce = [0u8; 32];
        entropy.fill(&mut nonce);
        let mut conn = Connection {
            side,
            local,
            mode,
            state: State::AwaitHello,
            nonce,
            hello_i: Vec::new(),
            hello_r: Vec::new(),
            version: 0,
            peer_id: None,
            cipher: None,
            took_code: false,
        };
        let mut out = Output::default();
        if side == Side::Initiator {
            let purpose = match conn.mode {
                Mode::PairInitiator { .. } => Purpose::Pair,
                _ => Purpose::Session,
            };
            let hello = conn.hello(purpose);
            conn.hello_i = hello.encode();
            out.records.push(plain(&hello));
        }
        (conn, out)
    }

    fn hello(&self, purpose: Purpose) -> PlainMessage {
        PlainMessage::Hello {
            min_version: self.local.min_version,
            max_version: self.local.max_version,
            purpose,
            peer_id: self.local.id,
            nonce: self.nonce,
        }
    }

    /// The authenticated peer, once established.
    pub fn peer(&self) -> Option<&PeerRecord> {
        match &self.state {
            State::Open(peer) => Some(peer),
            _ => None,
        }
    }

    pub fn is_closed(&self) -> bool {
        matches!(self.state, State::Closed)
    }

    /// A responder that used up the pairing window's code on this
    /// connection (whatever the pairing's outcome). Another connection
    /// that finds the window spent does not count.
    pub fn took_pairing_code(&self) -> bool {
        self.took_code
    }

    /// The negotiated protocol version (0 before `Hello`).
    pub fn version(&self) -> u8 {
        self.version
    }

    /// The id the peer sent in its `Hello` (also when the handshake then
    /// failed, as with a responder that does not know this peer).
    pub fn peer_id(&self) -> Option<PeerId> {
        self.peer_id
    }

    /// Seals a message for an established session.
    pub fn send(&mut self, message: &Message) -> Result<Vec<u8>, Error> {
        let version = self.version;
        match (&self.state, self.cipher.as_mut()) {
            (State::Open(_), Some(cipher)) => {
                check_version(version, message)?;
                cipher.seal(&message.encode())
            }
            (State::Closed, _) => Err(Error::Closed),
            _ => Err(Error::Protocol("session not established")),
        }
    }

    /// Feeds one received record. `now_ms` is a monotonic clock (pairing
    /// window expiry); `entropy` feeds the SPAKE2 scalar.
    pub fn receive(&mut self, record: &[u8], now_ms: u64, entropy: &mut dyn Entropy) -> Output {
        let mut out = Output::default();
        if self.is_closed() {
            out.close = Some(Error::Closed);
            return out;
        }
        if let Err(error) = self.dispatch(record, now_ms, entropy, &mut out) {
            let reply = match &error {
                Error::BadCode => Some(Reason::BadCode),
                Error::Refused(reason) => Some(*reason),
                Error::Malformed(_) | Error::Protocol(_) if self.cipher.is_none() => Some(Reason::ProtocolError),
                _ => None,
            };
            if let Some(reason) = reply {
                out.records.push(plain(&PlainMessage::Abort { reason }));
            }
            self.state = State::Closed;
            self.cipher = None;
            out.close = Some(error);
        }
        out
    }

    fn dispatch(&mut self, record: &[u8], now_ms: u64, entropy: &mut dyn Entropy, out: &mut Output) -> Result<(), Error> {
        match record.first() {
            Some(&RECORD_PLAIN) => {
                let message = PlainMessage::decode(&record[1..])?;
                if let PlainMessage::Abort { reason } = message {
                    return Err(Error::Aborted(reason));
                }
                if self.cipher.is_some() {
                    return Err(Error::Protocol("plain record after keys exist"));
                }
                self.on_plain(message, &record[1..], now_ms, entropy, out)
            }
            Some(&RECORD_SEALED) => {
                let cipher = self.cipher.as_mut().ok_or(Error::Protocol("sealed record before keys exist"))?;
                let bytes = cipher.open(record)?;
                let message = Message::decode(&bytes)?;
                check_version(self.version, &message)?;
                self.on_sealed(message, out)
            }
            _ => Err(Error::Malformed("unknown record type")),
        }
    }

    fn start_session(&mut self, key: PairingKey, paired: bool, out: &mut Output) -> Result<(), Error> {
        let mut cipher = SessionCipher::derive(&key, self.side, self.version, &self.hello_i, &self.hello_r);
        out.records.push(cipher.seal(&Message::PeerInfo { name: self.local.name.clone() }.encode())?);
        self.cipher = Some(cipher);
        self.state = State::AwaitPeerInfo { key, paired };
        Ok(())
    }

    fn on_plain(&mut self, message: PlainMessage, raw: &[u8], now_ms: u64, entropy: &mut dyn Entropy, out: &mut Output) -> Result<(), Error> {
        let state = std::mem::replace(&mut self.state, State::Closed);
        match (state, message) {
            (State::AwaitHello, PlainMessage::Hello { min_version, max_version, purpose, peer_id, .. }) => {
                if peer_id == self.local.id {
                    return Err(Error::Protocol("peer uses our own id"));
                }
                self.version = negotiate(&self.local, min_version, max_version).ok_or(Error::Refused(Reason::VersionMismatch))?;
                self.peer_id = Some(peer_id);
                match self.side {
                    Side::Responder => self.responder_hello(purpose, peer_id, raw, now_ms, entropy, out),
                    Side::Initiator => self.initiator_hello(purpose, peer_id, raw, entropy, out),
                }
            }
            (State::AwaitPairMessage(start), PlainMessage::PairMessage { spake }) => {
                let own = start.message();
                let secrets = start.finish(&spake, &self.hello_i, &self.hello_r)?;
                if self.side == Side::Initiator {
                    out.records.push(plain(&PlainMessage::PairMessage { spake: own }));
                    out.records.push(plain(&PlainMessage::PairConfirm { mac: secrets.own_confirmation() }));
                }
                self.state = State::AwaitConfirm(secrets);
                Ok(())
            }
            (State::AwaitConfirm(secrets), PlainMessage::PairConfirm { mac }) => {
                secrets.check_peer_confirmation(&mac)?;
                if self.side == Side::Responder {
                    out.records.push(plain(&PlainMessage::PairConfirm { mac: secrets.own_confirmation() }));
                }
                self.start_session(secrets.pairing_key(), true, out)
            }
            _ => Err(Error::Protocol("unexpected handshake message")),
        }
    }

    fn responder_hello(&mut self, purpose: Purpose, peer_id: PeerId, raw: &[u8], now_ms: u64, entropy: &mut dyn Entropy, out: &mut Output) -> Result<(), Error> {
        self.hello_i = raw.to_vec();
        let Mode::Responder { window, known } = &mut self.mode else {
            unreachable!("responder side has responder mode");
        };
        match purpose {
            Purpose::Pair => {
                // The first pairing attempt uses the code up, whatever happens next.
                let code = window.as_ref().ok_or(Error::Refused(Reason::NotPairing))?.take_attempt(now_ms).map_err(Error::Refused)?;
                self.took_code = true;
                let start = PairStart::new(PairRole::Responder, &code, peer_id, self.local.id, entropy);
                let hello = self.hello(Purpose::Pair);
                self.hello_r = hello.encode();
                out.records.push(plain(&hello));
                out.records.push(plain(&PlainMessage::PairMessage { spake: start.message() }));
                self.state = State::AwaitPairMessage(start);
                Ok(())
            }
            Purpose::Session => {
                // Who we are goes out before anything can be refused: a
                // phone that is told "not paired" can then tell its own Mac
                // (which forgot it) from another host at its old address.
                // The id is public anyway (the Bonjour record carries it).
                let key = known.iter().find(|p| p.id == peer_id).map(|p| p.key.clone());
                let hello = self.hello(Purpose::Session);
                self.hello_r = hello.encode();
                out.records.push(plain(&hello));
                self.start_session(key.ok_or(Error::Refused(Reason::NotPaired))?, false, out)
            }
        }
    }

    fn initiator_hello(&mut self, purpose: Purpose, peer_id: PeerId, raw: &[u8], entropy: &mut dyn Entropy, out: &mut Output) -> Result<(), Error> {
        self.hello_r = raw.to_vec();
        match (&self.mode, purpose) {
            (Mode::PairInitiator { code }, Purpose::Pair) => {
                let start = PairStart::new(PairRole::Initiator, code, self.local.id, peer_id, entropy);
                self.state = State::AwaitPairMessage(start);
                Ok(())
            }
            (Mode::SessionInitiator { expected }, Purpose::Session) => {
                if expected.id != peer_id {
                    return Err(Error::UnexpectedPeer);
                }
                let key = expected.key.clone();
                self.start_session(key, false, out)
            }
            _ => Err(Error::Protocol("responder answered with another purpose")),
        }
    }

    fn on_sealed(&mut self, message: Message, out: &mut Output) -> Result<(), Error> {
        let state = std::mem::replace(&mut self.state, State::Closed);
        match (state, message) {
            (State::AwaitPeerInfo { key, paired }, Message::PeerInfo { name }) => {
                let peer = PeerRecord { id: self.peer_id.expect("set at Hello"), name, key };
                out.events.push(Event::Established { peer: peer.clone(), paired });
                self.state = State::Open(peer);
                Ok(())
            }
            (State::Open(peer), Message::PeerInfo { .. }) => {
                self.state = State::Open(peer);
                Err(Error::Protocol("PeerInfo twice"))
            }
            (State::Open(peer), message) => {
                out.events.push(Event::Message(message));
                self.state = State::Open(peer);
                Ok(())
            }
            _ => Err(Error::Protocol("first sealed message must be PeerInfo")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::TestEntropy;
    use crate::message::PHONE_HANDOFF_VERSION;
    use crate::pairing::CODE_LIFETIME_MS;

    const A: PeerId = PeerId([0xa0; 16]);
    const B: PeerId = PeerId([0xb0; 16]);

    struct Ends {
        i: Connection,
        r: Connection,
        e: TestEntropy,
        i_events: Vec<Event>,
        r_events: Vec<Event>,
        i_close: Option<Error>,
        r_close: Option<Error>,
        /// Every record sent, by direction (`true` = initiator to responder).
        wire: Vec<(bool, Vec<u8>)>,
    }

    impl Ends {
        fn new(i_mode: Mode, r_mode: Mode, seed: u64) -> (Self, Vec<Vec<u8>>) {
            let mut e = TestEntropy::new(seed);
            let (i, out) = Connection::new(LocalPeer::new(A, "Laptop"), i_mode, &mut e);
            let (r, _) = Connection::new(LocalPeer::new(B, "Desk"), r_mode, &mut e);
            let ends = Ends { i, r, e, i_events: vec![], r_events: vec![], i_close: None, r_close: None, wire: vec![] };
            (ends, out.records)
        }

        /// Delivers records until both sides are quiet; `tamper` may edit
        /// or drop each record in flight.
        fn pump(&mut self, first: Vec<Vec<u8>>, now: u64, mut tamper: impl FnMut(bool, Vec<u8>) -> Option<Vec<u8>>) {
            let mut queue: Vec<(bool, Vec<u8>)> = first.into_iter().map(|r| (true, r)).collect();
            while !queue.is_empty() {
                let (to_r, rec) = queue.remove(0);
                self.wire.push((to_r, rec.clone()));
                let Some(rec) = tamper(to_r, rec) else { continue };
                let (conn, events, close) = if to_r {
                    (&mut self.r, &mut self.r_events, &mut self.r_close)
                } else {
                    (&mut self.i, &mut self.i_events, &mut self.i_close)
                };
                if close.is_some() {
                    continue;
                }
                let out = conn.receive(&rec, now, &mut self.e);
                events.extend(out.events);
                if out.close.is_some() {
                    *close = out.close;
                }
                queue.extend(out.records.into_iter().map(|r| (!to_r, r)));
            }
        }
    }

    fn code(s: &str) -> OneTimeCode {
        OneTimeCode::parse(s).unwrap()
    }

    fn pair_modes(typed: &str, shown: &str) -> (Mode, Mode) {
        (Mode::PairInitiator { code: code(typed) }, Mode::Responder { window: Some(PairingWindow::open(code(shown), 0)), known: vec![] })
    }

    fn established(events: &[Event]) -> Option<(PeerRecord, bool)> {
        events.iter().find_map(|e| match e {
            Event::Established { peer, paired } => Some((peer.clone(), *paired)),
            _ => None,
        })
    }

    fn paired_records() -> (PeerRecord, PeerRecord) {
        let (im, rm) = pair_modes("246810", "246810");
        let (mut ends, first) = Ends::new(im, rm, 1);
        ends.pump(first, 10, |_, r| Some(r));
        let (on_i, _) = established(&ends.i_events).unwrap();
        let (on_r, _) = established(&ends.r_events).unwrap();
        (on_i, on_r) // on_i describes B, on_r describes A
    }

    #[test]
    fn pairing_with_the_right_code_establishes_both_sides() {
        let (im, rm) = pair_modes("123456", "123456");
        let (mut ends, first) = Ends::new(im, rm, 1);
        ends.pump(first, 10, |_, r| Some(r));
        let (b_seen_by_a, paired_a) = established(&ends.i_events).unwrap();
        let (a_seen_by_b, paired_b) = established(&ends.r_events).unwrap();
        assert!(paired_a && paired_b);
        assert_eq!((b_seen_by_a.id, b_seen_by_a.name.as_str()), (B, "Desk"));
        assert_eq!((a_seen_by_b.id, a_seen_by_b.name.as_str()), (A, "Laptop"));
        assert_eq!(b_seen_by_a.key, a_seen_by_b.key);
        assert!(ends.i_close.is_none() && ends.r_close.is_none());
        assert_eq!(ends.i.version(), PROTOCOL_VERSION);
        // Messages flow after pairing.
        let rec = ends.i.send(&Message::Ping { token: 5 }).unwrap();
        let out = ends.r.receive(&rec, 11, &mut ends.e);
        assert_eq!(out.events, vec![Event::Message(Message::Ping { token: 5 })]);
    }

    #[test]
    fn a_version_1_session_carries_no_version_2_messages() {
        let (b_rec, a_rec) = paired_records();
        // The initiator is an old build: it speaks version 1 only.
        let mut e = TestEntropy::new(19);
        let mut old = LocalPeer::new(A, "Old");
        old.max_version = 1;
        let (i, first) = Connection::new(old, Mode::SessionInitiator { expected: b_rec }, &mut e);
        let (r, _) = Connection::new(LocalPeer::new(B, "Desk"), Mode::Responder { window: None, known: vec![a_rec] }, &mut e);
        let mut ends = Ends { i, r, e, i_events: vec![], r_events: vec![], i_close: None, r_close: None, wire: vec![] };
        ends.pump(first.records, 0, |_, rec| Some(rec));
        assert!(established(&ends.i_events).is_some() && established(&ends.r_events).is_some());
        assert_eq!((ends.i.version(), ends.r.version()), (1, 1));
        // The new build refuses to send one into the old session ...
        assert!(matches!(ends.r.send(&Message::DeviceList), Err(Error::Protocol(_))));
        // ... and treats one from the peer as a protocol error.
        let device = crate::device::DeviceId([1; 16]);
        let smuggled = ends.r.cipher.as_mut().unwrap().seal(&Message::ConnectThere { id: crate::HandoffId([2; 16]), device }.encode()).unwrap();
        let out = ends.i.receive(&smuggled, 0, &mut ends.e);
        assert!(matches!(out.close, Some(Error::Protocol(_))));
        assert!(ends.i.is_closed());
    }

    #[test]
    fn a_version_2_session_carries_the_device_messages() {
        let (b_rec, a_rec) = paired_records();
        let (mut ends, first) = Ends::new(Mode::SessionInitiator { expected: b_rec }, Mode::Responder { window: None, known: vec![a_rec] }, 21);
        ends.pump(first, 0, |_, rec| Some(rec));
        assert_eq!((ends.i.version(), ends.r.version()), (PROTOCOL_VERSION, PROTOCOL_VERSION));
        let device = crate::device::DeviceId([1; 16]);
        let rec = ends.i.send(&Message::ReleaseToMe { id: crate::HandoffId([3; 16]), device }).unwrap();
        let out = ends.r.receive(&rec, 0, &mut ends.e);
        assert_eq!(out.events, vec![Event::Message(Message::ReleaseToMe { id: crate::HandoffId([3; 16]), device })]);
        assert!(out.close.is_none());
    }

    #[test]
    fn wrong_code_fails_on_both_sides_and_burns_the_code() {
        let (im, rm) = pair_modes("111111", "222222");
        let (mut ends, first) = Ends::new(im, rm, 2);
        ends.pump(first, 10, |_, r| Some(r));
        assert_eq!(ends.r_close, Some(Error::BadCode));
        assert_eq!(ends.i_close, Some(Error::Aborted(Reason::BadCode)));
        assert!(established(&ends.i_events).is_none() && established(&ends.r_events).is_none());

        // A second attempt on the same responder with the right code fails:
        // the window is spent.
        let Mode::Responder { window, .. } = &mut ends.r.mode else { unreachable!() };
        let window = window.take();
        let mut e = TestEntropy::new(3);
        let (i2, out) = Connection::new(LocalPeer::new(A, "Laptop"), Mode::PairInitiator { code: code("222222") }, &mut e);
        let (r2, _) = Connection::new(LocalPeer::new(B, "Desk"), Mode::Responder { window, known: vec![] }, &mut e);
        let mut ends2 = Ends { i: i2, r: r2, e, i_events: vec![], r_events: vec![], i_close: None, r_close: None, wire: vec![] };
        ends2.pump(out.records, 20, |_, r| Some(r));
        assert_eq!(ends2.r_close, Some(Error::Refused(Reason::NotPairing)));
        assert_eq!(ends2.i_close, Some(Error::Aborted(Reason::NotPairing)));
    }

    #[test]
    fn expired_code_is_refused() {
        let (im, rm) = pair_modes("123456", "123456");
        let (mut ends, first) = Ends::new(im, rm, 4);
        ends.pump(first, CODE_LIFETIME_MS + 1, |_, r| Some(r));
        assert_eq!(ends.r_close, Some(Error::Refused(Reason::NotPairing)));
    }

    #[test]
    fn pairing_without_a_window_is_refused() {
        let (mut ends, first) = Ends::new(Mode::PairInitiator { code: code("123456") }, Mode::Responder { window: None, known: vec![] }, 5);
        ends.pump(first, 0, |_, r| Some(r));
        assert_eq!(ends.i_close, Some(Error::Aborted(Reason::NotPairing)));
    }

    #[test]
    fn tampered_pairing_hello_fails_confirmation() {
        let (im, rm) = pair_modes("123456", "123456");
        let (mut ends, first) = Ends::new(im, rm, 6);
        // Flip a nonce byte of the initiator's Hello on the way.
        ends.pump(first, 0, |to_r, mut r| {
            if to_r && r[1] == 0x01 {
                let last = r.len() - 1;
                r[last] ^= 1;
            }
            Some(r)
        });
        assert_eq!(ends.r_close, Some(Error::BadCode));
        assert!(established(&ends.i_events).is_none());
    }

    #[test]
    fn session_between_paired_peers() {
        let (b_rec, a_rec) = paired_records();
        let (mut ends, first) = Ends::new(Mode::SessionInitiator { expected: b_rec.clone() }, Mode::Responder { window: None, known: vec![a_rec] }, 7);
        ends.pump(first, 0, |_, r| Some(r));
        let (peer, paired) = established(&ends.i_events).unwrap();
        assert!(!paired);
        assert_eq!(peer.id, B);
        assert_eq!(established(&ends.r_events).unwrap().0.id, A);
        assert_eq!(ends.r.peer().unwrap().name, "Laptop");
    }

    #[test]
    fn unknown_peer_is_refused() {
        let (b_rec, _) = paired_records();
        let (mut ends, first) = Ends::new(Mode::SessionInitiator { expected: b_rec }, Mode::Responder { window: None, known: vec![] }, 8);
        ends.pump(first, 0, |_, r| Some(r));
        assert_eq!(ends.r_close, Some(Error::Refused(Reason::NotPaired)));
        assert_eq!(ends.i_close, Some(Error::Aborted(Reason::NotPaired)));
    }

    #[test]
    fn impostor_with_the_right_id_but_no_key_fails() {
        let (b_rec, a_rec) = paired_records();
        let mut forged = b_rec.clone();
        forged.key = PairingKey([0x66; 32]);
        let (mut ends, first) = Ends::new(Mode::SessionInitiator { expected: forged }, Mode::Responder { window: None, known: vec![a_rec] }, 9);
        ends.pump(first, 0, |_, r| Some(r));
        assert!(matches!(ends.i_close, Some(Error::Crypto(_))));
        assert!(matches!(ends.r_close, Some(Error::Crypto(_))));
        assert!(established(&ends.i_events).is_none() && established(&ends.r_events).is_none());
    }

    #[test]
    fn initiator_rejects_an_unexpected_responder() {
        let (mut b_rec, a_rec) = paired_records();
        b_rec.id = PeerId([0xcc; 16]);
        let (mut ends, first) = Ends::new(Mode::SessionInitiator { expected: b_rec }, Mode::Responder { window: None, known: vec![a_rec] }, 10);
        ends.pump(first, 0, |_, r| Some(r));
        assert_eq!(ends.i_close, Some(Error::UnexpectedPeer));
    }

    #[test]
    fn record_from_an_old_session_is_rejected_in_a_new_one() {
        let (b_rec, a_rec) = paired_records();
        let (mut s1, first) = Ends::new(Mode::SessionInitiator { expected: b_rec.clone() }, Mode::Responder { window: None, known: vec![a_rec.clone()] }, 11);
        s1.pump(first, 0, |_, r| Some(r));
        let recorded = s1.i.send(&Message::Bye).unwrap();

        let (mut s2, first) = Ends::new(Mode::SessionInitiator { expected: b_rec }, Mode::Responder { window: None, known: vec![a_rec] }, 12);
        s2.pump(first, 0, |_, r| Some(r));
        assert!(established(&s2.r_events).is_some());
        let out = s2.r.receive(&recorded, 0, &mut s2.e);
        assert!(matches!(out.close, Some(Error::Crypto(_))));
        assert!(s2.r.is_closed());
    }

    #[test]
    fn replayed_handshake_records_do_not_establish() {
        // An attacker replays the initiator's recorded records of an old
        // session to the responder: the responder's fresh nonce makes the
        // old PeerInfo record fail.
        let (b_rec, a_rec) = paired_records();
        let (mut s1, first) = Ends::new(Mode::SessionInitiator { expected: b_rec }, Mode::Responder { window: None, known: vec![a_rec.clone()] }, 13);
        s1.pump(first, 0, |_, r| Some(r));
        let from_i: Vec<Vec<u8>> = s1.wire.iter().filter(|(to_r, _)| *to_r).map(|(_, r)| r.clone()).collect();

        let mut e = TestEntropy::new(14);
        let (mut r, _) = Connection::new(LocalPeer::new(B, "Desk"), Mode::Responder { window: None, known: vec![a_rec] }, &mut e);
        let mut close = None;
        let mut events = vec![];
        for rec in from_i {
            let out = r.receive(&rec, 0, &mut e);
            events.extend(out.events);
            if out.close.is_some() {
                close = out.close;
                break;
            }
        }
        assert!(matches!(close, Some(Error::Crypto(_))));
        assert!(established(&events).is_none());
    }

    #[test]
    fn in_session_replay_closes() {
        let (b_rec, a_rec) = paired_records();
        let (mut ends, first) = Ends::new(Mode::SessionInitiator { expected: b_rec }, Mode::Responder { window: None, known: vec![a_rec] }, 15);
        ends.pump(first, 0, |_, r| Some(r));
        let rec = ends.i.send(&Message::Ping { token: 1 }).unwrap();
        assert!(ends.r.receive(&rec, 0, &mut ends.e).close.is_none());
        assert!(matches!(ends.r.receive(&rec, 0, &mut ends.e).close, Some(Error::Crypto(_))));
        // After closing, everything is refused.
        assert_eq!(ends.r.send(&Message::Bye), Err(Error::Closed));
    }

    #[test]
    fn version_ranges_must_overlap() {
        let (b_rec, a_rec) = paired_records();
        let mut e = TestEntropy::new(16);
        let mut future = LocalPeer::new(A, "Future");
        future.min_version = PROTOCOL_VERSION + 1;
        future.max_version = PROTOCOL_VERSION + 2;
        let (_, out) = Connection::new(future, Mode::SessionInitiator { expected: b_rec }, &mut e);
        let (mut r, _) = Connection::new(LocalPeer::new(B, "Desk"), Mode::Responder { window: None, known: vec![a_rec] }, &mut e);
        let reply = r.receive(&out.records[0], 0, &mut e);
        assert_eq!(reply.close, Some(Error::Refused(Reason::VersionMismatch)));
        assert_eq!(PlainMessage::decode(&reply.records[0][1..]).unwrap(), PlainMessage::Abort { reason: Reason::VersionMismatch });
    }

    #[test]
    fn a_newer_peer_falls_back_to_the_common_version() {
        let mut newer = LocalPeer::new(A, "Newer");
        newer.max_version = 4;
        assert_eq!(negotiate(&newer, 1, 1), Some(1));
        assert_eq!(negotiate(&LocalPeer::new(A, "x"), 2, 4), Some(PHONE_HANDOFF_VERSION));
        assert_eq!(negotiate(&LocalPeer::new(A, "x"), 3, 4), None);
        assert_eq!(negotiate(&LocalPeer::new(A, "x"), 1, 0), None);
    }

    #[test]
    fn garbage_and_out_of_order_records_close_the_connection() {
        let mut e = TestEntropy::new(17);
        let fresh = |e: &mut TestEntropy| Connection::new(LocalPeer::new(B, "Desk"), Mode::Responder { window: None, known: vec![] }, e).0;
        for bad in [vec![], vec![0x09], vec![RECORD_PLAIN], vec![RECORD_SEALED; 40], plain(&PlainMessage::PairConfirm { mac: [0; 32] })] {
            let mut r = fresh(&mut e);
            let out = r.receive(&bad, 0, &mut e);
            assert!(out.close.is_some(), "{bad:?}");
            assert!(r.is_closed());
            assert!(r.receive(&bad, 0, &mut e).close == Some(Error::Closed));
        }
        // A Hello that claims our own id.
        let mut r = fresh(&mut e);
        let hello = PlainMessage::Hello { min_version: 1, max_version: 1, purpose: Purpose::Session, peer_id: B, nonce: [0; 32] };
        assert!(matches!(r.receive(&plain(&hello), 0, &mut e).close, Some(Error::Protocol(_))));
    }

    #[test]
    fn send_before_established_is_an_error() {
        let mut e = TestEntropy::new(18);
        let (mut i, _) = Connection::new(LocalPeer::new(A, "x"), Mode::PairInitiator { code: code("123456") }, &mut e);
        assert!(matches!(i.send(&Message::Bye), Err(Error::Protocol(_))));
    }
}
