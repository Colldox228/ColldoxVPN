//! Control plane API tests: both listeners in-process on ephemeral ports.

use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use nyqorix_common::api::{NodeHealth, NodeReport, NodeState, ServerInfo};
use nyqorix_common::Profile;
use nyqorix_control::client::AdminClient;
use nyqorix_control::config::Config;
use nyqorix_control::http::{admin_router, node_router, App};
use nyqorix_control::service::Service;
use nyqorix_control::store::SqliteStore;
use serde_json::json;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

async fn start() -> (SocketAddr, SocketAddr) {
    let cfg: Config = toml::from_str("product_name = \"TestVPN\"").unwrap();
    let app = Arc::new(App::new(
        Service {
            store: Box::new(SqliteStore::in_memory().unwrap()),
            cfg,
        },
        TOKEN,
    ));
    let a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let n = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (aa, na) = (a.local_addr().unwrap(), n.local_addr().unwrap());
    let ar = admin_router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let nr = node_router(app).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(a, ar).await.unwrap() });
    tokio::spawn(async move { axum::serve(n, nr).await.unwrap() });
    (aa, na)
}

async fn node_call(
    addr: SocketAddr,
    method: Method,
    path: &str,
    token: &str,
    body: Option<String>,
) -> (StatusCode, Bytes) {
    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
    let req = Request::builder()
        .method(method)
        .uri(format!("http://{addr}{path}"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body.unwrap_or_default())))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    let st = resp.status();
    (st, resp.into_body().collect().await.unwrap().to_bytes())
}

fn info() -> ServerInfo {
    ServerInfo {
        wg_port: Some(51820),
        wg_public_key: Some(nyqorix_common::keys::wg_public_key(
            &nyqorix_common::keys::wg_generate_private(),
        )),
        wg_alt_ports: vec![],
        wg_ipv4: Some("10.66.0.0/16".parse().unwrap()),
        wg_ipv6: Some("fd42:a37b:91c0:1::/64".parse().unwrap()),
        wg_mtu: Some(1420),
        nqx_quic_port: Some(8443),
        nqx_tls_port: Some(8443),
        nqx_pins: vec!["ab".repeat(32)],
        public_ips: vec!["203.0.113.10".parse().unwrap()],
        node_version: "test".into(),
        nqx_revision_min: 1,
        nqx_revision_max: 1,
    }
}

