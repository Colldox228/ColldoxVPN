//! Shared building blocks for Nyqorix VPN binaries.

pub mod addr;
pub mod api;
pub mod keys;
pub mod logging;
pub mod profile;
pub mod secret;
pub mod tun;

pub use profile::{Profile, ServerEntry, TransportKind};
pub use secret::{Key32, Secret32};

/// Whether the running kernel has IPv6 enabled (Linux; `ipv6.disable=1`
/// removes /proc/sys/net/ipv6). Without it, tunnels run IPv4-only.
pub fn ipv6_supported() -> bool {
    std::path::Path::new("/proc/sys/net/ipv6").exists()
}

/// Product name used in logs and generated profiles unless overridden by
/// configuration (`product_name`).
pub const DEFAULT_PRODUCT_NAME: &str = "Nyqorix VPN";
