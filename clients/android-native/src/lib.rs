//! Experimental AVP transport for the Android app.
//!
//! The Kotlin side (`org.aethervpn.app.vpn.NativeAvp`) owns every decision —
//! which server, when to retry, when to give up (shared `netadapt` logic).
//! This library runs exactly one AVP session per handle:
//!
//! 1. `start(config)` connects and authenticates in the background;
//! 2. `status()` reports `connecting` → `connected` (with the addresses from
//!    SERVER_HELLO) or `failed`;
//! 3. Kotlin builds the VPN interface with those addresses and hands the TUN
//!    descriptor over with `attachTun()`; packets then flow until the
//!    session ends (`closed`) or `stop()`.
//!
//! Every socket is passed to `Callbacks.protectSocket` (VpnService.protect)
//! before use so that tunnel traffic never loops back into the tunnel.
//! Secrets (the identity seed) are zeroized after use and never logged.

pub mod bridge;
pub mod fdtun;
mod jni_api;
