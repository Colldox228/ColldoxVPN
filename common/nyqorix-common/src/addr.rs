//! Deterministic tunnel address assignment.
//!
//! Every device has an `addr_index` (≥ 2; 1 is the gateway). Its tunnel
//! address in any network is `network_base + index`. The control plane (when
//! writing profiles) and the node (when configuring peers) compute the same
//! addresses independently.

use std::net::{Ipv4Addr, Ipv6Addr};

use ipnet::{Ipv4Net, Ipv6Net};

pub const GATEWAY_INDEX: u32 = 1;
pub const FIRST_DEVICE_INDEX: u32 = 2;

/// Address number `index` inside `net`, or `None` if it does not fit or would
/// be the broadcast address.
pub fn v4_host(net: Ipv4Net, index: u32) -> Option<Ipv4Addr> {
    let net = net.trunc();
    let size: u64 = 1u64 << (32 - u32::from(net.prefix_len()));
    if index == 0 || u64::from(index) >= size.saturating_sub(1) {
        return None;
    }
    Some(Ipv4Addr::from(u32::from(net.network()) + index))
}

pub fn v6_host(net: Ipv6Net, index: u32) -> Option<Ipv6Addr> {
    let net = net.trunc();
    let host_bits = 128 - u32::from(net.prefix_len());
    if index == 0 || (host_bits < 32 && u64::from(index) >= (1u64 << host_bits)) {
        return None;
    }
    Some(Ipv6Addr::from(
        u128::from(net.network()) + u128::from(index),
    ))
}

/// Largest usable device index for the given networks.
pub fn max_index(v4: Option<Ipv4Net>, v6: Option<Ipv6Net>) -> u32 {
    let a = v4
        .map(|n| ((1u64 << (32 - u32::from(n.prefix_len()))) - 2).min(u64::from(u32::MAX)) as u32);
    let b = v6.map(|n| {
        let bits = 128 - u32::from(n.prefix_len());
        if bits >= 32 {
            u32::MAX
        } else {
            ((1u64 << bits) - 1) as u32
        }
    });
    match (a, b) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v4_assignment() {
        let n: Ipv4Net = "10.66.0.0/16".parse().unwrap();
        assert_eq!(v4_host(n, 1), Some(Ipv4Addr::new(10, 66, 0, 1)));
        assert_eq!(v4_host(n, 300), Some(Ipv4Addr::new(10, 66, 1, 44)));
        assert_eq!(
            v4_host(n, 65534),
            Some(Ipv4Addr::new(10, 66, 255, 254)),
            "last host"
        );
        assert_eq!(v4_host(n, 65535), None, "broadcast");
        assert_eq!(v4_host(n, 0), None, "network address");
        assert_eq!(max_index(Some(n), None), 65534);
        let small: Ipv4Net = "10.0.0.0/30".parse().unwrap();
        assert_eq!(v4_host(small, 2), Some(Ipv4Addr::new(10, 0, 0, 2)));
        assert_eq!(v4_host(small, 3), None);
    }

    #[test]
    fn v6_assignment() {
        let n: Ipv6Net = "fd42:a37b:91c0:2::/64".parse().unwrap();
        assert_eq!(v6_host(n, 5), Some("fd42:a37b:91c0:2::5".parse().unwrap()));
        assert_eq!(
            v6_host(n, 0x1_0000),
            Some("fd42:a37b:91c0:2::1:0".parse().unwrap())
        );
        assert_eq!(
            max_index(Some("10.0.0.0/24".parse().unwrap()), Some(n)),
            254
        );
    }
}
