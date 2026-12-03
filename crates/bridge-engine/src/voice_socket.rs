//! The voice service class of the audio sockets, what Network.framework's
//! `.interactiveVoice` sets on the Swift sender's and receiver's sockets:
//!
//! - DSCP EF (46) in the IPv4 TOS byte or the IPv6 traffic class, so Wi-Fi
//!   puts the datagrams in the WMM voice queue;
//! - on Apple platforms also `SO_NET_SERVICE_TYPE = NET_SERVICE_TYPE_VO`
//!   (sys/socket.h), the service type the system schedules interfaces by.
//!
//! The sender's socket ([`crate::udp_sender`]) and the receiver's
//! ([`crate::udp_receiver`]: playback in, keepalives and the phone mic out,
//! and the sockets of a rebind) share [`mark_voice`]. Every setting is best
//! effort: a socket the OS refuses to mark still carries audio.

use socket2::Socket;

/// DSCP 46 (expedited forwarding) in the TOS / traffic-class byte.
pub const TOS_EXPEDITED_FORWARDING: u32 = 46 << 2;

/// Marks `socket` (an IPv6 socket when `ipv6`) for interactive voice.
pub fn mark_voice(socket: &Socket, ipv6: bool) {
    if ipv6 {
        set_traffic_class_v6(socket);
    } else {
        let _ = socket.set_tos_v4(TOS_EXPEDITED_FORWARDING);
    }
    set_voice_service_type(socket);
}

/// Constants of the Apple SDK headers (the same values on macOS and iOS).
#[cfg(target_vendor = "apple")]
mod apple {
    /// sys/socket.h
    pub const SOL_SOCKET: i32 = 0xffff;
    pub const SO_NET_SERVICE_TYPE: i32 = 0x1116;
    /// "Interactive Voice"
    pub const NET_SERVICE_TYPE_VO: i32 = 4;
    /// netinet/in.h, netinet6/in6.h
    pub const IPPROTO_IPV6: i32 = 41;
    pub const IPV6_TCLASS: i32 = 36;

    extern "C" {
        pub fn setsockopt(socket: i32, level: i32, name: i32, value: *const std::ffi::c_void, len: u32) -> i32;
        pub fn getsockopt(socket: i32, level: i32, name: i32, value: *mut std::ffi::c_void, len: *mut u32) -> i32;
    }

    /// Sets an `int` socket option; false when the OS refuses it.
    pub fn set_int(socket: &socket2::Socket, level: i32, name: i32, value: i32) -> bool {
        use std::os::fd::AsRawFd;
        // SAFETY: a valid fd and a pointer to an i32 of the stated length.
        unsafe {
            setsockopt(
                socket.as_raw_fd(),
                level,
                name,
                (&value as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            ) == 0
        }
    }

    /// Reads an `int` socket option.
    pub fn get_int(socket: &socket2::Socket, level: i32, name: i32) -> Option<i32> {
        use std::os::fd::AsRawFd;
        let mut value = 0i32;
        let mut len = std::mem::size_of::<i32>() as u32;
        // SAFETY: a valid fd, an i32 out-value and its length.
        let ok = unsafe { getsockopt(socket.as_raw_fd(), level, name, (&mut value as *mut i32).cast(), &mut len) == 0 };
        ok.then_some(value)
    }
}

/// The IPv6 traffic class. socket2 has no setter on iOS (or Windows), so
/// Apple platforms set `IPV6_TCLASS` directly: macOS runs the same code the
/// phone ships.
#[cfg(target_vendor = "apple")]
fn set_traffic_class_v6(socket: &Socket) {
    apple::set_int(socket, apple::IPPROTO_IPV6, apple::IPV6_TCLASS, TOS_EXPEDITED_FORWARDING as i32);
}

#[cfg(all(not(target_vendor = "apple"), not(windows)))]
fn set_traffic_class_v6(socket: &Socket) {
    let _ = socket.set_tclass_v6(TOS_EXPEDITED_FORWARDING);
}

#[cfg(windows)]
fn set_traffic_class_v6(_socket: &Socket) {}

#[cfg(target_vendor = "apple")]
fn set_voice_service_type(socket: &Socket) {
    apple::set_int(socket, apple::SOL_SOCKET, apple::SO_NET_SERVICE_TYPE, apple::NET_SERVICE_TYPE_VO);
}

#[cfg(not(target_vendor = "apple"))]
fn set_voice_service_type(_socket: &Socket) {}

/// What a socket carries, read back from the OS (for tests). `None` where
/// the platform has no such option or does not report it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceMarking {
    /// The TOS byte (IPv4) or the traffic class (IPv6).
    pub tos: Option<u32>,
    /// `SO_NET_SERVICE_TYPE` (Apple).
    pub service_type: Option<i32>,
}

