//! Minimal IPv4/IPv6 header inspection and ICMP "Packet Too Big" generation.
//!
//! The tunnel never trusts addresses inside packets: the server checks that the
//! source address of every packet from a client equals the address assigned
//! to that session (anti-spoofing), and the client checks the destination.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum IpError {
    #[error("empty packet")]
    Empty,
    #[error("unsupported IP version {0}")]
    BadVersion(u8),
    #[error("truncated header")]
    Truncated,
    #[error("invalid header length")]
    BadHeaderLength,
    #[error("length field does not match packet size")]
    LengthMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpInfo {
    pub src: IpAddr,
    pub dst: IpAddr,
    /// IPv4 protocol / IPv6 next header.
    pub protocol: u8,
    pub header_len: usize,
    pub total_len: usize,
    /// IPv4 DF flag. Always true for IPv6 (routers never fragment IPv6).
    pub dont_fragment: bool,
}

pub const PROTO_ICMP: u8 = 1;
pub const PROTO_ICMPV6: u8 = 58;

/// Parses and validates the fixed IP header. The packet length must equal the
/// header's length field exactly.
pub fn parse(pkt: &[u8]) -> Result<IpInfo, IpError> {
    let first = *pkt.first().ok_or(IpError::Empty)?;
    match first >> 4 {
        4 => parse_v4(pkt),
        6 => parse_v6(pkt),
        v => Err(IpError::BadVersion(v)),
    }
}

fn parse_v4(p: &[u8]) -> Result<IpInfo, IpError> {
    if p.len() < 20 {
        return Err(IpError::Truncated);
    }
    let ihl = ((p[0] & 0x0f) as usize) * 4;
    if ihl < 20 || ihl > p.len() {
        return Err(IpError::BadHeaderLength);
    }
    let total = u16::from_be_bytes([p[2], p[3]]) as usize;
    if total != p.len() || total < ihl {
        return Err(IpError::LengthMismatch);
    }
    Ok(IpInfo {
        src: IpAddr::V4(Ipv4Addr::new(p[12], p[13], p[14], p[15])),
        dst: IpAddr::V4(Ipv4Addr::new(p[16], p[17], p[18], p[19])),
        protocol: p[9],
        header_len: ihl,
        total_len: total,
        dont_fragment: p[6] & 0x40 != 0,
    })
}

fn parse_v6(p: &[u8]) -> Result<IpInfo, IpError> {
    if p.len() < 40 {
        return Err(IpError::Truncated);
    }
    let payload = u16::from_be_bytes([p[4], p[5]]) as usize;
    // payload == 0 would mean a jumbogram (RFC 2675); never valid in a tunnel.
    if payload + 40 != p.len() {
        return Err(IpError::LengthMismatch);
    }
    let src: [u8; 16] = p[8..24].try_into().unwrap();
    let dst: [u8; 16] = p[24..40].try_into().unwrap();
    Ok(IpInfo {
        src: IpAddr::V6(Ipv6Addr::from(src)),
        dst: IpAddr::V6(Ipv6Addr::from(dst)),
        protocol: p[6],
        header_len: 40,
        total_len: p.len(),
        dont_fragment: true,
    })
}

