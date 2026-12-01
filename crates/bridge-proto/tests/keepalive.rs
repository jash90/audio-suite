//! Port of the keepalive test of `InternetModeTests.swift`, plus golden byte
//! vectors derived by reading Swift `ReceiverKeepalive.encode`.

use bridge_proto::keepalive::{KeepaliveFlags, ReceiverKeepalive};

/// "Keepalive flags round trip; other datagrams are not keepalives"
#[test]
fn keepalive_flags_round_trip_other_datagrams_are_not_keepalives() {
    let data = ReceiverKeepalive::encode(KeepaliveFlags::EXPENSIVE_PATH);
    assert_eq!(data.len(), 16);
    assert_eq!(data[..4], [0x4D, 0x41, 0x42, 0x4B]);
    assert_eq!(
        ReceiverKeepalive::decode(&data),
        Some(KeepaliveFlags::EXPENSIVE_PATH)
    );
    assert_eq!(
        ReceiverKeepalive::decode(&ReceiverKeepalive::encode(KeepaliveFlags::NONE)),
        Some(KeepaliveFlags::NONE)
    );
    assert_eq!(ReceiverKeepalive::decode(&[0u8; 16]), None);
    assert_eq!(ReceiverKeepalive::decode(&data[..15]), None);
}

const GOLDEN_NO_FLAGS: [u8; 16] = [
    0x4D, 0x41, 0x42, 0x4B, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
const GOLDEN_EXPENSIVE_PATH: [u8; 16] = [
    0x4D, 0x41, 0x42, 0x4B, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

#[test]
fn golden_keepalive_without_flags() {
    assert_eq!(
        ReceiverKeepalive::encode(KeepaliveFlags::NONE),
        GOLDEN_NO_FLAGS
    );
    assert_eq!(
        ReceiverKeepalive::decode(&GOLDEN_NO_FLAGS),
        Some(KeepaliveFlags::NONE)
    );
}

#[test]
fn golden_keepalive_expensive_path() {
    assert_eq!(
        ReceiverKeepalive::encode(KeepaliveFlags::EXPENSIVE_PATH),
        GOLDEN_EXPENSIVE_PATH
    );
    assert_eq!(
        ReceiverKeepalive::decode(&GOLDEN_EXPENSIVE_PATH),
        Some(KeepaliveFlags::EXPENSIVE_PATH)
    );
}
