//! Writes valid sample messages as fuzzing seeds:
//! `cargo run -p nqx-proto --example gen_corpus -- protocol/fuzz/corpus`
use std::net::Ipv4Addr;
use std::path::PathBuf;

use nqx_proto::*;

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).expect("usage: gen_corpus <dir>"));
    let hello = ControlMessage::ClientHello(ClientHello {
        revision_min: 1,
        revision_max: 1,
        capabilities: Capabilities(3),
        requested_mtu: Some(1380),
        software: Some("seed".into()),
        platform: Some(Platform::ANDROID),
    });
    let server = ControlMessage::ServerHello(ServerHello {
        revision: 1,
        session_id: [1; 16],
        capabilities: Capabilities(3),
        mtu: 1280,
        keepalive_ms: 20000,
        idle_timeout_ms: 60000,
        ipv4: Some((Ipv4Addr::new(10, 67, 0, 2), 16)),
        ipv6: Some(("fd00::2".parse().unwrap(), 64)),
        dns: vec!["1.1.1.1".parse().unwrap()],
        routes: vec![Prefix {
            addr: "10.0.0.0".parse().unwrap(),
            len: 8,
        }],
        egress_ips: vec!["192.0.2.1".parse().unwrap()],
        session_lifetime_s: Some(3600),
        software: Some("seed".into()),
    });
    let err = ControlMessage::Error(CloseInfo {
        code: ErrorCode::RateLimited,
        reason: Some("x".into()),
        retry_after_ms: Some(1000),
    });
    let ping = ControlMessage::Ping(Ping {
        id: 1,
        timestamp_us: 2,
    });
    let msgs = [
        ("client_hello", hello),
        ("server_hello", server),
        ("error", err),
        ("ping", ping),
    ];
    let mut stream = Vec::new();
    for t in ["control_message", "stream_records", "ip_packet"] {
        std::fs::create_dir_all(dir.join(t)).unwrap();
    }
    for (name, m) in &msgs {
        let b = m.encode().unwrap();
        stream.extend_from_slice(&b);
        std::fs::write(dir.join("control_message").join(name), &b).unwrap();
    }
    encode_datagram_record(&[1, 0x45, 0, 0, 5, 0], &mut stream).unwrap();
    std::fs::write(dir.join("stream_records").join("mixed"), &stream).unwrap();
    // IPv4/UDP and IPv6/UDP packets prefixed with the datagram type byte stripped.
    let mut v4 = vec![
        0x45, 0, 0, 28, 0, 0, 0x40, 0, 64, 17, 0, 0, 10, 67, 0, 2, 1, 1, 1, 1,
    ];
    v4.extend_from_slice(&[0, 53, 0, 53, 0, 8, 0, 0]);
    std::fs::write(dir.join("ip_packet").join("v4"), &v4).unwrap();
    let mut v6 = vec![0x60, 0, 0, 0, 0, 8, 17, 64];
    v6.extend_from_slice(&[0xfd; 16]);
    v6.extend_from_slice(&[0x20; 16]);
    v6.extend_from_slice(&[0, 53, 0, 53, 0, 8, 0, 0]);
    std::fs::write(dir.join("ip_packet").join("v6"), &v6).unwrap();
}
