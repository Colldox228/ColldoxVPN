//! Shared building blocks for AetherVPN binaries.

pub mod addr;
pub mod api;
pub mod keys;
pub mod logging;
pub mod profile;
pub mod secret;
pub mod tun;

pub use profile::{Profile, ServerEntry, TransportKind};
pub use secret::{Key32, Secret32};

/// Product name used in logs and generated profiles unless overridden by
/// configuration (`product_name`).
pub const DEFAULT_PRODUCT_NAME: &str = "AetherVPN";
