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
    /// Echo request: id (u32) + timestamp (u64) + optional padding. The peer
    /// answers with ECHO_REPLY carrying the same body. Used to verify that the
    /// path carries full-size datagrams and to measure data-plane loss/RTT.
    pub const ECHO_REQUEST: u8 = 0x02;
    pub const ECHO_REPLY: u8 = 0x03;
}

/// Minimum ECHO body: id (4) + timestamp (8).
pub const ECHO_MIN_BODY: usize = 12;

/// Bytes added in front of every tunnelled IP packet.
pub const DATAGRAM_OVERHEAD: usize = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Datagram<'a> {
    IpPacket(&'a [u8]),
    /// Whole body (id, timestamp, padding) — echo it back unchanged.
    EchoRequest(&'a [u8]),
    EchoReply {
        id: u32,
        timestamp: u64,
        len: usize,
    },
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
        Some((&dgram_type::ECHO_REQUEST, body)) => {
            if body.len() < ECHO_MIN_BODY {
                Err(DecodeError::BadDatagram("short echo"))
            } else {
                Ok(Datagram::EchoRequest(body))
            }
        }
        Some((&dgram_type::ECHO_REPLY, body)) => {
            if body.len() < ECHO_MIN_BODY {
                return Err(DecodeError::BadDatagram("short echo"));
            }
            Ok(Datagram::EchoReply {
                id: u32::from_be_bytes(body[0..4].try_into().unwrap()),
                timestamp: u64::from_be_bytes(body[4..12].try_into().unwrap()),
                len: d.len(),
            })
        }
        Some((&t, _)) => Ok(Datagram::Unknown(t)),
    }
}

/// Builds an ECHO_REQUEST datagram of exactly `total_len` bytes (≥ 13).
pub fn echo_request(id: u32, timestamp: u64, total_len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(total_len.max(1 + ECHO_MIN_BODY));
    v.push(dgram_type::ECHO_REQUEST);
    v.extend_from_slice(&id.to_be_bytes());
    v.extend_from_slice(&timestamp.to_be_bytes());
    v.resize(total_len.max(1 + ECHO_MIN_BODY), 0);
    v
}

/// Builds the ECHO_REPLY for a request body.
pub fn echo_reply(request_body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(1 + request_body.len());
    v.push(dgram_type::ECHO_REPLY);
    v.extend_from_slice(request_body);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_roundtrip() {
        let req = echo_request(7, 99, 1300);
        assert_eq!(req.len(), 1300);
        let Datagram::EchoRequest(body) = parse_datagram(&req).unwrap() else {
            panic!()
        };
        let rep = echo_reply(body);
        assert_eq!(rep.len(), 1300);
        assert_eq!(
            parse_datagram(&rep).unwrap(),
            Datagram::EchoReply {
                id: 7,
                timestamp: 99,
                len: 1300
            }
        );
        assert!(parse_datagram(&[2, 0, 0]).is_err(), "short echo");
        assert_eq!(echo_request(1, 1, 0).len(), 13, "minimum size");
    }

    #[test]
    fn parse_variants() {
        assert_eq!(parse_datagram(&[1, 0x45]), Ok(Datagram::IpPacket(&[0x45])));
        assert_eq!(parse_datagram(&[9, 1, 2]), Ok(Datagram::Unknown(9)));
        assert!(parse_datagram(&[]).is_err());
        assert!(parse_datagram(&[1]).is_err());
    }
}