/// RFC 1071 internet checksum over the concatenation of `parts`.
pub fn checksum(parts: &[&[u8]]) -> u16 {
    let mut sum: u32 = 0;
    let mut odd: Option<u8> = None;
    for part in parts {
        for &b in *part {
            match odd.take() {
                Some(hi) => sum += u32::from(u16::from_be_bytes([hi, b])),
                None => odd = Some(b),
            }
        }
    }
    if let Some(hi) = odd {
        sum += u32::from(u16::from_be_bytes([hi, 0]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Builds an ICMPv4 "fragmentation needed" (type 3 code 4) or ICMPv6
/// "packet too big" (type 2) message telling the sender of `orig` to use `mtu`.
///
/// Returns `None` when an ICMP error must not be generated: IPv4 without DF,
/// original is itself an ICMP error, or the original source is not unicast.
/// `from` is the source address of the generated message (the tunnel gateway)
/// and must be of the same family as the original packet.
pub fn packet_too_big(orig: &[u8], info: &IpInfo, mtu: u16, from: IpAddr) -> Option<Vec<u8>> {
    match (info.src, from) {
        (IpAddr::V4(dst), IpAddr::V4(src)) => ptb_v4(orig, info, mtu, src, dst),
        (IpAddr::V6(dst), IpAddr::V6(src)) => ptb_v6(orig, info, mtu, src, dst),
        _ => None,
    }
}

fn is_icmp_error(orig: &[u8], info: &IpInfo) -> bool {
    let Some(&t) = orig.get(info.header_len) else {
        return false;
    };
    match info.protocol {
        PROTO_ICMP => matches!(t, 3 | 4 | 5 | 11 | 12),
        PROTO_ICMPV6 => t < 128,
        _ => false,
    }
}

fn ptb_v4(orig: &[u8], info: &IpInfo, mtu: u16, src: Ipv4Addr, dst: Ipv4Addr) -> Option<Vec<u8>> {
    if !info.dont_fragment
        || is_icmp_error(orig, info)
        || dst.is_unspecified()
        || dst.is_broadcast()
        || dst.is_multicast()
    {
        return None;
    }
    // RFC 1812 §4.3.2.3: include as much of the original as fits in 576 bytes.
    let quote = &orig[..orig.len().min(576 - 28)];
    let total = 20 + 8 + quote.len();
    let mut p = Vec::with_capacity(total);
    p.extend_from_slice(&[0x45, 0x00]);
    p.extend_from_slice(&(total as u16).to_be_bytes());
    p.extend_from_slice(&[0, 0, 0x40, 0x00, 64, PROTO_ICMP, 0, 0]);
    p.extend_from_slice(&src.octets());
    p.extend_from_slice(&dst.octets());
    let hcs = checksum(&[&p[..20]]);
    p[10..12].copy_from_slice(&hcs.to_be_bytes());
    let icmp_start = p.len();
    p.extend_from_slice(&[3, 4, 0, 0, 0, 0]);
    p.extend_from_slice(&mtu.to_be_bytes());
    p.extend_from_slice(quote);
    let ccs = checksum(&[&p[icmp_start..]]);
    p[icmp_start + 2..icmp_start + 4].copy_from_slice(&ccs.to_be_bytes());
    Some(p)
}

fn ptb_v6(orig: &[u8], info: &IpInfo, mtu: u16, src: Ipv6Addr, dst: Ipv6Addr) -> Option<Vec<u8>> {
    if is_icmp_error(orig, info) || dst.is_unspecified() || dst.is_multicast() {
        return None;
    }
    // RFC 4443 §2.4(c): the error must fit in the IPv6 minimum MTU (1280).
    let quote = &orig[..orig.len().min(1280 - 48)];
    let icmp_len = 8 + quote.len();
    let mut p = Vec::with_capacity(40 + icmp_len);
    p.extend_from_slice(&[0x60, 0, 0, 0]);
    p.extend_from_slice(&(icmp_len as u16).to_be_bytes());
    p.extend_from_slice(&[PROTO_ICMPV6, 64]);
    p.extend_from_slice(&src.octets());
    p.extend_from_slice(&dst.octets());
    p.extend_from_slice(&[2, 0, 0, 0]);
    p.extend_from_slice(&u32::from(mtu).to_be_bytes());
    p.extend_from_slice(quote);
    let pseudo_len = (icmp_len as u32).to_be_bytes();
    let pseudo_nh = [0, 0, 0, PROTO_ICMPV6];
    let cs = checksum(&[
        &src.octets(),
        &dst.octets(),
        &pseudo_len,
        &pseudo_nh,
        &p[40..],
    ]);
    p[42..44].copy_from_slice(&cs.to_be_bytes());
    Some(p)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a minimal valid IPv4 UDP packet (no payload checksum).
    pub fn v4_packet(src: [u8; 4], dst: [u8; 4], payload_len: usize, df: bool) -> Vec<u8> {
        let total = 20 + 8 + payload_len;
        let mut p = vec![
            0x45,
            0,
            0,
            0,
            0,
            0,
            if df { 0x40 } else { 0 },
            0,
            64,
            17,
            0,
            0,
        ];
        p[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        p.extend_from_slice(&src);
        p.extend_from_slice(&dst);
        let cs = checksum(&[&p[..20]]);
        p[10..12].copy_from_slice(&cs.to_be_bytes());
        p.extend_from_slice(&[0x30, 0x39, 0x00, 0x35]);
        p.extend_from_slice(&((8 + payload_len) as u16).to_be_bytes());
        p.extend_from_slice(&[0, 0]);
        p.resize(total, 0xab);
        p
    }

    pub fn v6_packet(src: Ipv6Addr, dst: Ipv6Addr, payload_len: usize) -> Vec<u8> {
        let mut p = vec![0x60, 0, 0, 0];
        p.extend_from_slice(&(payload_len as u16).to_be_bytes());
        p.extend_from_slice(&[17, 64]);
        p.extend_from_slice(&src.octets());
        p.extend_from_slice(&dst.octets());
        p.resize(40 + payload_len, 0xcd);
        p
    }

    #[test]
    fn parse_v4_ok() {
        let p = v4_packet([10, 67, 0, 2], [1, 1, 1, 1], 100, true);
        let i = parse(&p).unwrap();
        assert_eq!(i.src, "10.67.0.2".parse::<IpAddr>().unwrap());
        assert_eq!(i.dst, "1.1.1.1".parse::<IpAddr>().unwrap());
        assert_eq!(i.protocol, 17);
        assert!(i.dont_fragment);
        assert_eq!(i.total_len, p.len());
    }

    #[test]
    fn parse_v4_rejects_bad_lengths() {
        let mut p = v4_packet([10, 0, 0, 1], [10, 0, 0, 2], 10, false);
        p.push(0); // trailing byte -> mismatch
        assert_eq!(parse(&p), Err(IpError::LengthMismatch));
        let mut p = v4_packet([10, 0, 0, 1], [10, 0, 0, 2], 10, false);
        p[0] = 0x44; // IHL 4 < 5
        assert_eq!(parse(&p), Err(IpError::BadHeaderLength));
        let mut p = v4_packet([10, 0, 0, 1], [10, 0, 0, 2], 10, false);
        p[0] = 0x4f; // IHL 60 > packet
        assert_eq!(parse(&p), Err(IpError::BadHeaderLength));
        assert_eq!(parse(&p[..19]), Err(IpError::Truncated));
        assert_eq!(parse(&[]), Err(IpError::Empty));
        assert_eq!(parse(&[0x55; 40]), Err(IpError::BadVersion(5)));
    }

    #[test]
    fn parse_v6_ok_and_rejects_jumbo() {
        let a: Ipv6Addr = "fd42:a37b:91c0:2::5".parse().unwrap();
        let b: Ipv6Addr = "2001:db8::1".parse().unwrap();
        let p = v6_packet(a, b, 64);
        let i = parse(&p).unwrap();
        assert_eq!(i.src, IpAddr::V6(a));
        assert_eq!(i.dst, IpAddr::V6(b));
        let mut j = v6_packet(a, b, 0);
        j.extend_from_slice(&[0; 8]); // payload length 0 but data present
        assert_eq!(parse(&j), Err(IpError::LengthMismatch));
    }

    #[test]
    fn checksum_known_vector() {
        // RFC 1071 example bytes.
        let data = [0x00, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7];
        assert_eq!(checksum(&[&data]), !0xddf2);
        // Split across parts at an odd boundary must give the same result.
        assert_eq!(checksum(&[&data[..3], &data[3..]]), !0xddf2);
    }

    #[test]
    fn ptb_v4_is_valid() {
        let orig = v4_packet([10, 67, 0, 2], [93, 184, 216, 34], 1400, true);
        let info = parse(&orig).unwrap();
        let gw = IpAddr::V4(Ipv4Addr::new(10, 67, 0, 1));
        let icmp = packet_too_big(&orig, &info, 1280, gw).unwrap();
        let pi = parse(&icmp).unwrap();
        assert_eq!(pi.dst, info.src);
        assert_eq!(pi.src, gw);
        assert_eq!(pi.protocol, PROTO_ICMP);
        assert!(icmp.len() <= 576);
        assert_eq!(checksum(&[&icmp[..20]]), 0, "IPv4 header checksum");
        assert_eq!(checksum(&[&icmp[20..]]), 0, "ICMP checksum");
        assert_eq!(&icmp[20..22], &[3, 4]);
        assert_eq!(u16::from_be_bytes([icmp[26], icmp[27]]), 1280);
        // No ICMP for non-DF packets, nor about ICMP errors.
        let nodf = v4_packet([10, 67, 0, 2], [1, 1, 1, 1], 1400, false);
        assert!(packet_too_big(&nodf, &parse(&nodf).unwrap(), 1280, gw).is_none());
        assert!(packet_too_big(&icmp, &pi, 1280, gw).is_none());
    }

    #[test]
    fn ptb_v6_is_valid() {
        let a: Ipv6Addr = "fd42:a37b:91c0:2::5".parse().unwrap();
        let b: Ipv6Addr = "2001:db8::1".parse().unwrap();
        let gw: Ipv6Addr = "fd42:a37b:91c0:2::1".parse().unwrap();
        let orig = v6_packet(a, b, 1400);
        let info = parse(&orig).unwrap();
        let icmp = packet_too_big(&orig, &info, 1280, IpAddr::V6(gw)).unwrap();
        assert!(icmp.len() <= 1280);
        let pi = parse(&icmp).unwrap();
        assert_eq!(pi.dst, IpAddr::V6(a));
        assert_eq!(pi.protocol, PROTO_ICMPV6);
        let len = ((icmp.len() - 40) as u32).to_be_bytes();
        let cs = checksum(&[&gw.octets(), &a.octets(), &len, &[0, 0, 0, 58], &icmp[40..]]);
        assert_eq!(cs, 0, "ICMPv6 checksum");
        assert_eq!(icmp[40], 2);
        // Family mismatch → nothing.
        assert!(packet_too_big(&orig, &info, 1280, "10.0.0.1".parse().unwrap()).is_none());
    }
}
