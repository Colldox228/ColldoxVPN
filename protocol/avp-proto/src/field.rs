//! TLV fields inside control message bodies (AVP_SPEC.md §5.2).
//!
//! Wire layout of one field:
//!
//! ```text
//!  0                   1                   2                   3
//!  0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
//! +-+-----------------------------+-------------------------------+
//! |C|        Field ID (15)        |         Length (16)           |
//! +-+-----------------------------+-------------------------------+
//! |                       Value (Length bytes)                    |
//! +---------------------------------------------------------------+
//! ```
//!
//! `C` (critical): a receiver that does not know the field ID MUST reject the
//! message; unknown non-critical fields are skipped.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::consts::{FIELD_HEADER_LEN, MAX_FIELDS};
use crate::error::{DecodeError, EncodeError};

pub const CRITICAL_BIT: u16 = 0x8000;

/// Field identifiers (15-bit). Registry: AVP_SPEC.md §5.3.
pub mod id {
    pub const REVISION_RANGE: u16 = 0x0001;
    pub const REVISION: u16 = 0x0002;
    pub const SOFTWARE: u16 = 0x0003;
    pub const PLATFORM: u16 = 0x0004;
    pub const CAPABILITIES: u16 = 0x0005;
    pub const MTU: u16 = 0x0006;
    pub const SESSION_ID: u16 = 0x0007;
    pub const IPV4_ADDRESS: u16 = 0x0008;
    pub const IPV6_ADDRESS: u16 = 0x0009;
    pub const DNS_SERVER: u16 = 0x000A;
    pub const ROUTE: u16 = 0x000B;
    pub const KEEPALIVE_MS: u16 = 0x000C;
    pub const IDLE_TIMEOUT_MS: u16 = 0x000D;
    pub const ERROR_CODE: u16 = 0x000E;
    pub const REASON: u16 = 0x000F;
    pub const PING_ID: u16 = 0x0010;
    pub const TIMESTAMP_US: u16 = 0x0011;
    pub const RETRY_AFTER_MS: u16 = 0x0012;
    pub const SESSION_LIFETIME_S: u16 = 0x0013;
    pub const EGRESS_IP: u16 = 0x0014;

    /// Highest field ID defined in revision 1.
    pub const MAX_KNOWN: u16 = EGRESS_IP;
}

/// One undecoded field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawField<'a> {
    pub id: u16,
    pub critical: bool,
    pub value: &'a [u8],
}

/// Iterates over the TLV fields of a message body, enforcing structural limits.
pub struct FieldIter<'a> {
    buf: &'a [u8],
    count: usize,
    failed: bool,
}

impl<'a> FieldIter<'a> {
    pub fn new(body: &'a [u8]) -> Self {
        Self {
            buf: body,
            count: 0,
            failed: false,
        }
    }
}

impl<'a> Iterator for FieldIter<'a> {
    type Item = Result<RawField<'a>, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed || self.buf.is_empty() {
            return None;
        }
        let res = (|| {
            if self.buf.len() < FIELD_HEADER_LEN {
                return Err(DecodeError::Truncated);
            }
            self.count += 1;
            if self.count > MAX_FIELDS {
                return Err(DecodeError::TooManyFields);
            }
            let raw_id = u16::from_be_bytes([self.buf[0], self.buf[1]]);
            let len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
            let rest = &self.buf[FIELD_HEADER_LEN..];
            if rest.len() < len {
                return Err(DecodeError::Truncated);
            }
            let (value, tail) = rest.split_at(len);
            self.buf = tail;
            Ok(RawField {
                id: raw_id & !CRITICAL_BIT,
                critical: raw_id & CRITICAL_BIT != 0,
                value,
            })
        })();
        if res.is_err() {
            self.failed = true;
        }
        Some(res)
    }
}

/// Tracks which non-repeatable fields were already seen.
#[derive(Default)]
pub(crate) struct Seen(u64);

impl Seen {
    pub(crate) fn mark(&mut self, id: u16) -> Result<(), DecodeError> {
        debug_assert!(id < 64);
        let bit = 1u64 << id;
        if self.0 & bit != 0 {
            return Err(DecodeError::DuplicateField(id));
        }
        self.0 |= bit;
        Ok(())
    }

    pub(crate) fn has(&self, id: u16) -> bool {
        self.0 & (1u64 << id) != 0
    }
}

// ---- value decoders -------------------------------------------------------

fn exact<const N: usize>(f: &RawField<'_>) -> Result<[u8; N], DecodeError> {
    f.value.try_into().map_err(|_| DecodeError::BadFieldLength {
        field: f.id,
        len: f.value.len(),
    })
}

pub(crate) fn get_u8(f: &RawField<'_>) -> Result<u8, DecodeError> {
    Ok(exact::<1>(f)?[0])
}

pub(crate) fn get_u16(f: &RawField<'_>) -> Result<u16, DecodeError> {
    Ok(u16::from_be_bytes(exact::<2>(f)?))
}

pub(crate) fn get_u32(f: &RawField<'_>) -> Result<u32, DecodeError> {
    Ok(u32::from_be_bytes(exact::<4>(f)?))
}

pub(crate) fn get_u64(f: &RawField<'_>) -> Result<u64, DecodeError> {
    Ok(u64::from_be_bytes(exact::<8>(f)?))
}

pub(crate) fn get_bytes<const N: usize>(f: &RawField<'_>) -> Result<[u8; N], DecodeError> {
    exact::<N>(f)
}

