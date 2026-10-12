//! Control messages (AVP_SPEC.md §5).
//!
//! Every control message — and, in the stream binding, every record — starts
//! with a 4-byte header:
//!
//! ```text
//! +--------+--------+-----------------+
//! |  Type  | Flags  |  Length (u16)   |   Flags MUST be 0 in revision 1.
//! +--------+--------+-----------------+
//! |        Body (Length bytes)        |
//! +-----------------------------------+
//! ```
//!
//! Bodies of control messages are a sequence of TLV fields (see [`crate::field`]).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::codes::ErrorCode;
use crate::consts::*;
use crate::error::{DecodeError, EncodeError};
use crate::field::{self, id, FieldIter, FieldWriter, RawField, Seen};

/// Message type codes (AVP_SPEC.md §5.1).
pub mod msg_type {
    pub const CLIENT_HELLO: u8 = 0x01;
    pub const SERVER_HELLO: u8 = 0x02;
    pub const ERROR: u8 = 0x03;
    pub const CLOSE: u8 = 0x04;
    pub const PING: u8 = 0x10;
    pub const PONG: u8 = 0x11;
    /// Only valid in the stream (TLS/TCP) binding: carries one datagram.
    pub const DATAGRAM: u8 = 0x40;
}

/// Which transport binding a record stream belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    /// QUIC: control stream carries only control messages; IP packets travel
    /// in QUIC DATAGRAM frames.
    Quic,
    /// TLS over TCP: control messages and DATAGRAM records share one stream.
    Stream,
}

/// Capability bits. Unknown bits are ignored; the effective set is the
/// intersection of both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities(pub u32);

impl Capabilities {
    pub const IPV4: u32 = 1 << 0;
    pub const IPV6: u32 = 1 << 1;
    /// Client asks for a probe session: authentication + PING/PONG only, no tunnel.
    pub const PROBE_ONLY: u32 = 1 << 2;

    pub fn has(self, bit: u32) -> bool {
        self.0 & bit != 0
    }
}

/// Client platform (informational).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Platform(pub u8);

impl Platform {
    pub const UNKNOWN: Platform = Platform(0);
    pub const LINUX: Platform = Platform(1);
    pub const ANDROID: Platform = Platform(2);
}

/// An IP prefix. For addresses (IPV4_ADDRESS/IPV6_ADDRESS) host bits may be set;
/// for routes they must be zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Prefix {
    pub addr: IpAddr,
    pub len: u8,
}

impl Prefix {
    pub fn new(addr: IpAddr, len: u8) -> Option<Self> {
        let max = if addr.is_ipv4() { 32 } else { 128 };
        (len <= max).then_some(Prefix { addr, len })
    }

