//! # nqx-transport — NQX session engine
//!
//! Implements NQX revision 1 over QUIC (RFC 9000/9001 + DATAGRAM, RFC 9221)
//! using `quinn` and `rustls`. See `NQX_SPEC.md` for the normative description.
//!
//! * [`server::NqxServer`] — accepts and authenticates clients, assigns
//!   addresses, forwards packets between sessions and a TUN device.
//! * [`client::connect`] — establishes a session; [`client::ClientSession::run`]
//!   pumps packets between the session and a local TUN device.

pub mod client;
pub mod config;
pub mod control;
pub mod identity;
pub mod net;
pub mod packet_io;
pub mod server;
pub mod session;
pub mod stream;
pub mod tls;

pub use client::{
    connect, ClientSession, ClientSettings, ClientStats, ConnectError, SessionEnd, SocketHook,
};
pub use config::{Congestion, QuicParams};
pub use identity::{cert_pin, ed25519_pin, Identity, KeyPin};
pub use packet_io::PacketIo;
pub use server::{
    AuthDecision, DeviceGrant, DeviceRegistry, NqxServer, ServerSettings, SessionInfo,
    SUSPENDED_REASON,
};
pub use session::{connect_any, AnySession, Binding};
pub use stream::{connect_stream, StreamClientSession};
