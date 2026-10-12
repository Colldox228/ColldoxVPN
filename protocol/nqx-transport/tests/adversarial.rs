//! A misbehaving client must get a precise error code and must not affect the
//! server. Uses raw quinn so the test can send anything.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use nqx_proto::ErrorCode;
use nqx_transport::packet_io::mem;
use nqx_transport::*;
use quinn::{ConnectionError, Endpoint, TransportErrorCode};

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

struct Setup {
    server: NqxServer<mem::MemTun>,
    server_pin: KeyPin,
    client_id: Identity,
}

async fn setup() -> Setup {
    let settings = ServerSettings {
        listen: "127.0.0.1:0".parse().unwrap(),
        hello_timeout: Duration::from_millis(300),
        ..Default::default()
    };
    let server_id = Identity::generate().unwrap();
    let registry = Arc::new(MapRegistry::default());
    let client_id = Identity::generate().unwrap();
    registry.0.write().unwrap().insert(
        client_id.pin(),
        AuthDecision::Allow(DeviceGrant {
            device_id: "dev".into(),
            ipv4: Some(Ipv4Addr::new(10, 67, 0, 2)),
            ipv6: None,
        }),
    );
    let (tun, _h) = mem::pair(16);
    std::mem::forget(_h);
    let server = NqxServer::bind(settings, &server_id, registry, Arc::new(tun)).unwrap();
    let s = server.clone();
    tokio::spawn(async move { s.run().await });
    Setup {
        server,
        server_pin: server_id.pin(),
        client_id,
    }
}

async fn raw_connect(s: &Setup, alpn: Option<&[u8]>) -> Result<quinn::Connection, ConnectionError> {
    let (mut tls, _) = tls::client_config(&s.client_id, vec![s.server_pin]).unwrap();
    if let Some(a) = alpn {
        tls.alpn_protocols = vec![a.to_vec()];
    }
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
    let ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let cc = quinn::ClientConfig::new(Arc::new(crypto));
    ep.connect_with(cc, s.server.local_addr().unwrap(), "x")
        .unwrap()
        .await
}

fn app_code(e: &ConnectionError) -> Option<ErrorCode> {
    match e {
        ConnectionError::ApplicationClosed(ac) => {
            Some(ErrorCode::from_u16(ac.error_code.into_inner() as u16))
        }
        _ => None,
    }
}

#[tokio::test]
async fn garbage_on_control_stream_is_protocol_violation() {
    let s = setup().await;
    let conn = raw_connect(&s, None).await.unwrap();
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    send.write_all(&[0x7f, 0, 0, 0]).await.unwrap(); // unknown message type
    let e = tokio::time::timeout(Duration::from_secs(3), conn.closed())
        .await
        .unwrap();
    assert_eq!(app_code(&e), Some(ErrorCode::ProtocolViolation), "{e:?}");
}

#[tokio::test]
async fn oversized_message_is_rejected() {
    let s = setup().await;
    let conn = raw_connect(&s, None).await.unwrap();
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    send.write_all(&[0x01, 0, 0xff, 0xff]).await.unwrap(); // CLIENT_HELLO, 65535-byte body
    let e = tokio::time::timeout(Duration::from_secs(3), conn.closed())
        .await
        .unwrap();
    assert_eq!(app_code(&e), Some(ErrorCode::MessageTooLarge), "{e:?}");
}

#[tokio::test]
async fn wrong_first_message_is_rejected() {
    let s = setup().await;
    let conn = raw_connect(&s, None).await.unwrap();
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    let ping = nqx_proto::ControlMessage::Ping(nqx_proto::Ping {
        id: 1,
        timestamp_us: 1,
    })
    .encode()
    .unwrap();
    send.write_all(&ping).await.unwrap();
    let e = tokio::time::timeout(Duration::from_secs(3), conn.closed())
        .await
        .unwrap();
    assert_eq!(app_code(&e), Some(ErrorCode::ProtocolViolation), "{e:?}");
}

#[tokio::test]
async fn silent_client_gets_hello_timeout() {
    let s = setup().await;
    let conn = raw_connect(&s, None).await.unwrap();
    let e = tokio::time::timeout(Duration::from_secs(3), conn.closed())
        .await
        .unwrap();
    assert_eq!(app_code(&e), Some(ErrorCode::HelloTimeout), "{e:?}");
}

#[tokio::test]
async fn unsupported_protocol_version_fails_in_tls() {
    let s = setup().await;
    let e = raw_connect(&s, Some(b"nqx/9")).await.unwrap_err();
    match e {
        ConnectionError::ConnectionClosed(cc) => {
            assert_eq!(
                cc.error_code,
                TransportErrorCode::crypto(120),
                "no_application_protocol alert"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn server_keeps_serving_after_abuse() {
    let s = setup().await;
    for _ in 0..5 {
        if let Ok(conn) = raw_connect(&s, None).await {
            if let Ok((mut send, _)) = conn.open_bi().await {
                let _ = send
                    .write_all(&[0x01, 0x00, 0x00, 0x04, 0xff, 0xff, 0xff, 0xff])
                    .await;
            }
        }
    }
    let mut cs = ClientSettings::new(s.server.local_addr().unwrap(), vec![s.server_pin]);
    cs.want_ipv6 = false;
    let sess = connect(&cs, &s.client_id, None).await.unwrap();
    assert_eq!(
        sess.server_hello().ipv4.unwrap().0,
        Ipv4Addr::new(10, 67, 0, 2)
    );
}
