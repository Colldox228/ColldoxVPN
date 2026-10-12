//! Writes profile test vectors shared with the Android implementation:
//! `cargo run -p nyqorix-common --example gen_profile_vectors -- tests/vectors/profile`
//! Keys are deterministic test values (never real keys).

use std::path::PathBuf;

use nyqorix_common::profile::{NqxEndpoint, Policy, Profile, ServerEntry, WgEndpoint};
use nyqorix_common::{Key32, Secret32, TransportKind};

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).expect("output dir"));
    std::fs::create_dir_all(&dir).unwrap();
    let p = Profile {
        v: 1,
        provider: "Nyqorix VPN".into(),
        device_id: "4f8e2a8e-0d3c-4bd3-9a51-1f0c3e9c2b10".into(),
        device_name: "Телефон Ани".into(),
        issued_at: 1_760_000_000,
        wg_private_key: Secret32::new([0x11; 32]),
        wg_preshared_key: Secret32::new([0x22; 32]),
        nqx_key_seed: Secret32::new([0x33; 32]),
        wg_probe_key: Some(Secret32::new([0x66; 32])),
        dns: vec![
            "1.1.1.1".parse().unwrap(),
            "2606:4700:4700::1111".parse().unwrap(),
        ],
        servers: vec![
            ServerEntry {
                id: "fra-1".into(),
                name: "Frankfurt".into(),
                country: Some("DE".into()),
                host: "203.0.113.10".into(),
                egress_ips: vec!["203.0.113.10".parse().unwrap()],
                wg: Some(WgEndpoint {
                    port: 51820,
                    public_key: Key32([0x44; 32]),
                    alt_ports: vec![4500],
                    ipv4: Some("10.66.0.5/32".parse().unwrap()),
                    ipv6: Some("fd42:a37b:91c0:1::5/128".parse().unwrap()),
                    mtu: 1420,
                    gateway: Some("10.66.0.1".parse().unwrap()),
                }),
                nqx: Some(NqxEndpoint {
                    quic_port: Some(8443),
                    tls_port: Some(8443),
                    pins: vec!["ab".repeat(32)],
                }),
            },
            ServerEntry {
                id: "ams-1".into(),
                name: "Amsterdam".into(),
                country: None,
                host: "vpn2.example.net".into(),
                egress_ips: vec![],
                wg: Some(WgEndpoint {
                    port: 51820,
                    public_key: Key32([0x55; 32]),
                    alt_ports: vec![],
                    ipv4: Some("10.66.0.5/32".parse().unwrap()),
                    ipv6: None,
                    mtu: 1280,
                    gateway: None,
                }),
                nqx: None,
            },
        ],
        policy: Policy {
            allowed_transports: vec![TransportKind::Wireguard, TransportKind::NqxQuic],
            allow_experimental: true,
        },
    };
    p.validate().unwrap();
    std::fs::write(dir.join("valid.json"), p.to_json_pretty()).unwrap();
    std::fs::write(dir.join("valid.link"), p.to_link()).unwrap();
    // Forward compatibility: unknown fields must be ignored.
    let mut future = serde_json::to_value(&p).unwrap();
    future["future_field"] = serde_json::json!({"x": 1});
    future["servers"][0]["future_server_field"] = 7.into();
    let future_text = serde_json::to_string_pretty(&future).unwrap();
    assert_eq!(Profile::from_json(&future_text).unwrap(), p);
    std::fs::write(dir.join("valid-with-unknown-fields.json"), future_text).unwrap();
    // Invalid variants: (file, mutation description) — each must be rejected.
    let mut cases = Vec::new();
    let base = serde_json::to_value(&p).unwrap();
    let mut add = |name: &str, f: &dyn Fn(&mut serde_json::Value)| {
        let mut v = base.clone();
        f(&mut v);
        cases.push(serde_json::json!({ "name": name, "profile": v }));
    };
    add("future version", &|v| v["v"] = 2.into());
    add("bad host", &|v| v["servers"][0]["host"] = "bad host".into());
    add("uppercase pin", &|v| {
        v["servers"][0]["nqx"]["pins"][0] = "AB".repeat(32).into()
    });
    add("duplicate server id", &|v| {
        v["servers"][1]["id"] = "fra-1".into()
    });
    add("no servers", &|v| v["servers"] = serde_json::json!([]));
    add("short key", &|v| v["wg_private_key"] = "AAAA".into());
    add("mtu too small", &|v| {
        v["servers"][0]["wg"]["mtu"] = 1000.into()
    });
    add("server without transports", &|v| {
        v["servers"][1]["wg"] = serde_json::Value::Null;
    });
    add("bad country", &|v| {
        v["servers"][0]["country"] = "Germany".into()
    });
    add("too many dns", &|v| {
        v["dns"] = serde_json::json!(["1.1.1.1", "1.1.1.2", "1.1.1.3", "1.1.1.4", "1.1.1.5"])
    });
    for c in &cases {
        let text = serde_json::to_string(&c["profile"]).unwrap();
        assert!(
            Profile::from_json(&text).is_err(),
            "Rust must reject: {}",
            c["name"]
        );
    }
    std::fs::write(
        dir.join("invalid.json"),
        serde_json::to_string_pretty(&serde_json::json!({ "cases": cases })).unwrap(),
    )
    .unwrap();
    println!("wrote vectors to {}", dir.display());
}