    /// True if all bits after `len` are zero.
    pub fn is_canonical(&self) -> bool {
        match self.addr {
            IpAddr::V4(a) => {
                let v = u32::from(a);
                self.len == 32 || v & (u32::MAX >> self.len) == 0
            }
            IpAddr::V6(a) => {
                let v = u128::from(a);
                self.len == 128 || v & (u128::MAX >> self.len) == 0
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientHello {
    pub revision_min: u16,
    pub revision_max: u16,
    pub capabilities: Capabilities,
    pub requested_mtu: Option<u16>,
    pub software: Option<String>,
    pub platform: Option<Platform>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerHello {
    pub revision: u16,
    pub session_id: [u8; 16],
    pub capabilities: Capabilities,
    pub mtu: u16,
    pub keepalive_ms: u32,
    pub idle_timeout_ms: u32,
    pub ipv4: Option<(Ipv4Addr, u8)>,
    pub ipv6: Option<(Ipv6Addr, u8)>,
    pub dns: Vec<IpAddr>,
    /// Routes to send through the tunnel. Empty means "full tunnel"
    /// (0.0.0.0/0 and ::/0 for every assigned family).
    pub routes: Vec<Prefix>,
    /// Public address(es) the server uses for outgoing traffic.
    pub egress_ips: Vec<IpAddr>,
    pub session_lifetime_s: Option<u32>,
    pub software: Option<String>,
}

/// Body of ERROR and CLOSE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseInfo {
    pub code: ErrorCode,
    pub reason: Option<String>,
    pub retry_after_ms: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ping {
    pub id: u64,
    pub timestamp_us: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlMessage {
    ClientHello(ClientHello),
    ServerHello(ServerHello),
    Error(CloseInfo),
    Close(CloseInfo),
    Ping(Ping),
    Pong(Ping),
}

/// Header of a control message or stream record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub msg_type: u8,
    pub len: usize,
}

/// Parses and validates a 4-byte header. Returns `Ok(None)` if fewer than
/// 4 bytes are available.
pub fn parse_header(buf: &[u8], binding: Binding) -> Result<Option<Header>, DecodeError> {
    if buf.len() < MESSAGE_HEADER_LEN {
        return Ok(None);
    }
    let msg_type = buf[0];
    let flags = buf[1];
    let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    let max = match msg_type {
        msg_type::CLIENT_HELLO
        | msg_type::SERVER_HELLO
        | msg_type::ERROR
        | msg_type::CLOSE
        | msg_type::PING
        | msg_type::PONG => MAX_CONTROL_BODY,
        msg_type::DATAGRAM if binding == Binding::Stream => MAX_DATAGRAM_RECORD_BODY,
        other => return Err(DecodeError::UnknownMessageType(other)),
    };
    if flags != 0 {
        return Err(DecodeError::NonZeroFlags(flags));
    }
    if len > max {
        return Err(DecodeError::TooLarge(len));
    }
    Ok(Some(Header { msg_type, len }))
}

/// One decoded record from a byte stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record<'a> {
    Control(ControlMessage),
    /// Stream binding only. The slice is a complete datagram (type byte + body).
    Datagram(&'a [u8]),
}

/// Decodes one record from the front of `buf`.
///
/// Returns `Ok(None)` when more bytes are needed, otherwise the record and the
/// number of bytes consumed. Never panics on arbitrary input.
pub fn decode_record(
    buf: &[u8],
    binding: Binding,
) -> Result<Option<(Record<'_>, usize)>, DecodeError> {
    let Some(h) = parse_header(buf, binding)? else {
        return Ok(None);
    };
    let total = MESSAGE_HEADER_LEN + h.len;
    if buf.len() < total {
        return Ok(None);
    }
    let body = &buf[MESSAGE_HEADER_LEN..total];
    let rec = if h.msg_type == msg_type::DATAGRAM {
        if body.is_empty() {
            return Err(DecodeError::BadDatagram("empty"));
        }
        Record::Datagram(body)
    } else {
        Record::Control(ControlMessage::decode_body(h.msg_type, body)?)
    };
    Ok(Some((rec, total)))
}

/// Writes a DATAGRAM record (stream binding) for `datagram` into `out`.
pub fn encode_datagram_record(datagram: &[u8], out: &mut Vec<u8>) -> Result<(), EncodeError> {
    if datagram.is_empty() || datagram.len() > MAX_DATAGRAM_RECORD_BODY {
        return Err(EncodeError::TooLarge(datagram.len()));
    }
    out.push(msg_type::DATAGRAM);
    out.push(0);
    out.extend_from_slice(&(datagram.len() as u16).to_be_bytes());
    out.extend_from_slice(datagram);
    Ok(())
}

impl ControlMessage {
    pub fn msg_type(&self) -> u8 {
        match self {
            ControlMessage::ClientHello(_) => msg_type::CLIENT_HELLO,
            ControlMessage::ServerHello(_) => msg_type::SERVER_HELLO,
            ControlMessage::Error(_) => msg_type::ERROR,
            ControlMessage::Close(_) => msg_type::CLOSE,
            ControlMessage::Ping(_) => msg_type::PING,
            ControlMessage::Pong(_) => msg_type::PONG,
        }
    }

    /// Encodes header + body.
    pub fn encode(&self) -> Result<Vec<u8>, EncodeError> {
        let mut w = FieldWriter::new();
        match self {
            ControlMessage::ClientHello(m) => encode_client_hello(m, &mut w)?,
            ControlMessage::ServerHello(m) => encode_server_hello(m, &mut w)?,
            ControlMessage::Error(m) | ControlMessage::Close(m) => encode_close(m, &mut w)?,
            ControlMessage::Ping(p) | ControlMessage::Pong(p) => {
                w.put_u64(id::PING_ID, p.id)?;
                w.put_u64(id::TIMESTAMP_US, p.timestamp_us)?;
            }
        }
        let body = w.into_body();
        if body.len() > MAX_CONTROL_BODY {
            return Err(EncodeError::TooLarge(body.len()));
        }
        let mut out = Vec::with_capacity(MESSAGE_HEADER_LEN + body.len());
        out.push(self.msg_type());
        out.push(0);
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Decodes a complete control message (header + body, nothing more).
    pub fn decode(buf: &[u8]) -> Result<Self, DecodeError> {
        match decode_record(buf, Binding::Quic)? {
            Some((Record::Control(m), used)) if used == buf.len() => Ok(m),
            Some((_, used)) => Err(DecodeError::TrailingBytes(buf.len() - used)),
            None => Err(DecodeError::Truncated),
        }
    }

    /// Decodes a body whose header was already validated by [`parse_header`].
    pub fn decode_body(msg_type: u8, body: &[u8]) -> Result<Self, DecodeError> {
        if body.len() > MAX_CONTROL_BODY {
            return Err(DecodeError::TooLarge(body.len()));
        }
        match msg_type {
            msg_type::CLIENT_HELLO => decode_client_hello(body).map(ControlMessage::ClientHello),
            msg_type::SERVER_HELLO => decode_server_hello(body).map(ControlMessage::ServerHello),
            msg_type::ERROR => decode_close(body).map(ControlMessage::Error),
            msg_type::CLOSE => decode_close(body).map(ControlMessage::Close),
            msg_type::PING => decode_ping(body).map(ControlMessage::Ping),
            msg_type::PONG => decode_ping(body).map(ControlMessage::Pong),
            other => Err(DecodeError::UnknownMessageType(other)),
        }
    }
}

// ---- shared helpers ---------------------------------------------------------

/// Handles a field that the message decoder did not consume: unknown
/// non-critical fields are skipped, everything else is an error.
fn other_field(f: &RawField<'_>) -> Result<(), DecodeError> {
    if f.id > id::MAX_KNOWN || f.id == 0 {
        if f.critical {
            Err(DecodeError::UnknownCriticalField(f.id))
        } else {
            Ok(())
        }
    } else {
        // A known field in a message that does not define it.
        Err(DecodeError::UnexpectedField(f.id))
    }
}

fn require(seen: &Seen, field: u16) -> Result<(), DecodeError> {
    if seen.has(field) {
        Ok(())
    } else {
        Err(DecodeError::MissingField(field))
    }
}

fn decode_mtu(f: &RawField<'_>) -> Result<u16, DecodeError> {
    let v = field::get_u16(f)?;
    if !(MIN_TUNNEL_MTU..=MAX_TUNNEL_MTU).contains(&v) {
        return Err(DecodeError::BadFieldValue(f.id));
    }
    Ok(v)
}

fn put_prefix(w: &mut FieldWriter, fid: u16, p: &Prefix) -> Result<(), EncodeError> {
    let mut v = Vec::with_capacity(17);
    match p.addr {
        IpAddr::V4(a) => v.extend_from_slice(&a.octets()),
        IpAddr::V6(a) => v.extend_from_slice(&a.octets()),
    }
    v.push(p.len);
    w.put(fid, false, &v)
}

fn get_prefix(f: &RawField<'_>) -> Result<Prefix, DecodeError> {
    let (addr, len) = match f.value.len() {
        5 => (
            IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(&f.value[..4]).unwrap())),
            f.value[4],
        ),
        17 => (
            IpAddr::V6(Ipv6Addr::from(
                <[u8; 16]>::try_from(&f.value[..16]).unwrap(),
            )),
            f.value[16],
        ),
        len => return Err(DecodeError::BadFieldLength { field: f.id, len }),
    };
    Prefix::new(addr, len).ok_or(DecodeError::BadFieldValue(f.id))
}

// ---- CLIENT_HELLO -----------------------------------------------------------

fn encode_client_hello(m: &ClientHello, w: &mut FieldWriter) -> Result<(), EncodeError> {
    if m.revision_min == 0 || m.revision_min > m.revision_max {
        return Err(EncodeError::OutOfRange(id::REVISION_RANGE));
    }
    let mut rr = [0u8; 4];
    rr[..2].copy_from_slice(&m.revision_min.to_be_bytes());
    rr[2..].copy_from_slice(&m.revision_max.to_be_bytes());
    w.put(id::REVISION_RANGE, false, &rr)?;
    w.put_u32(id::CAPABILITIES, m.capabilities.0)?;
    if let Some(mtu) = m.requested_mtu {
        if !(MIN_TUNNEL_MTU..=MAX_TUNNEL_MTU).contains(&mtu) {
            return Err(EncodeError::OutOfRange(id::MTU));
        }
        w.put_u16(id::MTU, mtu)?;
    }
    if let Some(s) = &m.software {
        w.put_text(id::SOFTWARE, s, MAX_SOFTWARE_LEN)?;
    }
    if let Some(p) = m.platform {
        w.put_u8(id::PLATFORM, p.0)?;
    }
    Ok(())
}

fn decode_client_hello(body: &[u8]) -> Result<ClientHello, DecodeError> {
    let mut seen = Seen::default();
    let mut m = ClientHello {
        revision_min: 0,
        revision_max: 0,
        capabilities: Capabilities(0),
        requested_mtu: None,
        software: None,
        platform: None,
    };
    for f in FieldIter::new(body) {
        let f = f?;
        match f.id {
            id::REVISION_RANGE => {
                seen.mark(f.id)?;
                let v: [u8; 4] = field::get_bytes(&f)?;
                m.revision_min = u16::from_be_bytes([v[0], v[1]]);
                m.revision_max = u16::from_be_bytes([v[2], v[3]]);
                if m.revision_min == 0 || m.revision_min > m.revision_max {
                    return Err(DecodeError::BadFieldValue(f.id));
                }
            }
            id::CAPABILITIES => {
                seen.mark(f.id)?;
                m.capabilities = Capabilities(field::get_u32(&f)?);
            }
            id::MTU => {
                seen.mark(f.id)?;
                m.requested_mtu = Some(decode_mtu(&f)?);
            }
            id::SOFTWARE => {
                seen.mark(f.id)?;
                m.software = Some(field::get_text(&f, 1, MAX_SOFTWARE_LEN)?);
            }
            id::PLATFORM => {
                seen.mark(f.id)?;
                m.platform = Some(Platform(field::get_u8(&f)?));
            }
            _ => other_field(&f)?,
        }
    }
    require(&seen, id::REVISION_RANGE)?;
    require(&seen, id::CAPABILITIES)?;
    Ok(m)
}

// ---- SERVER_HELLO -----------------------------------------------------------

fn encode_server_hello(m: &ServerHello, w: &mut FieldWriter) -> Result<(), EncodeError> {
    if m.revision == 0 {
        return Err(EncodeError::OutOfRange(id::REVISION));
    }
    w.put_u16(id::REVISION, m.revision)?;
    w.put(id::SESSION_ID, false, &m.session_id)?;
    w.put_u32(id::CAPABILITIES, m.capabilities.0)?;
    if !(MIN_TUNNEL_MTU..=MAX_TUNNEL_MTU).contains(&m.mtu) {
        return Err(EncodeError::OutOfRange(id::MTU));
    }
    w.put_u16(id::MTU, m.mtu)?;
    if m.keepalive_ms > MAX_KEEPALIVE_MS {
        return Err(EncodeError::OutOfRange(id::KEEPALIVE_MS));
    }
    w.put_u32(id::KEEPALIVE_MS, m.keepalive_ms)?;
    if !(MIN_IDLE_TIMEOUT_MS..=MAX_IDLE_TIMEOUT_MS).contains(&m.idle_timeout_ms) {
        return Err(EncodeError::OutOfRange(id::IDLE_TIMEOUT_MS));
    }
    w.put_u32(id::IDLE_TIMEOUT_MS, m.idle_timeout_ms)?;
    if let Some((a, len)) = m.ipv4 {
        let p = Prefix::new(IpAddr::V4(a), len).ok_or(EncodeError::OutOfRange(id::IPV4_ADDRESS))?;
        put_prefix(w, id::IPV4_ADDRESS, &p)?;
    }
    if let Some((a, len)) = m.ipv6 {
        let p = Prefix::new(IpAddr::V6(a), len).ok_or(EncodeError::OutOfRange(id::IPV6_ADDRESS))?;
        put_prefix(w, id::IPV6_ADDRESS, &p)?;
    }
    if m.dns.len() > MAX_DNS_SERVERS {
        return Err(EncodeError::TooManyRepeated(id::DNS_SERVER));
    }
    for d in &m.dns {
        w.put_ip(id::DNS_SERVER, d)?;
    }
    if m.routes.len() > MAX_ROUTES {
        return Err(EncodeError::TooManyRepeated(id::ROUTE));
    }
    for r in &m.routes {
        if !r.is_canonical() {
            return Err(EncodeError::OutOfRange(id::ROUTE));
        }
        put_prefix(w, id::ROUTE, r)?;
    }
    if m.egress_ips.len() > MAX_EGRESS_IPS {
        return Err(EncodeError::TooManyRepeated(id::EGRESS_IP));
    }
    for e in &m.egress_ips {
        w.put_ip(id::EGRESS_IP, e)?;
    }
    if let Some(s) = m.session_lifetime_s {
        w.put_u32(id::SESSION_LIFETIME_S, s)?;
    }
    if let Some(s) = &m.software {
        w.put_text(id::SOFTWARE, s, MAX_SOFTWARE_LEN)?;
    }
    Ok(())
}

fn decode_server_hello(body: &[u8]) -> Result<ServerHello, DecodeError> {
    let mut seen = Seen::default();
    let mut m = ServerHello {
        revision: 0,
        session_id: [0; 16],
        capabilities: Capabilities(0),
        mtu: 0,
        keepalive_ms: 0,
        idle_timeout_ms: 0,
        ipv4: None,
        ipv6: None,
        dns: Vec::new(),
        routes: Vec::new(),
        egress_ips: Vec::new(),
        session_lifetime_s: None,
        software: None,
    };
    for f in FieldIter::new(body) {
        let f = f?;
        match f.id {
            id::REVISION => {
                seen.mark(f.id)?;
                m.revision = field::get_u16(&f)?;
                if m.revision == 0 {
                    return Err(DecodeError::BadFieldValue(f.id));
                }
            }
            id::SESSION_ID => {
                seen.mark(f.id)?;
                m.session_id = field::get_bytes(&f)?;
            }
            id::CAPABILITIES => {
                seen.mark(f.id)?;
                m.capabilities = Capabilities(field::get_u32(&f)?);
            }
            id::MTU => {
                seen.mark(f.id)?;
                m.mtu = decode_mtu(&f)?;
            }
            id::KEEPALIVE_MS => {
                seen.mark(f.id)?;
                m.keepalive_ms = field::get_u32(&f)?;
                if m.keepalive_ms > MAX_KEEPALIVE_MS {
                    return Err(DecodeError::BadFieldValue(f.id));
                }
            }
            id::IDLE_TIMEOUT_MS => {
                seen.mark(f.id)?;
                m.idle_timeout_ms = field::get_u32(&f)?;
                if !(MIN_IDLE_TIMEOUT_MS..=MAX_IDLE_TIMEOUT_MS).contains(&m.idle_timeout_ms) {
                    return Err(DecodeError::BadFieldValue(f.id));
                }
            }
            id::IPV4_ADDRESS => {
                seen.mark(f.id)?;
                match get_prefix(&f)? {
                    Prefix {
                        addr: IpAddr::V4(a),
                        len,
                    } => m.ipv4 = Some((a, len)),
                    _ => {
                        return Err(DecodeError::BadFieldLength {
                            field: f.id,
                            len: f.value.len(),
                        })
                    }
                }
            }
            id::IPV6_ADDRESS => {
                seen.mark(f.id)?;
                match get_prefix(&f)? {
                    Prefix {
                        addr: IpAddr::V6(a),
                        len,
                    } => m.ipv6 = Some((a, len)),
                    _ => {
                        return Err(DecodeError::BadFieldLength {
                            field: f.id,
                            len: f.value.len(),
                        })
                    }
                }
            }
            id::DNS_SERVER => {
                if m.dns.len() >= MAX_DNS_SERVERS {
                    return Err(DecodeError::TooManyRepeated(f.id));
                }
                m.dns.push(field::get_ip(&f)?);
            }
            id::ROUTE => {
                if m.routes.len() >= MAX_ROUTES {
                    return Err(DecodeError::TooManyRepeated(f.id));
                }
                let p = get_prefix(&f)?;
                if !p.is_canonical() {
                    return Err(DecodeError::BadFieldValue(f.id));
                }
                m.routes.push(p);
            }
            id::EGRESS_IP => {
                if m.egress_ips.len() >= MAX_EGRESS_IPS {
                    return Err(DecodeError::TooManyRepeated(f.id));
                }
                m.egress_ips.push(field::get_ip(&f)?);
            }
            id::SESSION_LIFETIME_S => {
                seen.mark(f.id)?;
                m.session_lifetime_s = Some(field::get_u32(&f)?);
            }
            id::SOFTWARE => {
                seen.mark(f.id)?;
                m.software = Some(field::get_text(&f, 1, MAX_SOFTWARE_LEN)?);
            }
            _ => other_field(&f)?,
        }
    }
    for req in [
        id::REVISION,
        id::SESSION_ID,
        id::CAPABILITIES,
        id::MTU,
        id::KEEPALIVE_MS,
        id::IDLE_TIMEOUT_MS,
    ] {
        require(&seen, req)?;
    }
    Ok(m)
}

// ---- ERROR / CLOSE ----------------------------------------------------------

fn encode_close(m: &CloseInfo, w: &mut FieldWriter) -> Result<(), EncodeError> {
    w.put_u16(id::ERROR_CODE, m.code.to_u16())?;
    if let Some(r) = &m.reason {
        w.put_text(id::REASON, r, MAX_REASON_LEN)?;
    }
    if let Some(ms) = m.retry_after_ms {
        if ms > MAX_RETRY_AFTER_MS {
            return Err(EncodeError::OutOfRange(id::RETRY_AFTER_MS));
        }
        w.put_u32(id::RETRY_AFTER_MS, ms)?;
    }
    Ok(())
}

fn decode_close(body: &[u8]) -> Result<CloseInfo, DecodeError> {
    let mut seen = Seen::default();
    let mut m = CloseInfo {
        code: ErrorCode::NoError,
        reason: None,
        retry_after_ms: None,
    };
    for f in FieldIter::new(body) {
        let f = f?;
        match f.id {
            id::ERROR_CODE => {
                seen.mark(f.id)?;
                m.code = ErrorCode::from_u16(field::get_u16(&f)?);
            }
            id::REASON => {
                seen.mark(f.id)?;
                m.reason = Some(field::get_text(&f, 0, MAX_REASON_LEN)?);
            }
            id::RETRY_AFTER_MS => {
                seen.mark(f.id)?;
                let v = field::get_u32(&f)?;
                if v > MAX_RETRY_AFTER_MS {
                    return Err(DecodeError::BadFieldValue(f.id));
                }
                m.retry_after_ms = Some(v);
            }
            _ => other_field(&f)?,
        }
    }
    require(&seen, id::ERROR_CODE)?;
    Ok(m)
}

// ---- PING / PONG ------------------------------------------------------------

fn decode_ping(body: &[u8]) -> Result<Ping, DecodeError> {
    let mut seen = Seen::default();
    let mut p = Ping {
        id: 0,
        timestamp_us: 0,
    };
    for f in FieldIter::new(body) {
        let f = f?;
        match f.id {
            id::PING_ID => {
                seen.mark(f.id)?;
                p.id = field::get_u64(&f)?;
            }
            id::TIMESTAMP_US => {
                seen.mark(f.id)?;
                p.timestamp_us = field::get_u64(&f)?;
            }
            _ => other_field(&f)?,
        }
    }
    require(&seen, id::PING_ID)?;
    require(&seen, id::TIMESTAMP_US)?;
    Ok(p)
}
