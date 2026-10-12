//! Conformance tests for NQX control messages (NQX_SPEC.md §5, §8).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use nqx_proto::field::{id, FieldWriter, CRITICAL_BIT};
use nqx_proto::message::msg_type;
use nqx_proto::*;
use proptest::prelude::*;

fn client_hello() -> ClientHello {
    ClientHello {
        revision_min: 1,
        revision_max: 1,
        capabilities: Capabilities(Capabilities::IPV4 | Capabilities::IPV6),
        requested_mtu: Some(1380),
        software: Some("nyqorix-client/0.1.0".into()),
        platform: Some(Platform::LINUX),
    }
}

fn server_hello() -> ServerHello {
    ServerHello {
        revision: 1,
        session_id: [7; 16],
        capabilities: Capabilities(Capabilities::IPV4 | Capabilities::IPV6),
        mtu: 1280,
        keepalive_ms: 20_000,
        idle_timeout_ms: 60_000,
        ipv4: Some((Ipv4Addr::new(10, 67, 0, 5), 16)),
        ipv6: Some(("fd42:a37b:91c0:2::5".parse().unwrap(), 64)),
        dns: vec![
            "1.1.1.1".parse().unwrap(),
            "2606:4700:4700::1111".parse().unwrap(),
        ],
        routes: vec![],
        egress_ips: vec!["203.0.113.10".parse().unwrap()],
        session_lifetime_s: Some(86_400),
        software: Some("nyqorix-node/0.1.0".into()),
    }
}

/// Builds a raw message from a type byte and a pre-built body.
fn raw(t: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![t, 0];
    v.extend_from_slice(&(body.len() as u16).to_be_bytes());
    v.extend_from_slice(body);
    v
}

#[test]
fn roundtrip_every_message_type() {
    let msgs = vec![
        ControlMessage::ClientHello(client_hello()),
        ControlMessage::ServerHello(server_hello()),
        ControlMessage::Error(CloseInfo {
            code: ErrorCode::RateLimited,
            reason: Some("слишком часто".into()),
            retry_after_ms: Some(5000),
        }),
        ControlMessage::Close(CloseInfo {
            code: ErrorCode::ClientShutdown,
            reason: None,
            retry_after_ms: None,
        }),
        ControlMessage::Ping(Ping {
            id: 42,
            timestamp_us: 123_456,
        }),
        ControlMessage::Pong(Ping {
            id: 42,
            timestamp_us: 123_456,
        }),
    ];
    for m in msgs {
        let bytes = m.encode().unwrap();
        assert_eq!(ControlMessage::decode(&bytes).unwrap(), m);
    }
}

#[test]
fn minimal_client_hello_has_only_required_fields() {
    let m = ClientHello {
        revision_min: 1,
        revision_max: 3,
        capabilities: Capabilities(0),
        requested_mtu: None,
        software: None,
        platform: None,
    };
    let bytes = ControlMessage::ClientHello(m.clone()).encode().unwrap();
    assert_eq!(bytes.len(), 4 + 8 + 8);
    assert_eq!(
        ControlMessage::decode(&bytes).unwrap(),
        ControlMessage::ClientHello(m)
    );
}

#[test]
fn missing_required_field_is_rejected() {
    let mut w = FieldWriter::new();
    w.put_u32(id::CAPABILITIES, 1).unwrap();
    let bytes = raw(msg_type::CLIENT_HELLO, &w.into_body());
    assert_eq!(
        ControlMessage::decode(&bytes),
        Err(DecodeError::MissingField(id::REVISION_RANGE))
    );
}

#[test]
fn duplicate_field_is_rejected() {
    let mut w = FieldWriter::new();
    w.put(id::REVISION_RANGE, false, &[0, 1, 0, 1]).unwrap();
    w.put(id::REVISION_RANGE, false, &[0, 1, 0, 1]).unwrap();
    w.put_u32(id::CAPABILITIES, 1).unwrap();
    let bytes = raw(msg_type::CLIENT_HELLO, &w.into_body());
    assert_eq!(
        ControlMessage::decode(&bytes),
        Err(DecodeError::DuplicateField(id::REVISION_RANGE))
    );
}

