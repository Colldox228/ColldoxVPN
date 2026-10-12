//! End-to-end session tests over real UDP sockets on loopback with in-memory
//! TUN devices. No privileges required.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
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

impl MapRegistry {
    fn allow(&self, id: &Identity, device: &str, last_octet: u8) {
        self.0.write().unwrap().insert(
            id.pin(),
            AuthDecision::Allow(DeviceGrant {
                device_id: device.into(),
                ipv4: Some(Ipv4Addr::new(10, 67, 0, last_octet)),
                ipv6: Some(format!("fd42:a37b:91c0:2::{last_octet:x}").parse().unwrap()),
            }),
        );
    }
}

struct Lab {
    server: NqxServer<mem::MemTun>,
    server_id: Identity,
    server_tun: MemTunHandle,
    registry: Arc<MapRegistry>,
    addr: SocketAddr,
}

fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("nqx_transport=debug")
        .with_test_writer()
        .try_init();
}

async fn lab_with(mut settings: ServerSettings) -> Lab {
    init_tracing();
    settings.listen = "127.0.0.1:0".parse().unwrap();
    settings.gateway_v4 = Some(Ipv4Addr::new(10, 67, 0, 1));
    settings.dns = vec!["10.67.0.1".parse().unwrap()];
    let server_id = Identity::generate().unwrap();
    let registry = Arc::new(MapRegistry::default());
    let (tun, server_tun) = mem::pair(1024);
    let server = NqxServer::bind(settings, &server_id, registry.clone(), Arc::new(tun)).unwrap();
    let addr = server.local_addr().unwrap();
    let s = server.clone();
    tokio::spawn(async move { s.run().await });
    Lab {
        server,
        server_id,
        server_tun,
        registry,
        addr,
    }
}

async fn lab() -> Lab {
    lab_with(ServerSettings::default()).await
}

fn client_settings(lab: &Lab) -> ClientSettings {
    let mut c = ClientSettings::new(lab.addr, vec![lab.server_id.pin()]);
    c.connect_timeout = Duration::from_secs(3);
    c
}

/// Minimal IPv4/UDP packet.
fn v4_packet(src: Ipv4Addr, dst: Ipv4Addr, payload: &[u8]) -> Vec<u8> {
    let total = 28 + payload.len();
    let mut p = vec![0x45, 0, 0, 0, 0, 0, 0x40, 0, 64, 17, 0, 0];
    p[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    p.extend_from_slice(&src.octets());
    p.extend_from_slice(&dst.octets());
    let cs = nqx_proto::ip::checksum(&[&p[..20]]);
    p[10..12].copy_from_slice(&cs.to_be_bytes());
    p.extend_from_slice(&[0x13, 0x88, 0x13, 0x88]);
    p.extend_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
    p.extend_from_slice(&[0, 0]);
    p.extend_from_slice(payload);
    p
}

#[tokio::test]
async fn packets_flow_both_ways() {
    let mut lab = lab().await;
    let id = Identity::generate().unwrap();
    lab.registry.allow(&id, "phone", 5);
    let sess = connect(&client_settings(&lab), &id, None).await.unwrap();
    let hello = sess.server_hello().clone();
    assert_eq!(hello.ipv4, Some((Ipv4Addr::new(10, 67, 0, 5), 16)));
    assert!(hello.ipv6.is_some());
    assert_eq!(hello.dns, vec!["10.67.0.1".parse::<IpAddr>().unwrap()]);
    assert!(hello.mtu >= 1280);

    let (ctun, mut chandle) = mem::pair(64);
    let s2 = sess.clone();
    let run = tokio::spawn(async move { s2.run(Arc::new(ctun)).await });

    // Client → server.
    let up = v4_packet(
        Ipv4Addr::new(10, 67, 0, 5),
        Ipv4Addr::new(1, 1, 1, 1),
        b"hello upstream",
    );
    chandle.inject.send(up.clone()).await.unwrap();
    let got = timeout(Duration::from_secs(3), lab.server_tun.delivered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, up);

    // Server → client.
    let down = v4_packet(
        Ipv4Addr::new(1, 1, 1, 1),
        Ipv4Addr::new(10, 67, 0, 5),
        b"hello downstream",
    );
    lab.server_tun.inject.send(down.clone()).await.unwrap();
    let got = timeout(Duration::from_secs(3), chandle.delivered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, down);

    // RTT via PING (control stream) and ECHO (datagrams, full size).
    let rtt = sess.ping(Duration::from_secs(2)).await.expect("pong");
    assert!(rtt < Duration::from_secs(1));
    let mtu = usize::from(sess.server_hello().mtu);
    assert!(
        sess.echo(1 + mtu, Duration::from_secs(2)).await.is_some(),
        "full-size echo"
    );

    let sessions = lab.server.sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].device_id, "phone");
    assert_eq!(sessions[0].rx_packets, 1);
    assert_eq!(sessions[0].tx_packets, 1);

    sess.close().await;
    let end = timeout(Duration::from_secs(3), run).await.unwrap().unwrap();
    assert_eq!(end, SessionEnd::Local);
    // Server forgets the session.
    for _ in 0..50 {
        if lab.server.session_count() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(lab.server.session_count(), 0);
}