/// UTF-8 text without control characters (safe to log and display).
pub(crate) fn get_text(f: &RawField<'_>, min: usize, max: usize) -> Result<String, DecodeError> {
    if f.value.len() < min || f.value.len() > max {
        return Err(DecodeError::BadFieldLength {
            field: f.id,
            len: f.value.len(),
        });
    }
    let s = std::str::from_utf8(f.value).map_err(|_| DecodeError::BadFieldValue(f.id))?;
    if s.chars().any(char::is_control) {
        return Err(DecodeError::BadFieldValue(f.id));
    }
    Ok(s.to_owned())
}

pub(crate) fn get_ip(f: &RawField<'_>) -> Result<IpAddr, DecodeError> {
    match f.value.len() {
        4 => Ok(IpAddr::V4(Ipv4Addr::from(
            <[u8; 4]>::try_from(f.value).unwrap(),
        ))),
        16 => Ok(IpAddr::V6(Ipv6Addr::from(
            <[u8; 16]>::try_from(f.value).unwrap(),
        ))),
        len => Err(DecodeError::BadFieldLength { field: f.id, len }),
    }
}

// ---- writer ---------------------------------------------------------------

/// Builds a message body out of TLV fields.
#[derive(Default)]
pub struct FieldWriter {
    buf: Vec<u8>,
    count: usize,
}

impl FieldWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&mut self, id: u16, critical: bool, value: &[u8]) -> Result<(), EncodeError> {
        let len = u16::try_from(value.len()).map_err(|_| EncodeError::OutOfRange(id))?;
        if self.count == MAX_FIELDS {
            return Err(EncodeError::TooManyRepeated(id));
        }
        self.count += 1;
        let raw = if critical { id | CRITICAL_BIT } else { id };
        self.buf.extend_from_slice(&raw.to_be_bytes());
        self.buf.extend_from_slice(&len.to_be_bytes());
        self.buf.extend_from_slice(value);
        Ok(())
    }

    pub fn put_u8(&mut self, id: u16, v: u8) -> Result<(), EncodeError> {
        self.put(id, false, &[v])
    }

    pub fn put_u16(&mut self, id: u16, v: u16) -> Result<(), EncodeError> {
        self.put(id, false, &v.to_be_bytes())
    }

    pub fn put_u32(&mut self, id: u16, v: u32) -> Result<(), EncodeError> {
        self.put(id, false, &v.to_be_bytes())
    }

    pub fn put_u64(&mut self, id: u16, v: u64) -> Result<(), EncodeError> {
        self.put(id, false, &v.to_be_bytes())
    }

    pub fn put_text(&mut self, id: u16, s: &str, max: usize) -> Result<(), EncodeError> {
        if s.len() > max || s.chars().any(char::is_control) {
            return Err(EncodeError::OutOfRange(id));
        }
        self.put(id, false, s.as_bytes())
    }

    pub fn put_ip(&mut self, id: u16, ip: &IpAddr) -> Result<(), EncodeError> {
        match ip {
            IpAddr::V4(a) => self.put(id, false, &a.octets()),
            IpAddr::V6(a) => self.put(id, false, &a.octets()),
        }
    }

    pub fn into_body(self) -> Vec<u8> {
        self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iter_parses_and_flags_critical() {
        let mut w = FieldWriter::new();
        w.put(0x0005, false, &[1, 2, 3, 4]).unwrap();
        w.put(0x0123, true, &[]).unwrap();
        let body = w.into_body();
        let fields: Vec<_> = FieldIter::new(&body).collect::<Result<_, _>>().unwrap();
        assert_eq!(fields.len(), 2);
        assert_eq!(
            fields[0],
            RawField {
                id: 5,
                critical: false,
                value: &[1, 2, 3, 4]
            }
        );
        assert_eq!(
            fields[1],
            RawField {
                id: 0x123,
                critical: true,
                value: &[]
            }
        );
    }

    #[test]
    fn iter_rejects_truncation() {
        // Header claims 5 bytes, only 2 present.
        let body = [0x00, 0x01, 0x00, 0x05, 0xaa, 0xbb];
        let r: Result<Vec<_>, _> = FieldIter::new(&body).collect();
        assert_eq!(r, Err(DecodeError::Truncated));
        // Partial header.
        let r: Result<Vec<_>, _> = FieldIter::new(&[0x00, 0x01, 0x00]).collect();
        assert_eq!(r, Err(DecodeError::Truncated));
    }

    #[test]
    fn iter_limits_field_count() {
        // Writer refuses to exceed the limit…
        let mut w = FieldWriter::new();
        for _ in 0..MAX_FIELDS {
            w.put(0x0100, false, &[]).unwrap();
        }
        assert!(w.put(0x0100, false, &[]).is_err());
        // …and the reader rejects hand-crafted bodies that do.
        let mut body = w.into_body();
        body.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
        let r: Result<Vec<_>, _> = FieldIter::new(&body).collect();
        assert_eq!(r, Err(DecodeError::TooManyFields));
    }

    #[test]
    fn text_rejects_control_chars_and_bad_utf8() {
        let f = RawField {
            id: 3,
            critical: false,
            value: b"ok\nno",
        };
        assert!(get_text(&f, 0, 64).is_err());
        let f = RawField {
            id: 3,
            critical: false,
            value: &[0xff, 0xfe],
        };
        assert!(get_text(&f, 0, 64).is_err());
        let f = RawField {
            id: 3,
            critical: false,
            value: "привет".as_bytes(),
        };
        assert_eq!(get_text(&f, 0, 64).unwrap(), "привет");
    }
}