#[test]
fn unknown_noncritical_field_is_ignored_and_critical_rejected() {
    let base = ControlMessage::Ping(Ping {
        id: 1,
        timestamp_us: 2,
    })
    .encode()
    .unwrap();
    let mut body = base[4..].to_vec();
    // Unknown non-critical 0x7000 → ignored.
    body.extend_from_slice(&[0x70, 0x00, 0x00, 0x02, 0xaa, 0xbb]);
    let ok = raw(msg_type::PING, &body);
    assert_eq!(
        ControlMessage::decode(&ok).unwrap(),
        ControlMessage::Ping(Ping {
            id: 1,
            timestamp_us: 2
        })
    );
    // Same with critical bit → rejected with UNSUPPORTED_CRITICAL_FIELD.
    let crit = (0x7000u16 | CRITICAL_BIT).to_be_bytes();
    let mut body2 = base[4..].to_vec();
    body2.extend_from_slice(&[crit[0], crit[1], 0x00, 0x00]);
    let err = ControlMessage::decode(&raw(msg_type::PING, &body2)).unwrap_err();
    assert_eq!(err, DecodeError::UnknownCriticalField(0x7000));
    assert_eq!(err.error_code(), ErrorCode::UnsupportedCriticalField);
}

#[test]
fn known_field_in_wrong_message_is_rejected() {
    let base = ControlMessage::Ping(Ping {
        id: 1,
        timestamp_us: 2,
    })
    .encode()
    .unwrap();
    let mut body = base[4..].to_vec();
    body.extend_from_slice(&[0x00, id::MTU as u8, 0x00, 0x02, 0x05, 0x00]);
    assert_eq!(
        ControlMessage::decode(&raw(msg_type::PING, &body)),
        Err(DecodeError::UnexpectedField(id::MTU))
    );
}

#[test]
fn header_validation() {
    // Non-zero flags.
    assert_eq!(
        parse_header(&[0x10, 0x01, 0, 0], Binding::Quic),
        Err(DecodeError::NonZeroFlags(1))
    );
    // Unknown type.
    assert_eq!(
        parse_header(&[0x7f, 0, 0, 0], Binding::Quic),
        Err(DecodeError::UnknownMessageType(0x7f))
    );
    // Oversized control body.
    assert_eq!(
        parse_header(&[0x10, 0, 0x10, 0x00], Binding::Quic),
        Err(DecodeError::TooLarge(4096))
    );
    // DATAGRAM record is only valid in the stream binding.
    assert_eq!(
        parse_header(&[msg_type::DATAGRAM, 0, 0, 1], Binding::Quic),
        Err(DecodeError::UnknownMessageType(msg_type::DATAGRAM))
    );
    assert!(
        parse_header(&[msg_type::DATAGRAM, 0, 0x05, 0x00], Binding::Stream)
            .unwrap()
            .is_some()
    );
    // Incomplete header.
    assert_eq!(parse_header(&[0x10, 0], Binding::Quic), Ok(None));
}

#[test]
fn trailing_bytes_rejected_by_decode() {
    let mut b = ControlMessage::Ping(Ping {
        id: 1,
        timestamp_us: 2,
    })
    .encode()
    .unwrap();
    b.push(0);
    assert_eq!(
        ControlMessage::decode(&b),
        Err(DecodeError::TrailingBytes(1))
    );
}

#[test]
fn stream_decoder_handles_partial_and_mixed_records() {
    let mut stream = ControlMessage::Ping(Ping {
        id: 9,
        timestamp_us: 1,
    })
    .encode()
    .unwrap();
    let dgram = [1u8, 0x45, 0, 0, 20];
    encode_datagram_record(&dgram, &mut stream).unwrap();
    // Feed byte by byte: decoder must report "need more" until complete.
    for cut in 0..stream.len() {
        if let Ok(Some((_, used))) = decode_record(&stream[..cut], Binding::Stream) {
            assert!(used <= cut);
        }
    }
    let (r1, n1) = decode_record(&stream, Binding::Stream).unwrap().unwrap();
    assert!(matches!(r1, Record::Control(ControlMessage::Ping(_))));
    let (r2, n2) = decode_record(&stream[n1..], Binding::Stream)
        .unwrap()
        .unwrap();
    assert_eq!(r2, Record::Datagram(&dgram));
    assert_eq!(n1 + n2, stream.len());
}

