//! Datagram payloads (AVP_SPEC.md §5.6).
//!
//! In the QUIC binding each QUIC DATAGRAM frame carries exactly one AVP
//! datagram; in the stream binding each DATAGRAM record carries one.
//!
//! ```text
//! +--------+------------------------------+
//! |  Type  |  Body                        |
//! +--------+------------------------------+
//! ```

use crate::error::DecodeError;

/// Datagram type codes.
pub mod dgram_type {
    /// Body is exactly one IPv4 or IPv6 packet.
    pub const IP_PACKET: u8 = 0x01;
}

/// Bytes added in front of every tunnelled IP packet.
pub const DATAGRAM_OVERHEAD: usize = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Datagram<'a> {
    IpPacket(&'a [u8]),
    /// Unknown type: receivers MUST drop it and count it, not close the session.
    Unknown(u8),
}

pub fn parse_datagram(d: &[u8]) -> Result<Datagram<'_>, DecodeError> {
    match d.split_first() {
        None => Err(DecodeError::BadDatagram("empty")),
        Some((&dgram_type::IP_PACKET, body)) => {
            if body.is_empty() {
                Err(DecodeError::BadDatagram("empty IP packet"))
            } else {
                Ok(Datagram::IpPacket(body))
            }
        }
        Some((&t, _)) => Ok(Datagram::Unknown(t)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_variants() {
        assert_eq!(parse_datagram(&[1, 0x45]), Ok(Datagram::IpPacket(&[0x45])));
        assert_eq!(parse_datagram(&[9, 1, 2]), Ok(Datagram::Unknown(9)));
        assert!(parse_datagram(&[]).is_err());
        assert!(parse_datagram(&[1]).is_err());
    }
}
