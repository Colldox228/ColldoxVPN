use thiserror::Error;

use crate::codes::ErrorCode;

/// Why a byte sequence was rejected. Every variant maps to an NQX error code
/// that the receiver sends before closing (NQX_SPEC.md §8 "Invalid input").
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DecodeError {
    #[error("input truncated")]
    Truncated,
    #[error("message body of {0} bytes exceeds limit")]
    TooLarge(usize),
    #[error("unknown message type 0x{0:02x}")]
    UnknownMessageType(u8),
    #[error("reserved flags must be zero (got 0x{0:02x})")]
    NonZeroFlags(u8),
    #[error("message has {0} trailing bytes")]
    TrailingBytes(usize),
    #[error("too many fields")]
    TooManyFields,
    #[error("unknown critical field 0x{0:04x}")]
    UnknownCriticalField(u16),
    #[error("duplicate field 0x{0:04x}")]
    DuplicateField(u16),
    #[error("missing required field 0x{0:04x}")]
    MissingField(u16),
    #[error("invalid length {len} for field 0x{field:04x}")]
    BadFieldLength { field: u16, len: usize },
    #[error("invalid value for field 0x{0:04x}")]
    BadFieldValue(u16),
    #[error("field 0x{0:04x} not allowed in this message")]
    UnexpectedField(u16),
    #[error("too many repeated 0x{0:04x} fields")]
    TooManyRepeated(u16),
    #[error("invalid datagram: {0}")]
    BadDatagram(&'static str),
}

impl DecodeError {
    /// Error code to send to the peer when this decode error is fatal.
    pub fn error_code(&self) -> ErrorCode {
        match self {
            DecodeError::TooLarge(_) => ErrorCode::MessageTooLarge,
            DecodeError::UnknownCriticalField(_) => ErrorCode::UnsupportedCriticalField,
            _ => ErrorCode::ProtocolViolation,
        }
    }
}

/// Errors when encoding a message that would violate protocol limits.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EncodeError {
    #[error("encoded message of {0} bytes exceeds limit")]
    TooLarge(usize),
    #[error("value out of range for field 0x{0:04x}")]
    OutOfRange(u16),
    #[error("too many repeated 0x{0:04x} fields")]
    TooManyRepeated(u16),
}
