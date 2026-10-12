//! TUN device creation (Linux).

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};

#[derive(Debug, Clone)]
pub struct TunConfig {
    pub name: String,
    pub mtu: u16,
    pub ipv4: Option<(Ipv4Addr, u8)>,
    pub ipv6: Option<(Ipv6Addr, u8)>,
}

/// Creates (or re-uses) a TUN device, assigns addresses and brings it up.
/// Requires CAP_NET_ADMIN.
pub fn create(cfg: &TunConfig) -> io::Result<tun_rs::AsyncDevice> {
    if cfg.name.is_empty()
        || cfg.name.len() > 15
        || !cfg
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid interface name",
        ));
    }
    let mut b = tun_rs::DeviceBuilder::new()
        .name(cfg.name.clone())
        .mtu(cfg.mtu)
        .offload(false);
    if let Some((a, p)) = cfg.ipv4 {
        b = b.ipv4(a, p, None);
    }
    if let Some((a, p)) = cfg.ipv6 {
        b = b.ipv6(a, p);
    }
    b.build_async()
}