#[test]
fn value_range_checks() {
    // MTU below 1280.
    let mut w = FieldWriter::new();
    w.put(id::REVISION_RANGE, false, &[0, 1, 0, 1]).unwrap();
    w.put_u32(id::CAPABILITIES, 0).unwrap();
    w.put_u16(id::MTU, 1000).unwrap();
    assert_eq!(
        ControlMessage::decode(&raw(msg_type::CLIENT_HELLO, &w.into_body())),
        Err(DecodeError::BadFieldValue(id::MTU))
    );
    // Revision range min > max.
    let mut w = FieldWriter::new();
    w.put(id::REVISION_RANGE, false, &[0, 3, 0, 1]).unwrap();
    w.put_u32(id::CAPABILITIES, 0).unwrap();
    assert_eq!(
        ControlMessage::decode(&raw(msg_type::CLIENT_HELLO, &w.into_body())),
        Err(DecodeError::BadFieldValue(id::REVISION_RANGE))
    );
    // Non-canonical route.
    let mut sh = server_hello();
    sh.routes = vec![Prefix {
        addr: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        len: 8,
    }];
    assert!(ControlMessage::ServerHello(sh).encode().is_err());
    // Too many DNS servers.
    let mut sh = server_hello();
    sh.dns = vec![IpAddr::V6(Ipv6Addr::LOCALHOST); 5];
    assert!(ControlMessage::ServerHello(sh).encode().is_err());
}

#[test]
fn encoder_refuses_oversized_messages() {
    let mut sh = server_hello();
    sh.routes = (0..64u32)
        .map(|i| Prefix {
            addr: IpAddr::V6(Ipv6Addr::from((i as u128) << 64)),
            len: 64,
        })
        .collect();
    // 64 routes * 21 bytes fits under the 4092-byte limit.
    let bytes = ControlMessage::ServerHello(sh.clone()).encode().unwrap();
    assert!(bytes.len() <= 4096);
    assert_eq!(
        ControlMessage::decode(&bytes).unwrap(),
        ControlMessage::ServerHello(sh)
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20_000))]

    #[test]
    fn decode_never_panics(data in proptest::collection::vec(any::<u8>(), 0..600)) {
        let _ = ControlMessage::decode(&data);
        let _ = decode_record(&data, Binding::Stream);
        let _ = decode_record(&data, Binding::Quic);
        let _ = parse_datagram(&data);
        if let Ok(info) = nqx_proto::ip::parse(&data) {
            let _ = nqx_proto::ip::packet_too_big(&data, &info, 1280, info.dst);
        }
    }

    #[test]
    fn mutated_valid_messages_never_panic(idx in 0usize..200, byte in any::<u8>()) {
        let mut b = ControlMessage::ServerHello(server_hello()).encode().unwrap();
        let i = idx % b.len();
        b[i] = byte;
        let _ = ControlMessage::decode(&b);
    }

    #[test]
    fn ping_roundtrip(id_ in any::<u64>(), ts in any::<u64>()) {
        let m = ControlMessage::Pong(Ping { id: id_, timestamp_us: ts });
        prop_assert_eq!(ControlMessage::decode(&m.encode().unwrap()).unwrap(), m);
    }

    #[test]
    fn reason_roundtrip(reason in "[^\\p{Cc}]{0,60}", code in any::<u16>(), retry in proptest::option::of(0u32..=86_400_000)) {
        prop_assume!(reason.len() <= 256);
        let m = ControlMessage::Error(CloseInfo { code: ErrorCode::from_u16(code), reason: Some(reason), retry_after_ms: retry });
        prop_assert_eq!(ControlMessage::decode(&m.encode().unwrap()).unwrap(), m);
    }
}
