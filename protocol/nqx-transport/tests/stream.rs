//! NQX over TLS/TCP (stream binding) end-to-end tests.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use nqx_proto::{ErrorCode, RetryClass};
use nqx_transport::packet_io::mem::{self, MemTunHandle};
use nqx_transport::*;
use tokio::time::timeout;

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
    server: NqxServer<mem::MemTun>,
    pin: KeyPin,
    tun: MemTunHandle,
    registry: Arc<MapRegistry>,
    tcp: SocketAddr,
    udp: SocketAddr,
}

async fn lab(max_sessions: usize) -> Lab {
    let settings = ServerSettings {
        listen: "127.0.0.1:0".parse().unwrap(),
        tcp_listen: Some("127.0.0.1:0".parse().unwrap()),
        max_sessions,
        ..Default::default()
    };
    let id = Identity::generate().unwrap();
    let registry = Arc::new(MapRegistry::default());
    let (t, tun) = mem::pair(256);
    let server = NqxServer::bind(settings, &id, registry.clone(), Arc::new(t)).unwrap();
    let tcp = server.local_tcp_addr().unwrap();
    let udp = server.local_addr().unwrap();
    let s = server.clone();
    tokio::spawn(async move { s.run().await });
    Lab {
        server,
        pin: id.pin(),
        tun,
        registry,
        tcp,
        udp,
    }
}

fn allow(l: &Lab, id: &Identity, dev: &str, octet: u8) {
    l.registry.0.write().unwrap().insert(
        id.pin(),
        AuthDecision::Allow(DeviceGrant {
            device_id: dev.into(),
            ipv4: Some(Ipv4Addr::new(10, 67, 0, octet)),
            ipv6: None,
        }),
    );
}

fn settings(l: &Lab) -> ClientSettings {
    let mut c = ClientSettings::new(l.tcp, vec![l.pin]);
    c.want_ipv6 = false;
    c.connect_timeout = Duration::from_secs(3);
    c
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

#[tokio::test]
async fn stream_packets_flow_and_ping() {
    let mut l = lab(16).await;
    let id = Identity::generate().unwrap();
    allow(&l, &id, "phone", 20);
    let sess = connect_any(Binding::Tls, &settings(&l), &id, None)
        .await
        .unwrap();
    assert_eq!(
        sess.server_hello().ipv4,
        Some((Ipv4Addr::new(10, 67, 0, 20), 16))
    );
    let (t, mut h) = mem::pair(64);
    let s2 = sess.clone();
    tokio::spawn(async move { s2.run(Arc::new(t)).await });
    // Many packets in a burst exercise write batching.
    for i in 0..200u8 {
        h.inject
            .send(v4([10, 67, 0, 20], [1, 1, 1, 1], &[i; 100]))
            .await
            .unwrap();
    }
    for i in 0..200u8 {
        let got = timeout(Duration::from_secs(3), l.tun.delivered.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got[20], i, "order preserved over TCP");
    }
    let down = v4([1, 1, 1, 1], [10, 67, 0, 20], b"down");
    l.tun.inject.send(down.clone()).await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(3), h.delivered.recv())
            .await
            .unwrap()
            .unwrap(),
        down
    );
    assert!(sess.ping(Duration::from_secs(2)).await.is_some());
    assert_eq!(l.server.sessions()[0].rx_packets, 200);
}

#[tokio::test]
async fn stream_rejections_and_pin_mismatch() {
    let l = lab(1).await;
    let stranger = Identity::generate().unwrap();
    let e = connect_any(Binding::Tls, &settings(&l), &stranger, None)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(
            e,
            ConnectError::Rejected {
                code: ErrorCode::AuthFailed,
                ..
            }
        ),
        "{e:?}"
    );

    let a = Identity::generate().unwrap();
    allow(&l, &a, "a", 21);
    let mut bad = settings(&l);
    bad.server_pins = vec![Identity::generate().unwrap().pin()];
    let e = connect_any(Binding::Tls, &bad, &a, None)
        .await
        .err()
        .unwrap();
    assert!(matches!(e, ConnectError::PinMismatch), "{e:?}");

    let _first = connect_any(Binding::Tls, &settings(&l), &a, None)
        .await
        .unwrap();
    let b = Identity::generate().unwrap();
    allow(&l, &b, "b", 22);
    let e = connect_any(Binding::Tls, &settings(&l), &b, None)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(
            e,
            ConnectError::Rejected {
                code: ErrorCode::ServerFull,
                retry_after: Some(_),
                ..
            }
        ),
        "{e:?}"
    );
}