/// Reads back what [`mark_voice`] set on `socket`.
pub fn voice_marking(socket: &std::net::UdpSocket) -> VoiceMarking {
    let socket = socket2::SockRef::from(socket);
    let ipv6 = socket.local_addr().ok().and_then(|a| a.as_socket()).is_some_and(|a| a.is_ipv6());
    VoiceMarking { tos: read_tos(&socket, ipv6), service_type: read_service_type(&socket) }
}

#[cfg(target_vendor = "apple")]
fn read_tos(socket: &Socket, ipv6: bool) -> Option<u32> {
    if ipv6 {
        apple::get_int(socket, apple::IPPROTO_IPV6, apple::IPV6_TCLASS).map(|v| v as u32)
    } else {
        socket.tos_v4().ok()
    }
}

#[cfg(all(not(target_vendor = "apple"), not(windows)))]
fn read_tos(socket: &Socket, ipv6: bool) -> Option<u32> {
    if ipv6 {
        socket.tclass_v6().ok()
    } else {
        socket.tos_v4().ok()
    }
}

#[cfg(windows)]
fn read_tos(_socket: &Socket, _ipv6: bool) -> Option<u32> {
    None
}

#[cfg(target_vendor = "apple")]
fn read_service_type(socket: &Socket) -> Option<i32> {
    apple::get_int(socket, apple::SOL_SOCKET, apple::SO_NET_SERVICE_TYPE)
}

#[cfg(not(target_vendor = "apple"))]
fn read_service_type(_socket: &Socket) -> Option<i32> {
    None
}

/// What [`voice_marking`] reads back from a marked socket on this OS.
/// Windows does not report the TOS byte it may have taken.
pub fn expected_voice_marking() -> VoiceMarking {
    VoiceMarking {
        tos: (!cfg!(windows)).then_some(TOS_EXPEDITED_FORWARDING),
        service_type: cfg!(target_vendor = "apple").then_some(4),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use socket2::{Domain, Protocol, SockAddr, Type};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

    fn bound(address: SocketAddr, mark: bool) -> Option<UdpSocket> {
        let domain = if address.is_ipv4() { Domain::IPV4 } else { Domain::IPV6 };
        let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP)).ok()?;
        if mark {
            mark_voice(&socket, address.is_ipv6());
        }
        socket.bind(&SockAddr::from(address)).ok()?;
        Some(socket.into())
    }

    #[test]
    fn both_families_are_marked_for_voice() {
        let v4 = bound(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), true).unwrap();
        assert_eq!(voice_marking(&v4), expected_voice_marking());
        // A host without IPv6 skips that half.
        if let Some(v6) = bound(SocketAddr::from((Ipv6Addr::LOCALHOST, 0)), true) {
            assert_eq!(voice_marking(&v6), expected_voice_marking());
        }
    }

    #[test]
    fn an_unmarked_socket_reads_differently() {
        // The read-back sees the OS state, not a constant.
        let plain = bound(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), false).unwrap();
        let marking = voice_marking(&plain);
        if !cfg!(windows) {
            assert_ne!(marking.tos, Some(TOS_EXPEDITED_FORWARDING));
        }
        if cfg!(target_vendor = "apple") {
            assert_ne!(marking.service_type, Some(4));
        }
    }
}
