//! The Android bridge against a real NQX server on loopback. A Unix datagram
//! socketpair stands in for the VpnService TUN descriptor.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use nqx_transport::packet_io::mem::{self, MemTunHandle};
use nqx_transport::*;
use nyqorix_android::bridge::{self, Protect, Tunnel};

#[derive(Default)]
struct MapRegistry(RwLock<HashMap<KeyPin, AuthDecision>>);
impl DeviceRegistry for MapRegistry {
    fn authorize(&self, pin: &KeyPin) -> AuthDecision {
        self.0
            .read()
            .unwrap()
            .get(pin)
            .cloned()
            .unwrap_or(AuthDecision::Unknown)
    }
}

struct Lab {
    pin: KeyPin,
    tun: MemTunHandle,
    registry: Arc<MapRegistry>,
    tcp: SocketAddr,
    udp: SocketAddr,
}

fn lab() -> Lab {
    // The server runs on the bridge's own runtime, like a remote host would.
    let rt = bridge::runtime();
    let _g = rt.enter();
    let settings = ServerSettings {
        listen: "127.0.0.1:0".parse().unwrap(),
        tcp_listen: Some("127.0.0.1:0".parse().unwrap()),
        ..Default::default()
    };
    let id = Identity::generate().unwrap();
    let registry = Arc::new(MapRegistry::default());
    let (t, tun) = mem::pair(64);
    let server = NqxServer::bind(settings, &id, registry.clone(), Arc::new(t)).unwrap();
    let (tcp, udp) = (
        server.local_tcp_addr().unwrap(),
        server.local_addr().unwrap(),
    );
    rt.spawn(async move { server.run().await });
    Lab {
        pin: id.pin(),
        tun,
        registry,
        tcp,
        udp,
    }
}

fn device(l: &Lab, octet: u8) -> String {
    let seed = [octet; 32];
    let id = Identity::from_seed(&seed, "nyqorix-device").unwrap();
    l.registry.0.write().unwrap().insert(
        id.pin(),
        AuthDecision::Allow(DeviceGrant {
            device_id: format!("dev{octet}"),
            ipv4: Some(Ipv4Addr::new(10, 67, 0, octet)),
            ipv6: None,
        }),
    );
    base64::engine::general_purpose::STANDARD.encode(seed)
}

fn config(addr: SocketAddr, binding: &str, pin: &KeyPin, seed: &str) -> String {
    serde_json::json!({
        "host": addr.ip().to_string(), "port": addr.port(), "binding": binding,
        "pins": [pin.to_hex()], "seed": seed, "mtu": 1380, "want_ipv6": false,
        "some_future_field": 1
    })
    .to_string()
}

fn counting_protect() -> (Protect, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    (
        Arc::new(move |_fd| {
            n2.fetch_add(1, Ordering::SeqCst);
            true
        }),
        n,
    )
}

fn wait_state(t: &Tunnel, want: &str) -> bridge::Status {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let st = t.status();
        if st.state == want || Instant::now() > deadline {
            return st;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn v4(src: [u8; 4], dst: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = 20 + payload.len();
    let mut p = vec![0x45, 0, 0, 0, 0, 0, 0x40, 0, 64, 253, 0, 0];
    p[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    p.extend_from_slice(&src);
    p.extend_from_slice(&dst);
    p.extend_from_slice(payload);
    p
}

#[test]
fn full_session_over_both_bindings() {
    let mut l = lab();
    for (i, (binding, addr)) in [("quic", l.udp), ("tls", l.tcp)].into_iter().enumerate() {
        let octet = 30 + i as u8;
        let seed = device(&l, octet);
        let (protect, calls) = counting_protect();
        let t = Tunnel::start(&config(addr, binding, &l.pin, &seed), protect);
        let st = wait_state(&t, "connected");
        assert_eq!(st.state, "connected", "{binding}: {st:?}");

        assert!(
            st.ipv4
                .as_deref()
                .unwrap()
                .starts_with(&format!("10.67.0.{octet}/")),
            "{st:?}"
        );
        assert!(st.ipv6.is_none());
        assert!(st.mtu.unwrap() >= 1280);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "{binding}: socket protected once"
        );

        // Hand over a "TUN" descriptor and move packets both ways.
        let (ours, theirs) = UnixDatagram::pair().unwrap();
        assert!(t.attach_tun(OwnedFd::from(theirs).into_raw_fd()));
        let up = v4([10, 67, 0, octet], [1, 1, 1, 1], b"up");
        ours.send(&up).unwrap();
        let got = bridge::runtime()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(3), l.tun.delivered.recv()).await
            })
            .unwrap()
            .unwrap();
        assert_eq!(got, up);
        let down = v4([1, 1, 1, 1], [10, 67, 0, octet], b"down");
        bridge::runtime()
            .block_on(l.tun.inject.send(down.clone()))
            .unwrap();
        ours.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut buf = [0u8; 2048];
        let n = ours.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], &down[..]);
        // Counters are updated right after the packet is handed over, so
        // allow a moment before reading them.
        let deadline = Instant::now() + Duration::from_secs(3);
        let st = loop {
            let st = t.status();
            if (st.rx > 0 && st.tx > 0) || Instant::now() > deadline {
                break st;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(st.rx > 0 && st.tx > 0, "{st:?}");
        assert_eq!(t.rebind(), binding == "quic", "only QUIC migrates");

        t.stop();
        assert_eq!(t.status().state, "closed");
    }
}

