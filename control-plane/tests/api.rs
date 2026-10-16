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
const PORTAL_TOKEN: &str = "fedcba9876543210fedcba9876543210fedcba9876543210";

async fn start() -> (SocketAddr, SocketAddr) {
    start_with(None).await
}

async fn start_with(portal_token: Option<&str>) -> (SocketAddr, SocketAddr) {
    let cfg: Config = toml::from_str("product_name = \"TestVPN\"").unwrap();
    let mut app = App::new(
        Service {
            store: Box::new(SqliteStore::in_memory().unwrap()),
            cfg,
        },
        TOKEN,
    );
    if let Some(t) = portal_token {
        app = app.with_portal_token(t);
    }
    let app = Arc::new(app);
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

/// Registers a server and lets its "node" report, so devices can be issued.
async fn ready_server(c: &AdminClient, node: SocketAddr) -> String {
    let v = c
        .call(
            Method::POST,
            "/admin/v1/servers",
            Some(json!({"id": "fra-1", "name": "Frankfurt", "host": "203.0.113.10"})),
        )
        .await
        .unwrap();
    let node_token = v["node_token"].as_str().unwrap().to_string();
    let rep = NodeReport {
        server_id: "fra-1".into(),
        applied_revision: 0,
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
    node_token
}

async fn node_state(node: SocketAddr, token: &str) -> NodeState {
    let (s, body) = node_call(node, Method::GET, "/node/v1/state", token, None).await;
    assert_eq!(s, StatusCode::OK);
    serde_json::from_slice(&body).unwrap()
}

fn node_device<'a>(st: &'a NodeState, id: &str) -> &'a nyqorix_common::api::NodeDevice {
    st.devices.iter().find(|d| d.id == id).unwrap()
}

