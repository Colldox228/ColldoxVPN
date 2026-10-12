//! Protocol constants. Every limit here is normative (see NQX_SPEC.md §6 "Limits").

/// ALPN identifier for NQX major version 1. Negotiated inside the TLS 1.3
/// handshake, so it is covered by the handshake transcript (no downgrade).
pub const ALPN_NQX1: &[u8] = b"nqx/1";

/// Protocol revisions implemented by this crate (minor versions within `nqx/1`).
pub const REVISION_MIN: u16 = 1;
pub const REVISION_MAX: u16 = 1;

/// Size of the control message header: type (u8) + flags (u8) + length (u16).
pub const MESSAGE_HEADER_LEN: usize = 4;
/// Size of a TLV field header: type (u16) + length (u16).
pub const FIELD_HEADER_LEN: usize = 4;

/// Maximum size of a control message body (excluding the 4-byte header).
pub const MAX_CONTROL_BODY: usize = 4092;
/// Maximum number of TLV fields in one control message. Must exceed the
/// largest valid message: SERVER_HELLO with 64 routes, 4 DNS servers,
/// 2 egress addresses and 13 single fields = 83 fields.
pub const MAX_FIELDS: usize = 128;

/// Tunnel MTU bounds. 1280 is the IPv6 minimum link MTU (RFC 8200 §5).
pub const MIN_TUNNEL_MTU: u16 = 1280;
pub const MAX_TUNNEL_MTU: u16 = 9000;

/// Maximum body of a DATAGRAM record in the stream binding: type byte + MTU.
pub const MAX_DATAGRAM_RECORD_BODY: usize = 1 + MAX_TUNNEL_MTU as usize;

/// String limits (bytes of UTF-8).
pub const MAX_SOFTWARE_LEN: usize = 64;
pub const MAX_REASON_LEN: usize = 256;

/// Repeatable field limits.
pub const MAX_DNS_SERVERS: usize = 4;
pub const MAX_ROUTES: usize = 64;
pub const MAX_EGRESS_IPS: usize = 2;

/// Timer bounds (milliseconds).
pub const MAX_KEEPALIVE_MS: u32 = 600_000;
pub const MIN_IDLE_TIMEOUT_MS: u32 = 1_000;
pub const MAX_IDLE_TIMEOUT_MS: u32 = 3_600_000;
pub const MAX_RETRY_AFTER_MS: u32 = 86_400_000;