#[test]
fn failures_are_explained() {
    let l = lab();
    let seed = device(&l, 40);
    let (protect, _) = counting_protect();

    // Wrong server key pin.
    let other = Identity::generate().unwrap().pin();
    let t = Tunnel::start(&config(l.udp, "quic", &other, &seed), protect.clone());
    let st = wait_state(&t, "failed");
    assert_eq!(st.kind.as_deref(), Some("pin_mismatch"), "{st:?}");

    // Unknown device.
    let unknown = base64::engine::general_purpose::STANDARD.encode([99u8; 32]);
    let t = Tunnel::start(&config(l.tcp, "tls", &l.pin, &unknown), protect.clone());
    let st = wait_state(&t, "failed");
    assert_eq!(st.kind.as_deref(), Some("AUTH_FAILED"), "{st:?}");

    // Suspended device (subscription not active): the app gets the NQX code
    // name, which `FailureKind.fromIdentifier` maps to SUBSCRIPTION_INACTIVE.
    let suspended = [41u8; 32];
    let sid = Identity::from_seed(&suspended, "nyqorix-device").unwrap();
    l.registry
        .0
        .write()
        .unwrap()
        .insert(sid.pin(), AuthDecision::Suspended);
    let sseed = base64::engine::general_purpose::STANDARD.encode(suspended);
    for addr_binding in [(l.udp, "quic"), (l.tcp, "tls")] {
        let t = Tunnel::start(
            &config(addr_binding.0, addr_binding.1, &l.pin, &sseed),
            protect.clone(),
        );
        let st = wait_state(&t, "failed");
        assert_eq!(st.kind.as_deref(), Some("SUBSCRIPTION_INACTIVE"), "{st:?}");
    }

    // Bad configuration never reaches the network, and the seed is not echoed.
    let t = Tunnel::start(
        r#"{"host":"x","port":1,"binding":"carrier-pigeon","pins":[],"seed":"c2VjcmV0"}"#,
        protect.clone(),
    );
    let st = t.status();
    assert_eq!((st.state, st.kind.as_deref()), ("failed", Some("config")));
    assert!(!t.status_json().contains("c2VjcmV0"));

    // Unprotectable socket: the attempt stops instead of leaking into the tunnel.
    let refuse: Protect = Arc::new(|_| false);
    let t = Tunnel::start(&config(l.udp, "quic", &l.pin, &seed), refuse);
    let st = wait_state(&t, "failed");
    assert_eq!(st.kind.as_deref(), Some("network"), "{st:?}");
}

#[test]
fn probe_measures_rtt() {
    let l = lab();
    let seed = device(&l, 50);
    let (protect, calls) = counting_protect();
    for (b, a) in [("quic", l.udp), ("tls", l.tcp)] {
        let r = bridge::probe(&config(a, b, &l.pin, &seed), protect.clone());
        assert_eq!(r.outcome, "ok", "{b}: {r:?}");
        assert!(r.rtt_ms.unwrap() >= 0.0);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    // Closed port: refused/timeout, reported as a failure kind.
    let closed: SocketAddr = "127.0.0.1:9".parse().unwrap();
    let r = bridge::probe(&config(closed, "tls", &l.pin, &seed), protect);
    assert_eq!(r.outcome, "failed");
    assert!(r.kind.is_some());
}