#[tokio::test]
async fn owner_filter_suspend_resume_and_portal_token() {
    let (admin, node) = start_with(Some(PORTAL_TOKEN)).await;
    let base = format!("http://{admin}");
    let c = AdminClient::new(&base, TOKEN.into());
    let portal = AdminClient::new(&base, PORTAL_TOKEN.into());
    let node_token = ready_server(&c, node).await;

    // The portal token works for the whole admin API.
    assert_eq!(
        portal
            .call(Method::GET, "/admin/v1/status", None)
            .await
            .unwrap()["product"],
        "TestVPN"
    );

    // Owner is optional and validated.
    let a = portal
        .call(
            Method::POST,
            "/admin/v1/devices",
            Some(json!({"name": "123456789:Телефон", "owner": "tg:123456789"})),
        )
        .await
        .unwrap();
    assert_eq!(a["device"]["owner"], "tg:123456789");
    assert_eq!(a["device"]["suspended"], false);
    assert!(a["device"]["suspend_reason"].is_null());
    let a_id = a["device"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        Profile::parse_any(a["link"].as_str().unwrap())
            .unwrap()
            .device_id,
        a_id
    );
    let b = portal
        .call(
            Method::POST,
            "/admin/v1/devices",
            Some(json!({"name": "987:Ноутбук", "owner": "tg:987"})),
        )
        .await
        .unwrap();
    let b_id = b["device"]["id"].as_str().unwrap().to_string();
    let plain = c
        .call(
            Method::POST,
            "/admin/v1/devices",
            Some(json!({"name": "admin box"})),
        )
        .await
        .unwrap();
    assert!(plain["device"]["owner"].is_null());
    for bad in ["", "tg 1", "tg:1/2", "владелец", &"x".repeat(65)] {
        let e = portal
            .call(
                Method::POST,
                "/admin/v1/devices",
                Some(json!({"name": "x", "owner": bad})),
            )
            .await
            .unwrap_err();
        assert!(e.to_string().contains("400"), "owner {bad:?}: {e}");
    }

    // GET ?owner= filters; every device carries owner/suspended/suspend_reason.
    let mine = c
        .call(Method::GET, "/admin/v1/devices?owner=tg:123456789", None)
        .await
        .unwrap();
    let mine = mine.as_array().unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0]["id"], a_id.as_str());
    let encoded = c
        .call(Method::GET, "/admin/v1/devices?owner=tg%3A987", None)
        .await
        .unwrap();
    assert_eq!(encoded.as_array().unwrap()[0]["id"], b_id.as_str());
    assert!(c
        .call(Method::GET, "/admin/v1/devices?owner=tg:5", None)
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());
    let all = c
        .call(Method::GET, "/admin/v1/devices", None)
        .await
        .unwrap();
    assert_eq!(all.as_array().unwrap().len(), 3);
    for d in all.as_array().unwrap() {
        let o = d.as_object().unwrap();
        for k in ["owner", "suspended", "suspend_reason"] {
            assert!(o.contains_key(k), "{k} missing in {d}");
        }
    }
    let e = c
        .call(Method::GET, "/admin/v1/devices?owner=bad%20owner", None)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("400"), "{e}");

    // Suspend: 204, nodes get a new revision with the device suspended.
    let st0 = node_state(node, &node_token).await;
    assert!(node_device(&st0, &a_id).has_access());
    let (s, body) = node_call(
        admin,
        Method::POST,
        &format!("/admin/v1/devices/{a_id}/suspend"),
        PORTAL_TOKEN,
        Some(json!({"reason": "subscription expired"}).to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{body:?}");
    let st1 = node_state(node, &node_token).await;
    assert!(st1.revision > st0.revision);
    let nd = node_device(&st1, &a_id);
    assert!(nd.suspended && !nd.has_access());
    assert!(
        nd.revoked,
        "suspended devices are also marked revoked so older nodes fail closed"
    );
    assert_eq!(
        nd.wg_public_key,
        node_device(&st0, &a_id).wg_public_key,
        "keys unchanged"
    );
    assert!(
        node_device(&st1, &b_id).has_access(),
        "other devices unaffected"
    );
    let d = &c
        .call(Method::GET, "/admin/v1/devices?owner=tg:123456789", None)
        .await
        .unwrap()[0];
    assert_eq!(
        (d["suspended"].as_bool(), d["suspend_reason"].as_str()),
        (Some(true), Some("subscription expired"))
    );
    let status = c.call(Method::GET, "/admin/v1/status", None).await.unwrap();
    assert_eq!(
        (
            status["devices_active"].as_u64(),
            status["devices_suspended"].as_u64()
        ),
        (Some(2), Some(1))
    );

    // Idempotent: repeating (also with an empty body) changes nothing for nodes.
    for body in [
        Some(json!({"reason": "subscription expired"}).to_string()),
        None,
    ] {
        let (s, _) = node_call(
            admin,
            Method::POST,
            &format!("/admin/v1/devices/{a_id}/suspend"),
            PORTAL_TOKEN,
            body,
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    let (s, _) = node_call(
        node,
        Method::GET,
        &format!("/node/v1/state?known_revision={}", st1.revision),
        &node_token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_MODIFIED);

    // A reissued profile does not lift the suspension.
    let re = c
        .call(
            Method::POST,
            &format!("/admin/v1/devices/{a_id}/reissue"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(re["device"]["suspended"], true);
    assert!(node_device(&node_state(node, &node_token).await, &a_id).suspended);

    // Resume: 204, access back with the same (current) keys, idempotent.
    let before_resume = node_state(node, &node_token).await;
    for _ in 0..2 {
        let (s, _) = node_call(
            admin,
            Method::POST,
            &format!("/admin/v1/devices/{a_id}/resume"),
            PORTAL_TOKEN,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    let st2 = node_state(node, &node_token).await;
    assert!(st2.revision > before_resume.revision);
    let nd = node_device(&st2, &a_id);
    assert!(nd.has_access() && !nd.revoked && !nd.suspended);
    assert_eq!(
        nd.wg_public_key,
        node_device(&before_resume, &a_id).wg_public_key
    );
    let d = &c
        .call(Method::GET, "/admin/v1/devices?owner=tg:123456789", None)
        .await
        .unwrap()[0];
    assert_eq!(d["suspended"], false);
    assert!(d["suspend_reason"].is_null());

    // Validation and errors: 400 bad reason, 404 unknown, 409 revoked.
    for bad in [
        json!({"reason": "x".repeat(201)}).to_string(),
        json!({"reason": "line\nbreak"}).to_string(),
        "{not json".to_string(),
        json!({"reason": "ok", "extra": 1}).to_string(),
    ] {
        let (s, _) = node_call(
            admin,
            Method::POST,
            &format!("/admin/v1/devices/{b_id}/suspend"),
            TOKEN,
            Some(bad.clone()),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
    }
    // 200 characters (not bytes) are fine.
    let (s, _) = node_call(
        admin,
        Method::POST,
        &format!("/admin/v1/devices/{b_id}/suspend"),
        TOKEN,
        Some(json!({"reason": "я".repeat(200)}).to_string()),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    for action in ["suspend", "resume"] {
        let (s, _) = node_call(
            admin,
            Method::POST,
            &format!("/admin/v1/devices/no-such-device/{action}"),
            TOKEN,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{action}");
    }
    c.call(
        Method::POST,
        &format!("/admin/v1/devices/{b_id}/revoke"),
        Some(json!({"reason": "lost"})),
    )
    .await
    .unwrap();
    for action in ["suspend", "resume"] {
        let (s, body) = node_call(
            admin,
            Method::POST,
            &format!("/admin/v1/devices/{b_id}/{action}"),
            PORTAL_TOKEN,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{action}");
        assert!(String::from_utf8_lossy(&body).contains("revoked"));
    }
    let nb = node_device(&node_state(node, &node_token).await, &b_id).clone();
    assert!(nb.revoked && !nb.suspended, "revoked wins: DEVICE_REVOKED");

    // Audit: portal actions are attributed to "portal", admin ones to "admin".
    let audit = c
        .call(Method::GET, "/admin/v1/audit?limit=100", None)
        .await
        .unwrap();
    let entries: Vec<(String, String, String)> = audit
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["actor"].as_str().unwrap().to_string(),
                a["action"].as_str().unwrap().to_string(),
                a["target"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let has = |actor: &str, action: &str, target: &str| {
        entries
            .iter()
            .any(|e| e.0 == actor && e.1 == action && (target.is_empty() || e.2 == target))
    };
    assert!(has("portal", "device.add", &a_id), "{entries:?}");
    assert!(has("portal", "device.suspend", &a_id), "{entries:?}");
    assert!(has("portal", "device.resume", &a_id), "{entries:?}");
    assert!(has("admin", "device.add", ""), "{entries:?}");
    assert!(has("admin", "device.reissue", &a_id), "{entries:?}");
    assert!(has("admin", "device.suspend", &b_id), "{entries:?}");
    assert!(has("admin", "device.revoke", &b_id), "{entries:?}");
    assert!(!entries
        .iter()
        .any(|e| e.0 == "portal" && e.1 == "device.revoke"));
    let add = audit
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["action"] == "device.add" && a["target"] == a_id.as_str())
        .unwrap();
    assert!(add["detail"].as_str().unwrap().contains("tg:123456789"));
}

#[tokio::test]
async fn portal_token_only_when_configured_and_shares_lockout() {
    // Without portal_token_file the portal token is just a wrong token.
    let (admin, _) = start().await;
    let e = AdminClient::new(&format!("http://{admin}"), PORTAL_TOKEN.into())
        .call(Method::GET, "/admin/v1/status", None)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("401"), "{e}");

    // With it, both tokens work, and failed guesses lock out both.
    let (admin, _) = start_with(Some(PORTAL_TOKEN)).await;
    let base = format!("http://{admin}");
    let portal = AdminClient::new(&base, PORTAL_TOKEN.into());
    portal
        .call(Method::GET, "/admin/v1/status", None)
        .await
        .unwrap();
    let bad = AdminClient::new(&base, "nope".into());
    for _ in 0..10 {
        let e = bad
            .call(Method::GET, "/admin/v1/status", None)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("401"), "{e}");
    }
    for t in [PORTAL_TOKEN, TOKEN] {
        let e = AdminClient::new(&base, t.into())
            .call(Method::GET, "/admin/v1/status", None)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("429"), "{e}");
    }
}

#[tokio::test]
async fn patch_server_keeps_sets_and_clears_country() {
    let (admin, _) = start().await;
    let c = AdminClient::new(&format!("http://{admin}"), TOKEN.into());
    c.call(
        Method::POST,
        "/admin/v1/servers",
        Some(json!({"id": "fra-1", "name": "Frankfurt", "host": "203.0.113.10", "country": "DE"})),
    )
    .await
    .unwrap();
    let country = || async {
        c.call(Method::GET, "/admin/v1/servers", None)
            .await
            .unwrap()[0]["server"]["country"]
            .clone()
    };
    // Absent: unchanged.
    c.call(
        Method::PATCH,
        "/admin/v1/servers/fra-1",
        Some(json!({"name": "Frankfurt 1"})),
    )
    .await
    .unwrap();
    assert_eq!(country().await, json!("DE"));
    // A string: set.
    c.call(
        Method::PATCH,
        "/admin/v1/servers/fra-1",
        Some(json!({"country": "NL"})),
    )
    .await
    .unwrap();
    assert_eq!(country().await, json!("NL"));
    // null: cleared.
    c.call(
        Method::PATCH,
        "/admin/v1/servers/fra-1",
        Some(json!({"country": null})),
    )
    .await
    .unwrap();
    assert_eq!(country().await, serde_json::Value::Null);
    let servers = c
        .call(Method::GET, "/admin/v1/servers", None)
        .await
        .unwrap();
    assert_eq!(servers[0]["server"]["name"], "Frankfurt 1");
}