#[tokio::test]
async fn stream_kick_and_takeover_across_bindings() {
    let l = lab(16).await;
    let id = Identity::generate().unwrap();
    allow(&l, &id, "phone", 23);
    // Session over TLS, then the same device connects over QUIC: takeover.
    let tls_sess = connect_any(Binding::Tls, &settings(&l), &id, None)
        .await
        .unwrap();
    let (t, _h) = mem::pair(8);
    let s2 = tls_sess.clone();
    let run = tokio::spawn(async move { s2.run(Arc::new(t)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut qs = settings(&l);
    qs.server = l.udp;
    let quic = connect_any(Binding::Quic, &qs, &id, None).await.unwrap();
    let end = timeout(Duration::from_secs(3), run).await.unwrap().unwrap();
    assert!(
        matches!(
            end,
            SessionEnd::Closed {
                code: ErrorCode::SessionReplaced,
                ..
            }
        ),
        "{end:?}"
    );
    // Kick the QUIC session.
    let (t, _h) = mem::pair(8);
    let q2 = quic.clone();
    let run = tokio::spawn(async move { q2.run(Arc::new(t)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(l
        .server
        .kick_device("phone", ErrorCode::DeviceRevoked, "revoked"));
    let end = timeout(Duration::from_secs(3), run).await.unwrap().unwrap();
    assert!(
        matches!(
            end,
            SessionEnd::Closed {
                code: ErrorCode::DeviceRevoked,
                ..
            }
        ),
        "{end:?}"
    );
}

#[tokio::test]
async fn suspended_device_is_refused_on_both_bindings_and_resumes() {
    let l = lab(8).await;
    let id = Identity::generate().unwrap();
    allow(&l, &id, "phone", 31);
    // A live session is closed with SUBSCRIPTION_INACTIVE when the device is
    // suspended (the node kicks it after applying the new state).
    let sess = connect_any(Binding::Tls, &settings(&l), &id, None)
        .await
        .unwrap();
    let (t, _h) = mem::pair(8);
    let s2 = sess.clone();
    let run = tokio::spawn(async move { s2.run(Arc::new(t)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    l.registry
        .0
        .write()
        .unwrap()
        .insert(id.pin(), AuthDecision::Suspended);
    assert!(l
        .server
        .kick_device("phone", ErrorCode::SubscriptionInactive, SUSPENDED_REASON));
    let end = timeout(Duration::from_secs(3), run).await.unwrap().unwrap();
    assert!(
        matches!(
            &end,
            SessionEnd::Closed {
                code: ErrorCode::SubscriptionInactive,
                reason,
            } if reason == SUSPENDED_REASON
        ),
        "{end:?}"
    );
    assert_eq!(end.retry_class(), RetryClass::Permanent);

    // New handshakes are refused with the same code on both bindings.
    for (binding, addr) in [(Binding::Tls, l.tcp), (Binding::Quic, l.udp)] {
        let mut cs = settings(&l);
        cs.server = addr;
        let e = connect_any(binding, &cs, &id, None).await.err().unwrap();
        assert!(
            matches!(
                e,
                ConnectError::Rejected {
                    code: ErrorCode::SubscriptionInactive,
                    ..
                }
            ),
            "{binding:?}: {e:?}"
        );
        assert_eq!(e.kind(), "SUBSCRIPTION_INACTIVE");
        assert_eq!(e.retry_class(), RetryClass::Permanent);
    }
    assert_eq!(
        l.server
            .metrics()
            .auth_suspended
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    assert_eq!(l.server.session_count(), 0);

    // Resume: the same key (no reissue) is accepted again on both bindings.
    allow(&l, &id, "phone", 31);
    let tls = connect_any(Binding::Tls, &settings(&l), &id, None)
        .await
        .unwrap();
    drop(tls);
    let mut qs = settings(&l);
    qs.server = l.udp;
    connect_any(Binding::Quic, &qs, &id, None).await.unwrap();
}

#[tokio::test]
async fn stream_refused_port_is_classified() {
    // Nothing listens on this port.
    let sock = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    drop(sock);
    let mut cs = ClientSettings::new(addr, vec![Identity::generate().unwrap().pin()]);
    cs.connect_timeout = Duration::from_secs(2);
    let e = connect_any(Binding::Tls, &cs, &Identity::generate().unwrap(), None)
        .await
        .err()
        .unwrap();
    assert!(matches!(e, ConnectError::Refused), "{e:?}");
}

#[tokio::test]
async fn stream_server_shutdown() {
    let l = lab(16).await;
    let id = Identity::generate().unwrap();
    allow(&l, &id, "phone", 24);
    let sess = connect_any(Binding::Tls, &settings(&l), &id, None)
        .await
        .unwrap();
    let (t, _h) = mem::pair(8);
    let s2 = sess.clone();
    let run = tokio::spawn(async move { s2.run(Arc::new(t)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    l.server.shutdown(Duration::from_secs(1)).await;
    let end = timeout(Duration::from_secs(3), run).await.unwrap().unwrap();
    assert!(
        matches!(
            end,
            SessionEnd::Closed {
                code: ErrorCode::ServerShutdown,
                ..
            }
        ),
        "{end:?}"
    );
}

/// The platform hook (Android: VpnService.protect) sees every client socket
/// on both bindings, and a rejecting hook stops the attempt.
#[tokio::test]
async fn socket_hook_called_for_both_bindings() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let l = lab(16).await;
    let id = Identity::generate().unwrap();
    allow(&l, &id, "phone", 21);
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = calls.clone();
    let hook = SocketHook(Arc::new(move |fd| {
        assert!(fd >= 0);
        c2.fetch_add(1, Ordering::SeqCst);
        true
    }));
    let mut s = settings(&l);
    s.socket_hook = Some(hook.clone());
    let tls = connect_any(Binding::Tls, &s, &id, None).await.unwrap();
    tls.close().await;
    s.server = l.udp;
    let quic = connect_any(Binding::Quic, &s, &id, None).await.unwrap();
    quic.close().await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    s.socket_hook = Some(SocketHook(Arc::new(|_| false)));
    for (b, addr) in [(Binding::Tls, l.tcp), (Binding::Quic, l.udp)] {
        s.server = addr;
        let err = connect_any(b, &s, &id, None).await.err().expect("rejected");
        assert_eq!(err.kind(), "network", "{b:?}: {err}");
    }
}