#[tokio::test]
async fn full_admin_and_node_flow() {
    let (admin, node) = start().await;
    let c = AdminClient::new(&format!("http://{admin}"), TOKEN.into());

    let st = c.call(Method::GET, "/admin/v1/status", None).await.unwrap();
    assert_eq!(st["product"], "TestVPN");

    // Server registration returns a node token once.
    let v = c.call(Method::POST, "/admin/v1/servers", Some(json!({"id": "fra-1", "name": "Frankfurt", "host": "203.0.113.10", "country": "DE"}))).await.unwrap();
    let node_token = v["node_token"].as_str().unwrap().to_string();
    assert_eq!(node_token.len(), 64);
    assert!(c
        .call(
            Method::POST,
            "/admin/v1/servers",
            Some(json!({"id": "bad id!", "name": "x", "host": "1.2.3.4"}))
        )
        .await
        .is_err());

    // No device before the node has reported its configuration.
    let e = c
        .call(
            Method::POST,
            "/admin/v1/devices",
            Some(json!({"name": "phone"})),
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("409"), "{e}");

    // Node API authentication.
    let (s, _) = node_call(node, Method::GET, "/node/v1/state", "wrong", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, body) = node_call(node, Method::GET, "/node/v1/state", &node_token, None).await;
    assert_eq!(s, StatusCode::OK);
    let state: NodeState = serde_json::from_slice(&body).unwrap();
    assert!(state.devices.is_empty());

    // Node reports; a report for another server id is refused.
    let mut rep = NodeReport {
        server_id: "fra-1".into(),
        applied_revision: state.revision,
        uptime_s: 1,
        info: info(),
        sessions: vec![],
        health: NodeHealth::default(),
    };
    let (s, _) = node_call(
        node,
        Method::POST,
        "/node/v1/report",
        &node_token,
        Some(serde_json::to_string(&rep).unwrap()),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    rep.server_id = "other".into();
    let (s, _) = node_call(
        node,
        Method::POST,
        "/node/v1/report",
        &node_token,
        Some(serde_json::to_string(&rep).unwrap()),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Device: profile contains the server, addresses and the node's pins.
    let issued = c
        .call(
            Method::POST,
            "/admin/v1/devices",
            Some(json!({"name": "Телефон Ани"})),
        )
        .await
        .unwrap();
    let profile = Profile::parse_any(issued["link"].as_str().unwrap()).unwrap();
    assert_eq!(profile.provider, "TestVPN");
    assert_eq!(profile.servers.len(), 1);
    let s0 = &profile.servers[0];
    assert_eq!(
        s0.wg.as_ref().unwrap().ipv4.unwrap().to_string(),
        "10.66.0.2/32"
    );
    assert_eq!(
        s0.wg.as_ref().unwrap().ipv6.unwrap().to_string(),
        "fd42:a37b:91c0:1::2/128"
    );
    assert_eq!(s0.nqx.as_ref().unwrap().pins, vec!["ab".repeat(32)]);
    assert!(
        !profile.policy.allow_experimental,
        "experimental is off by default"
    );
    let dev_id = issued["device"]["id"].as_str().unwrap().to_string();
    // The device list never contains the PSK or private keys.
    let list = c
        .call(Method::GET, "/admin/v1/devices", None)
        .await
        .unwrap();
    let list_text = list.to_string();
    assert!(
        !list_text.contains("wg_psk") && !list_text.contains(&profile.wg_preshared_key.to_base64())
    );

    // Node sees the device with its PSK; same revision → 304.
    let (_, body) = node_call(node, Method::GET, "/node/v1/state", &node_token, None).await;
    let state: NodeState = serde_json::from_slice(&body).unwrap();
    assert_eq!(state.devices.len(), 1);
    assert_eq!(state.devices[0].wg_preshared_key, profile.wg_preshared_key);
    let pin = nqx_transport::Identity::from_seed(profile.nqx_key_seed.expose(), "x")
        .unwrap()
        .pin()
        .to_hex();
    assert_eq!(
        state.devices[0].nqx_pin, pin,
        "node pin matches the profile key"
    );
    let (s, _) = node_call(
        node,
        Method::GET,
        &format!("/node/v1/state?known_revision={}", state.revision),
        &node_token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_MODIFIED);

    // Revocation bumps the revision and marks the device.
    let e = c
        .call(Method::DELETE, &format!("/admin/v1/devices/{dev_id}"), None)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("409"), "purge requires revoke first");
    c.call(
        Method::POST,
        &format!("/admin/v1/devices/{dev_id}/revoke"),
        Some(json!({"reason": "lost"})),
    )
    .await
    .unwrap();
    let (_, body) = node_call(
        node,
        Method::GET,
        &format!("/node/v1/state?known_revision={}", state.revision),
        &node_token,
        None,
    )
    .await;
    let st2: NodeState = serde_json::from_slice(&body).unwrap();
    assert!(st2.revision > state.revision);
    assert!(st2.devices[0].revoked);

    // Reissue: new keys, active again.
    let re = c
        .call(
            Method::POST,
            &format!("/admin/v1/devices/{dev_id}/reissue"),
            None,
        )
        .await
        .unwrap();
    let p2 = Profile::parse_any(re["link"].as_str().unwrap()).unwrap();
    assert_ne!(p2.wg_private_key, profile.wg_private_key);
    assert_eq!(
        p2.servers[0].wg.as_ref().unwrap().ipv4,
        s0.wg.as_ref().unwrap().ipv4,
        "address kept"
    );
    assert!(re["device"]["revoked_at"].is_null());

    // Settings flow into new profiles.
    c.call(Method::PUT, "/admin/v1/settings", Some(json!({"dns": ["9.9.9.9"], "allow_experimental": true, "allowed_transports": ["wireguard", "nqx-quic"]}))).await.unwrap();
    let p3 = Profile::parse_any(
        c.call(
            Method::POST,
            "/admin/v1/devices",
            Some(json!({"name": "laptop"})),
        )
        .await
        .unwrap()["link"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(p3.policy.allow_experimental);
    assert_eq!(p3.dns, vec!["9.9.9.9".parse::<std::net::IpAddr>().unwrap()]);
    assert_eq!(
        p3.servers[0].wg.as_ref().unwrap().ipv4.unwrap().to_string(),
        "10.66.0.3/32"
    );

    // Disabled server → empty device list for the node.
    c.call(
        Method::PATCH,
        "/admin/v1/servers/fra-1",
        Some(json!({"enabled": false})),
    )
    .await
    .unwrap();
    let (_, body) = node_call(node, Method::GET, "/node/v1/state", &node_token, None).await;
    assert!(serde_json::from_slice::<NodeState>(&body)
        .unwrap()
        .devices
        .is_empty());

    let audit = c
        .call(Method::GET, "/admin/v1/audit?limit=100", None)
        .await
        .unwrap();
    let actions: Vec<&str> = audit
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["action"].as_str().unwrap())
        .collect();
    for a in [
        "server.add",
        "device.add",
        "device.revoke",
        "device.reissue",
        "settings.update",
        "server.update",
    ] {
        assert!(actions.contains(&a), "audit has {a}: {actions:?}");
    }
}

#[tokio::test]
async fn admin_auth_is_enforced_and_throttled() {
    let (admin, _) = start().await;
    let bad = AdminClient::new(&format!("http://{admin}"), "nope".into());
    for _ in 0..10 {
        let e = bad
            .call(Method::GET, "/admin/v1/status", None)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("401"), "{e}");
    }
    let e = bad
        .call(Method::GET, "/admin/v1/status", None)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("429"), "{e}");
    // Even the right token is refused from this address during the lockout.
    let good = AdminClient::new(&format!("http://{admin}"), TOKEN.into());
    assert!(good
        .call(Method::GET, "/admin/v1/status", None)
        .await
        .unwrap_err()
        .to_string()
        .contains("429"));
}
