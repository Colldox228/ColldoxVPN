//! # avp-proto — AetherVPN Protocol wire format
//!
//! Pure encoding/decoding and validation for AVP revision 1 as specified in
//! `AVP_SPEC.md`. This crate performs no I/O and never panics on untrusted
//! input; it is the target of the fuzzers in `protocol/fuzz`.
//!
//! Security of the channel (confidentiality, integrity, replay protection,
//! peer authentication) is provided by QUIC/TLS 1.3, not by this crate.

#![forbid(unsafe_code)]

pub mod codes;
pub mod consts;
pub mod datagram;
pub mod error;
pub mod field;
pub mod ip;
pub mod message;

pub use codes::{ErrorCode, RetryClass};
pub use datagram::{echo_reply, echo_request, parse_datagram, Datagram, DATAGRAM_OVERHEAD};
pub use error::{DecodeError, EncodeError};
pub use message::{
    decode_record, encode_datagram_record, parse_header, Binding, Capabilities, ClientHello,
    CloseInfo, ControlMessage, Header, Ping, Platform, Prefix, Record, ServerHello,
};
