//! Port of `ControlProtocolTests.swift` "Only local addresses are trusted".

use bridge_proto::trust::LocalNetworkAddress;

#[test]
fn only_local_addresses_are_trusted() {
    assert!(LocalNetworkAddress::is_local_ipv4(&[192, 168, 1, 20]));
    assert!(LocalNetworkAddress::is_local_ipv4(&[10, 0, 0, 1]));
    assert!(LocalNetworkAddress::is_local_ipv4(&[172, 20, 1, 1]));
    assert!(LocalNetworkAddress::is_local_ipv4(&[169, 254, 3, 4]));
    assert!(LocalNetworkAddress::is_local_ipv4(&[127, 0, 0, 1]));
    assert!(!LocalNetworkAddress::is_local_ipv4(&[172, 32, 1, 1]));
    assert!(!LocalNetworkAddress::is_local_ipv4(&[8, 8, 8, 8]));
    assert!(!LocalNetworkAddress::is_local_ipv4(&[100, 64, 0, 1]));
    assert!(!LocalNetworkAddress::is_local_ipv4(&[1, 2, 3]));

    let loopback: Vec<u8> = [vec![0u8; 15], vec![1]].concat();
    let link_local: Vec<u8> = [vec![0xFE, 0x80], vec![0u8; 13], vec![5]].concat();
    let unique_local: Vec<u8> = [vec![0xFD, 0x12], vec![7u8; 14]].concat();
    let mapped_private: Vec<u8> = [vec![0u8; 10], vec![0xFF, 0xFF, 192, 168, 0, 9]].concat();
    let mapped_public: Vec<u8> = [vec![0u8; 10], vec![0xFF, 0xFF, 8, 8, 4, 4]].concat();
    let global: Vec<u8> = [vec![0x20, 0x01, 0x0D, 0xB8], vec![1u8; 12]].concat();
    assert!(LocalNetworkAddress::is_local_ipv6(&loopback));
    assert!(LocalNetworkAddress::is_local_ipv6(&link_local));
    assert!(LocalNetworkAddress::is_local_ipv6(&unique_local));
    assert!(LocalNetworkAddress::is_local_ipv6(&mapped_private));
    assert!(!LocalNetworkAddress::is_local_ipv6(&mapped_public));
    assert!(!LocalNetworkAddress::is_local_ipv6(&global));
}