#[tokio::test]
async fn spoofed_source_is_dropped() {
    let mut lab = lab().await;
    let id = Identity::generate().unwrap();
    lab.registry.allow(&id, "laptop", 6);
    let sess = connect(&client_settings(&lab), &id, None).await.unwrap();
    let (ctun, chandle) = mem::pair(64);
    let s2 = sess.clone();
    tokio::spawn(async move { s2.run(Arc::new(ctun)).await });

    // Source address of another device.
    let spoof = v4_packet(
        Ipv4Addr::new(10, 67, 0, 99),
        Ipv4Addr::new(1, 1, 1, 1),
        b"x",
    );
    chandle.inject.send(spoof).await.unwrap();
    let legit = v4_packet(Ipv4Addr::new(10, 67, 0, 6), Ipv4Addr::new(1, 1, 1, 1), b"y");
    chandle.inject.send(legit.clone()).await.unwrap();
    let got = timeout(Duration::from_secs(3), lab.server_tun.delivered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, legit, "only the legitimate packet reaches the TUN");
    assert_eq!(
        lab.server
            .metrics()
            .drop_spoofed
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[tokio::test]
async fn unknown_and_revoked_devices_are_rejected_with_codes() {
    let lab = lab().await;
    let stranger = Identity::generate().unwrap();
    let err = connect(&client_settings(&lab), &stranger, None)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(
            err,
            ConnectError::Rejected {
                code: ErrorCode::AuthFailed,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(err.retry_class(), RetryClass::Permanent);

    let revoked = Identity::generate().unwrap();
    lab.registry
        .0
        .write()
        .unwrap()
        .insert(revoked.pin(), AuthDecision::Revoked);
    let err = connect(&client_settings(&lab), &revoked, None)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(
            err,
            ConnectError::Rejected {
                code: ErrorCode::DeviceRevoked,
                ..
            }
        ),
        "{err:?}"
    );
}

#[tokio::test]
async fn wrong_server_pin_is_detected() {
    let lab = lab().await;
    let id = Identity::generate().unwrap();
    lab.registry.allow(&id, "phone", 7);
    let mut cs = client_settings(&lab);
    cs.server_pins = vec![Identity::generate().unwrap().pin()];
    let err = connect(&cs, &id, None).await.err().unwrap();
    assert!(matches!(err, ConnectError::PinMismatch), "{err:?}");
    assert_eq!(err.retry_class(), RetryClass::Permanent);
    // A second pin (key rotation) that matches is accepted.
    cs.server_pins.push(lab.server_id.pin());
    connect(&cs, &id, None).await.unwrap();
}

#[tokio::test]
async fn revocation_kicks_live_session() {
    let lab = lab().await;
    let id = Identity::generate().unwrap();
    lab.registry.allow(&id, "tablet", 8);
    let sess = connect(&client_settings(&lab), &id, None).await.unwrap();
    let (ctun, _h) = mem::pair(8);
    let s2 = sess.clone();
    let run = tokio::spawn(async move { s2.run(Arc::new(ctun)).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    lab.registry
        .0
        .write()
        .unwrap()
        .insert(id.pin(), AuthDecision::Revoked);
    assert!(lab
        .server
        .kick_device("tablet", ErrorCode::DeviceRevoked, "revoked by admin"));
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
    assert_eq!(end.retry_class(), RetryClass::Permanent);
    // Reconnect is refused.
    let err = connect(&client_settings(&lab), &id, None)
        .await
        .err()
        .unwrap();
    assert!(matches!(
        err,
        ConnectError::Rejected {
            code: ErrorCode::DeviceRevoked,
            ..
        }
    ));
}

#[tokio::test]
async fn newer_session_replaces_older_one() {
    let lab = lab().await;
    let id = Identity::generate().unwrap();
    lab.registry.allow(&id, "phone", 9);
    let first = connect(&client_settings(&lab), &id, None).await.unwrap();
    let (t1, _h1) = mem::pair(8);
    let f2 = first.clone();
    let run1 = tokio::spawn(async move { f2.run(Arc::new(t1)).await });
    let second = connect(&client_settings(&lab), &id, None).await.unwrap();
    let end = timeout(Duration::from_secs(3), run1)
        .await
        .unwrap()
        .unwrap();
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
    assert_eq!(lab.server.session_count(), 1);
    // Traffic to the device address now goes to the second session.
    let (t2, mut h2) = mem::pair(8);
    let s2 = second.clone();
    tokio::spawn(async move { s2.run(Arc::new(t2)).await });
    let down = v4_packet(
        Ipv4Addr::new(8, 8, 8, 8),
        Ipv4Addr::new(10, 67, 0, 9),
        b"to second",
    );
    lab.server_tun.inject.send(down.clone()).await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(3), h2.delivered.recv())
            .await
            .unwrap()
            .unwrap(),
        down
    );
}

#[tokio::test]
async fn probe_session_measures_without_tunnel() {
    let lab = lab().await;
    let id = Identity::generate().unwrap();
    lab.registry.allow(&id, "phone", 10);
    let mut cs = client_settings(&lab);
    cs.probe_only = true;
    let sess = connect(&cs, &id, None).await.unwrap();
    assert!(sess.server_hello().ipv4.is_none() && sess.server_hello().ipv6.is_none());
    assert!(sess.server_hello().dns.is_empty());
    let (t, _h) = mem::pair(8);
    let s2 = sess.clone();
    tokio::spawn(async move { s2.run(Arc::new(t)).await });
    for _ in 0..3 {
        assert!(sess.ping(Duration::from_secs(2)).await.is_some());
    }
    assert_eq!(
        lab.server.session_count(),
        0,
        "probe sessions do not occupy the table"
    );
}

#[tokio::test]
async fn server_full_is_transient_with_retry_after() {
    let lab = lab_with(ServerSettings {
        max_sessions: 1,
        ..Default::default()
    })
    .await;
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    lab.registry.allow(&a, "a", 11);
    lab.registry.allow(&b, "b", 12);
    let _sa = connect(&client_settings(&lab), &a, None).await.unwrap();
    let err = connect(&client_settings(&lab), &b, None)
        .await
        .err()
        .unwrap();
    match err {
        ConnectError::Rejected {
            code: ErrorCode::ServerFull,
            retry_after,
            ..
        } => {
            assert_eq!(retry_after, Some(Duration::from_secs(30)));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn graceful_shutdown_notifies_clients() {
    let lab = lab().await;
    let id = Identity::generate().unwrap();
    lab.registry.allow(&id, "phone", 13);
    let sess = connect(&client_settings(&lab), &id, None).await.unwrap();
    let (t, _h) = mem::pair(8);
    let s2 = sess.clone();
    let run = tokio::spawn(async move { s2.run(Arc::new(t)).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    lab.server.shutdown(Duration::from_secs(5)).await;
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
    assert_eq!(end.retry_class(), RetryClass::Transient);
}

#[tokio::test]
async fn handshake_rate_limit_refuses_bursts() {
    let lab = lab_with(ServerSettings {
        handshake_burst: 2,
        handshakes_per_minute: 1,
        ..Default::default()
    })
    .await;
    let id = Identity::generate().unwrap();
    lab.registry.allow(&id, "phone", 14);
    let cs = client_settings(&lab);
    connect(&cs, &id, None).await.unwrap();
    connect(&cs, &id, None).await.unwrap();
    let err = connect(&cs, &id, None).await.err().unwrap();
    assert!(matches!(err, ConnectError::Refused), "{err:?}");
    assert!(
        lab.server
            .metrics()
            .refused_rate_limit
            .load(std::sync::atomic::Ordering::Relaxed)
            >= 1
    );
}

#[tokio::test]
async fn migration_to_new_socket_keeps_session() {
    let mut lab = lab().await;
    let id = Identity::generate().unwrap();
    lab.registry.allow(&id, "phone", 15);
    let sess = connect(&client_settings(&lab), &id, None).await.unwrap();
    let (t, h) = mem::pair(64);
    let s2 = sess.clone();
    tokio::spawn(async move { s2.run(Arc::new(t)).await });
    let before = lab.server.sessions()[0].remote;

    let new_sock = nqx_transport::net::bind_udp("127.0.0.1:0".parse().unwrap()).unwrap();
    sess.rebind(new_sock).unwrap();
    let pkt = v4_packet(
        Ipv4Addr::new(10, 67, 0, 15),
        Ipv4Addr::new(9, 9, 9, 9),
        b"after migration",
    );
    h.inject.send(pkt.clone()).await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(3), lab.server_tun.delivered.recv())
            .await
            .unwrap()
            .unwrap(),
        pkt
    );
    let after = lab.server.sessions()[0].remote;
    assert_ne!(before.port(), after.port(), "server follows the new path");
    assert_eq!(sess.stats().migrations, 1);
}
