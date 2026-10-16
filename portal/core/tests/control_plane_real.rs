//! Integration: the portal against the **real** control plane (design §2,
//! §12). The control plane runs in-process with both listeners on
//! ephemeral ports, as in `control-plane/tests/api.rs`, with an in-memory
//! store and a separate «portal» token. Everything goes through
//! [`HttpControlPlane`] — the same client the production portal uses — so
//! paths, bodies, status codes and JSON fields are checked against the
//! real implementation, not against an imitation:
//!
//! * the client API: devices with `owner`, `?owner=` filter, suspend and
//!   resume (idempotent, 409 for revoked, 404 for unknown), revoke,
//!   reissue, servers, sessions, status, audit actor `portal`;
//! * the domain: buy → add devices → expiry in `scheduler::tick` → devices
//!   suspended in the control plane and refused by the node state → buy →
//!   resumed with the same keys;
//! * the production wiring: `PortalApp::from_config` reads the token file
//!   (`nyqorix-control init` format) and is audited as `portal`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use nyqorix_common::api::{NodeHealth, NodeReport, NodeState, ServerInfo, SessionReport};
use nyqorix_control::config::Config;
use nyqorix_control::http::{admin_router, node_router, App};
use nyqorix_control::service::Service;
use nyqorix_control::store::SqliteStore;
use nyqorix_portal_core::control::{
    ControlError, ControlPlane, CpDevice, HttpControlPlane, NewServer, ServerPatch,
};
use nyqorix_portal_core::domain::billing::{
    SUSPEND_REASON_ADMIN, SUSPEND_REASON_BLOCKED, SUSPEND_REASON_EXPIRED,
};
use nyqorix_portal_core::domain::{
    AmountCheck, Notification, Platform, PortalError, Provider, PurchaseKind,
};
use nyqorix_portal_core::httpc::HttpClient;
use nyqorix_portal_core::scheduler;
use nyqorix_portal_core::testing::{test_config, MockTelegram, TestApp};
use nyqorix_portal_core::util::{SecretString, DAY};
use nyqorix_portal_core::{Money, PortalApp};

const ADMIN_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";
const PORTAL_TOKEN: &str = "fedcba9876543210fedcba9876543210fedcba9876543210";

struct Control {
    admin: String,
    node: String,
}

/// The real control plane: admin API and node API on ephemeral loopback
/// ports; `portal_token` as `portal_token_file` would configure it.
async fn start_control(portal_token: Option<&str>) -> Control {
    let cfg: Config = toml::from_str("product_name = \"Nyqorix VPN\"").unwrap();
    let mut app = App::new(
        Service {
            store: Box::new(SqliteStore::in_memory().unwrap()),
            cfg,
        },
        ADMIN_TOKEN,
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
    Control {
        admin: format!("http://{aa}"),
        node: format!("http://{na}"),
    }
}

fn client(c: &Control, token: &str) -> HttpControlPlane {
    HttpControlPlane::new(&c.admin, SecretString::new(token), HttpClient::new())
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

/// What a node pulls: `GET /node/v1/state` with its node token.
async fn node_get_state(c: &Control, node_token: &str) -> NodeState {
    let auth = format!("Bearer {node_token}");
    let r = HttpClient::new()
        .send(
            hyper::Method::GET,
            &format!("{}/node/v1/state", c.node),
            &[("authorization", auth.as_str())],
            Default::default(),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    serde_json::from_slice(&r.body).unwrap()
}

/// The node reports its configuration (makes the server «ready») and its
/// live sessions.
async fn node_report(c: &Control, node_token: &str, sessions: Vec<SessionReport>) {
    let state = node_get_state(c, node_token).await;
    let rep = NodeReport {
        server_id: "fra-1".into(),
        applied_revision: state.revision,
        uptime_s: 10,
        info: info(),
        sessions,
        health: NodeHealth::default(),
    };
    let auth = format!("Bearer {node_token}");
    let r = HttpClient::new()
        .post_json(
            &format!("{}/node/v1/report", c.node),
            &[("authorization", auth.as_str())],
            &serde_json::to_value(&rep).unwrap(),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 204, "{}", String::from_utf8_lossy(&r.body));
}

fn fra() -> NewServer {
    NewServer {
        id: "fra-1".into(),
        name: "Frankfurt".into(),
        host: "203.0.113.10".into(),
        country: Some("DE".into()),
    }
}

/// A control plane with one ready server; returns the node token.
async fn ready_control(portal_token: &str) -> (Control, String) {
    let c = start_control(Some(portal_token)).await;
    let node_token = client(&c, portal_token).add_server(&fra()).await.unwrap();
    node_report(&c, &node_token, vec![]).await;
    (c, node_token)
}

fn by_id(devices: Vec<CpDevice>) -> HashMap<String, CpDevice> {
    devices.into_iter().map(|d| (d.id.clone(), d)).collect()
}

#[tokio::test]
async fn http_control_plane_speaks_the_real_admin_api() {
    let c = start_control(Some(PORTAL_TOKEN)).await;
    let cp = client(&c, PORTAL_TOKEN);
    assert_eq!(cp.status().await.unwrap().product, "Nyqorix VPN");

    let node_token = cp.add_server(&fra()).await.unwrap();
    assert_eq!(node_token.len(), 64);
    // Not ready before the node reported its configuration.
    let e = cp
        .create_device("42:Телефон", Some("tg:42"))
        .await
        .unwrap_err();
    assert!(e.is_conflict(), "{e}");
    node_report(&c, &node_token, vec![]).await;
    let servers = cp.list_servers().await.unwrap();
    assert_eq!(servers.len(), 1);
    assert!(servers[0].online && servers[0].in_sync && servers[0].info.is_some());
    assert_eq!(servers[0].country.as_deref(), Some("DE"));

    // Create with owner; the response carries the profile once.
    let a = cp.create_device("42:Телефон", Some("tg:42")).await.unwrap();
    assert_eq!(a.device.owner.as_deref(), Some("tg:42"));
    assert_eq!(a.device.name, "42:Телефон");
    assert!(!a.device.suspended && a.device.suspend_reason.is_none());
    assert!(!a.device.is_revoked());
    assert_eq!(a.profile.device_id, a.device.id);
    a.profile.validate().unwrap();
    assert!(a.link.starts_with("nyqorix://import/"));
    let conf = nyqorix_common::profile::wireguard_config(&a.profile, "fra-1").unwrap();
    assert!(conf.contains("Endpoint = 203.0.113.10:51820"), "{conf}");
    let b = cp.create_device("7:Ноутбук", Some("tg:7")).await.unwrap();
    let admin_box = cp.create_device("admin box", None).await.unwrap();
    assert!(admin_box.device.owner.is_none());
    // Invalid owner labels are refused by the control plane (400) — both
    // on create and on the filter.
    assert_eq!(
        cp.create_device("x", Some("bad owner"))
            .await
            .unwrap_err()
            .status(),
        Some(400)
    );
    assert_eq!(
        cp.list_devices(Some("tg 42")).await.unwrap_err().status(),
        Some(400)
    );

    // ?owner= filter.
    assert_eq!(cp.list_devices(None).await.unwrap().len(), 3);
    let mine = cp.list_devices(Some("tg:42")).await.unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].id, a.device.id);
    assert_eq!(
        cp.list_devices(Some("tg:7")).await.unwrap()[0].id,
        b.device.id
    );
    assert!(cp.list_devices(Some("tg:999")).await.unwrap().is_empty());

    // Suspend: idempotent, visible in the list, the status and the node
    // state; the node state revision moves only on a real change.
    let rev0 = node_get_state(&c, &node_token).await.revision;
    for _ in 0..2 {
        cp.suspend_device(&a.device.id, SUSPEND_REASON_EXPIRED)
            .await
            .unwrap();
    }
    let d = &cp.list_devices(Some("tg:42")).await.unwrap()[0];
    assert!(d.suspended);
    assert_eq!(d.suspend_reason.as_deref(), Some(SUSPEND_REASON_EXPIRED));
    let st = node_get_state(&c, &node_token).await;
    assert_eq!(st.revision, rev0 + 1, "one change, one revision");
    let nd = st.devices.iter().find(|x| x.id == a.device.id).unwrap();
    assert!(nd.suspended && !nd.has_access());
    let wg_key = nd.wg_public_key;
    let status = cp.status().await.unwrap();
    assert_eq!(
        (
            status.devices,
            status.devices_active,
            status.devices_suspended
        ),
        (3, 2, 1)
    );
    // Resume: idempotent; access back with the same keys.
    for _ in 0..2 {
        cp.resume_device(&a.device.id).await.unwrap();
    }
    let d = &cp.list_devices(Some("tg:42")).await.unwrap()[0];
    assert!(!d.suspended && d.suspend_reason.is_none());
    let st = node_get_state(&c, &node_token).await;
    assert_eq!(st.revision, rev0 + 2);
    let nd = st.devices.iter().find(|x| x.id == a.device.id).unwrap();
    assert!(nd.has_access());
    assert_eq!(nd.wg_public_key, wg_key, "resume keeps the keys");

    // Reissue: same device, new keys; does not lift a suspension.
    cp.suspend_device(&a.device.id, SUSPEND_REASON_ADMIN)
        .await
        .unwrap();
    let re = cp.reissue_device(&a.device.id).await.unwrap();
    assert_eq!(re.device.id, a.device.id);
    assert_ne!(re.profile.wg_private_key, a.profile.wg_private_key);
    assert!(re.device.suspended, "reissue keeps the suspension");
    cp.resume_device(&a.device.id).await.unwrap();

    // Revoke (idempotent); then suspend/resume → 409; unknown → 404.
    cp.revoke_device(&a.device.id, Some("deleted by user"))
        .await
        .unwrap();
    cp.revoke_device(&a.device.id, None).await.unwrap();
    let e = cp.suspend_device(&a.device.id, "x").await.unwrap_err();
    assert!(e.is_conflict(), "{e}");
    assert!(cp
        .resume_device(&a.device.id)
        .await
        .unwrap_err()
        .is_conflict());
    let e = cp.resume_device("nope").await.unwrap_err();
    assert!(e.is_not_found(), "{e}");
    assert!(cp
        .suspend_device("nope", "x")
        .await
        .unwrap_err()
        .is_not_found());
    assert!(cp.reissue_device("nope").await.unwrap_err().is_not_found());
    let listed = cp.list_devices(Some("tg:42")).await.unwrap();
    assert!(listed[0].is_revoked());
    assert_eq!(listed[0].revoke_reason.as_deref(), Some("deleted by user"));
    assert!(!listed[0].suspended);
    let st = node_get_state(&c, &node_token).await;
    let nd = st.devices.iter().find(|x| x.id == a.device.id).unwrap();
    assert!(nd.revoked && !nd.suspended && !nd.has_access());

    // Sessions reported by the node.
    node_report(
        &c,
        &node_token,
        vec![SessionReport {
            device_id: b.device.id.clone(),
            transport: "wireguard".into(),
            rx_bytes: 100,
            tx_bytes: 200,
            age_s: 5,
            rtt_ms: Some(20),
        }],
    )
    .await;
    let sessions = cp.list_sessions().await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        (
            sessions[0].server_id.as_str(),
            sessions[0].device_id.as_str(),
            sessions[0].transport.as_str(),
            sessions[0].rx_bytes,
            sessions[0].tx_bytes,
            sessions[0].rtt_ms
        ),
        (
            "fra-1",
            b.device.id.as_str(),
            "wireguard",
            100,
            200,
            Some(20)
        )
    );

    // Server management.
    cp.update_server(
        "fra-1",
        &ServerPatch {
            enabled: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(!cp.list_servers().await.unwrap()[0].enabled);
    cp.update_server(
        "fra-1",
        &ServerPatch {
            enabled: Some(true),
            country: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let s = &cp.list_servers().await.unwrap()[0];
    assert!(s.enabled && s.country.is_none());
    let rotated = cp.rotate_server_token("fra-1").await.unwrap();
    assert_eq!(rotated.len(), 64);
    assert_ne!(rotated, node_token);
    assert!(cp
        .rotate_server_token("zzz")
        .await
        .unwrap_err()
        .is_not_found());
    let t2 = cp
        .add_server(&NewServer {
            id: "ams-1".into(),
            name: "Amsterdam".into(),
            host: "198.51.100.7".into(),
            country: None,
        })
        .await
        .unwrap();
    assert_eq!(t2.len(), 64);
    assert!(cp.add_server(&fra()).await.unwrap_err().status().is_some());
    cp.remove_server("ams-1").await.unwrap();
    assert_eq!(cp.list_servers().await.unwrap().len(), 1);

    // Audit: every action of this client is attributed to «portal».
    let audit = cp.audit(1000).await.unwrap();
    for action in [
        "device.add",
        "device.suspend",
        "device.resume",
        "device.reissue",
        "device.revoke",
        "server.add",
        "server.update",
        "server.remove",
    ] {
        assert!(
            audit
                .iter()
                .any(|a| a.action == action && a.actor == "portal"),
            "{action} by portal missing in {audit:?}"
        );
    }
    // Besides the node's own «server.first_report», only the portal acted.
    assert!(
        audit.iter().all(
            |a| a.actor == "portal" || (a.actor == "node" && a.action == "server.first_report")
        ),
        "{audit:?}"
    );
    assert_eq!(cp.audit(2).await.unwrap().len(), 2);

    // The administrator token works too and is audited as «admin».
    let admin = client(&c, ADMIN_TOKEN);
    admin
        .suspend_device(&b.device.id, "maintenance")
        .await
        .unwrap();
    let audit = cp.audit(1000).await.unwrap();
    assert!(audit
        .iter()
        .any(|a| a.actor == "admin" && a.action == "device.suspend"));

    // Wrong token: 401 with the API's message, the token never shows.
    let bad = client(&c, "wrong-token");
    let e = bad.list_devices(None).await.unwrap_err();
    assert_eq!(e.status(), Some(401));
    assert!(!e.to_string().contains("wrong-token"));
    let down = HttpControlPlane::new(
        "http://127.0.0.1:9",
        SecretString::new(PORTAL_TOKEN),
        HttpClient::new(),
    );
    assert!(matches!(
        down.status().await.unwrap_err(),
        ControlError::Unreachable(_)
    ));
}

#[tokio::test]
async fn portal_token_is_refused_when_the_control_plane_has_none() {
    // `portal_token_file` not set in control.toml: only the admin token.
    let c = start_control(None).await;
    let e = client(&c, PORTAL_TOKEN).status().await.unwrap_err();
    assert_eq!(e.status(), Some(401), "{e}");
    assert!(!e.to_string().contains(PORTAL_TOKEN));
    assert!(client(&c, ADMIN_TOKEN).status().await.is_ok());
}

/// Design §6/§12: buy → add device (owner in the control plane) → expiry in
/// the scheduler → devices suspended in the control plane and refused by
/// the node → buy → resumed with the same keys.
#[tokio::test]
async fn buy_expire_suspend_buy_resume_on_the_real_control_plane() {
    let (c, node_token) = ready_control(PORTAL_TOKEN).await;
    let cp = client(&c, PORTAL_TOKEN);
    let t = TestApp::builder()
        .control(Arc::new(client(&c, PORTAL_TOKEN)))
        .build()
        .await;
    let p = t.portal();
    let owner = t.owner().await;
    let u = t.user(5150, "Анна").await;
    let label = "tg:5150";

    // No subscription: no devices.
    assert_eq!(
        p.add_device(u.id, "Телефон", Platform::Nyqorix).await,
        Err(PortalError::NoActiveSubscription)
    );

    // Top up 500 ₽ with Stars; a repeated delivery credits nothing.
    let paid = t.topup_stars(u.id, Money::rubles(500)).await.unwrap();
    assert!(paid.newly_paid);
    assert_eq!(paid.balance, Money::rubles(500));
    let again = p
        .mark_paid(
            Provider::Stars,
            &paid.payment.id,
            &format!("charge-{}", paid.payment.id),
            AmountCheck::Stars {
                currency: "XTR".into(),
                total_amount: paid.payment.stars.unwrap(),
            },
        )
        .await
        .unwrap();
    assert!(!again.newly_paid);
    assert_eq!(again.balance, Money::rubles(500));

    // Buy «Стандарт» for one month.
    let bought = p.buy(u.id, "standard", 1).await.unwrap();
    assert_eq!(bought.kind, PurchaseKind::New);
    assert_eq!(bought.price, Money::rubles(199));
    assert_eq!(bought.balance, Money::rubles(301));
    assert_eq!(bought.expires_at, t.now() + 30 * DAY);
    assert!(!bought.devices_resumed);

    // Add two devices: they appear in the control plane with the owner
    // label and the «<tg_id>:<имя>» name.
    let phone = p
        .add_device(u.id, "Телефон", Platform::Nyqorix)
        .await
        .unwrap();
    let laptop = p
        .add_device(u.id, "Ноутбук", Platform::Wireguard)
        .await
        .unwrap();
    assert!(phone.link.starts_with("nyqorix://import/"));
    assert!(phone.wireguard_conf.is_none());
    let conf = laptop.wireguard_conf.clone().unwrap();
    assert!(conf.contains("[Interface]") && conf.contains("Endpoint = 203.0.113.10:51820"));
    let real = by_id(cp.list_devices(Some(label)).await.unwrap());
    assert_eq!(real.len(), 2);
    assert_eq!(real[&phone.device.id].name, "5150:Телефон");
    assert_eq!(real[&laptop.device.id].name, "5150:Ноутбук");
    assert!(real
        .values()
        .all(|d| d.owner.as_deref() == Some(label) && !d.suspended && !d.is_revoked()));
    let st = node_get_state(&c, &node_token).await;
    let keys: HashMap<String, _> = st
        .devices
        .iter()
        .map(|d| (d.id.clone(), d.wg_public_key))
        .collect();
    assert!(st.devices.iter().all(|d| d.has_access()));

    // An administrator suspends the laptop by hand.
    p.admin_suspend_device(&owner, &laptop.device.id)
        .await
        .unwrap();
    let real = by_id(cp.list_devices(Some(label)).await.unwrap());
    assert_eq!(
        real[&laptop.device.id].suspend_reason.as_deref(),
        Some(SUSPEND_REASON_ADMIN)
    );

    // One minute before the end nothing is suspended.
    t.advance(30 * DAY - 60);
    let r = scheduler::tick(p, t.now()).await;
    assert_eq!(r.subscriptions.expired, 0, "{r:?}");
    assert!(r.errors.is_empty(), "{r:?}");
    assert_eq!(r.metrics_sampled, Some(1), "{r:?}");
    assert!(
        !cp.list_devices(Some(label)).await.unwrap()[..]
            .iter()
            .find(|d| d.id == phone.device.id)
            .unwrap()
            .suspended
    );

    // The subscription ends: the scheduler suspends the devices.
    t.advance(60);
    let r = scheduler::tick(p, t.now()).await;
    assert_eq!(r.subscriptions.expired, 1, "{r:?}");
    assert!(r.errors.is_empty(), "{r:?}");
    let real = by_id(cp.list_devices(Some(label)).await.unwrap());
    assert!(real[&phone.device.id].suspended);
    assert_eq!(
        real[&phone.device.id].suspend_reason.as_deref(),
        Some(SUSPEND_REASON_EXPIRED)
    );
    assert_eq!(
        real[&laptop.device.id].suspend_reason.as_deref(),
        Some(SUSPEND_REASON_ADMIN),
        "an administrator's suspension keeps its reason"
    );
    // What a node pulls: both devices without access, as «suspended»
    // (the node answers SUBSCRIPTION_INACTIVE), not revoked.
    let st = node_get_state(&c, &node_token).await;
    for d in &st.devices {
        assert!(d.suspended && !d.has_access(), "{d:?}");
    }
    assert_eq!(cp.status().await.unwrap().devices_suspended, 2);
    // The portal's view and rules.
    let ov = p.account_overview(u.id).await.unwrap();
    let sub = ov.subscription.unwrap();
    assert!(!sub.active && sub.devices_suspended);
    assert!(ov.devices.iter().all(|d| d.suspended));
    assert_eq!(
        p.add_device(u.id, "Ещё", Platform::Nyqorix).await,
        Err(PortalError::NoActiveSubscription)
    );
    assert_eq!(
        p.reissue_device(u.id, &phone.device.id).await,
        Err(PortalError::NoActiveSubscription)
    );
    let batch = p.next_batch(100).await.unwrap();
    assert!(batch
        .iter()
        .any(|o| o.user_id == u.id && o.notification == Notification::SubExpired {}));
    // A second pass does not suspend again.
    let r = scheduler::tick(p, t.now() + 60).await;
    assert_eq!(
        (r.subscriptions.expired, r.subscriptions.resumed),
        (0, 0),
        "{r:?}"
    );

    // Buying again resumes the devices the portal suspended — with the
    // same keys; the administrator's suspension stays.
    let renewed = p.buy(u.id, "standard", 1).await.unwrap();
    assert!(renewed.devices_resumed);
    assert_eq!(renewed.kind, PurchaseKind::New);
    assert_eq!(renewed.balance, Money::rubles(102));
    let real = by_id(cp.list_devices(Some(label)).await.unwrap());
    assert!(!real[&phone.device.id].suspended);
    assert!(real[&phone.device.id].suspend_reason.is_none());
    assert!(real[&laptop.device.id].suspended);
    let st = node_get_state(&c, &node_token).await;
    let node_phone = st.devices.iter().find(|d| d.id == phone.device.id).unwrap();
    assert!(node_phone.has_access());
    assert_eq!(node_phone.wg_public_key, keys[&phone.device.id]);
    assert!(!st
        .devices
        .iter()
        .find(|d| d.id == laptop.device.id)
        .unwrap()
        .has_access());
    let sub = p
        .account_overview(u.id)
        .await
        .unwrap()
        .subscription
        .unwrap();
    assert!(sub.active && !sub.devices_suspended);

    // The administrator lifts their suspension; nothing left to do.
    p.admin_resume_device(&owner, &laptop.device.id)
        .await
        .unwrap();
    let st = node_get_state(&c, &node_token).await;
    assert!(st.devices.iter().all(|d| d.has_access()));
    for d in &st.devices {
        assert_eq!(d.wg_public_key, keys[&d.id], "no new keys");
    }
    let r = scheduler::tick(p, t.now()).await;
    assert_eq!(
        (r.subscriptions.expired, r.subscriptions.resumed),
        (0, 0),
        "{r:?}"
    );
    assert_eq!(cp.status().await.unwrap().devices_suspended, 0);

    // Everything the portal did is audited as «portal» in the control plane.
    let audit = cp.audit(1000).await.unwrap();
    for action in ["device.add", "device.suspend", "device.resume"] {
        assert!(audit
            .iter()
            .any(|a| a.action == action && a.actor == "portal"));
    }
    assert_eq!(p.check_ledger_invariant().await.unwrap(), vec![]);
}

#[tokio::test]
async fn portal_subscription_lifecycle_on_the_real_control_plane() {
    let (c, node_token) = ready_control(PORTAL_TOKEN).await;
    let cp = client(&c, PORTAL_TOKEN);
    let t = TestApp::builder()
        .control(Arc::new(client(&c, PORTAL_TOKEN)))
        .build()
        .await;
    let p = t.portal();

    let u = t.user(42, "Иван").await;
    p.start_trial(u.id).await.unwrap();
    let wg = p.add_device(u.id, "", Platform::Wireguard).await.unwrap();
    let conf = wg.wireguard_conf.clone().unwrap();
    assert!(conf.contains("Endpoint = 203.0.113.10:51820"), "{conf}");
    assert!(conf.contains("Address = 10.66.0.2/32"), "{conf}");
    let nq = p
        .add_device(u.id, "Телефон", Platform::Nyqorix)
        .await
        .unwrap();
    let prof = nyqorix_common::Profile::parse_any(&nq.link).unwrap();
    assert_eq!(prof.device_id, nq.device.id);
    // The control plane orders by (created_at, id): same second, random ids.
    let mut names: Vec<String> = cp
        .list_devices(Some("tg:42"))
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.name)
        .collect();
    names.sort();
    assert_eq!(names, ["42:Телефон", "42:Устройство 1"]);

    // The trial ends: the scheduler suspends both devices; the node sees it.
    t.advance(3 * DAY);
    let r = t.tick().await;
    assert_eq!(r.subscriptions.expired, 1, "{r:?}");
    assert_eq!(r.metrics_sampled, Some(1), "{r:?}");
    for d in cp.list_devices(Some("tg:42")).await.unwrap() {
        assert!(d.suspended);
        assert_eq!(d.suspend_reason.as_deref(), Some(SUSPEND_REASON_EXPIRED));
    }
    let st = node_get_state(&c, &node_token).await;
    assert!(st.devices.iter().all(|d| d.suspended && !d.has_access()));

    // A purchase resumes them without new keys.
    t.credit(u.id, Money::rubles(199)).await;
    let out = p.buy(u.id, "standard", 1).await.unwrap();
    assert!(out.devices_resumed);
    assert!(cp
        .list_devices(Some("tg:42"))
        .await
        .unwrap()
        .iter()
        .all(|d| !d.suspended));
    let st = node_get_state(&c, &node_token).await;
    assert!(st.devices.iter().all(|d| d.has_access()));

    // Blocking suspends, unblocking resumes.
    let owner = t.owner().await;
    p.set_blocked(&owner, u.id, true, Some("тест"))
        .await
        .unwrap();
    for d in cp.list_devices(Some("tg:42")).await.unwrap() {
        assert_eq!(d.suspend_reason.as_deref(), Some(SUSPEND_REASON_BLOCKED));
    }
    p.set_blocked(&owner, u.id, false, None).await.unwrap();
    assert!(cp
        .list_devices(Some("tg:42"))
        .await
        .unwrap()
        .iter()
        .all(|d| !d.suspended));

    // Reissue and delete.
    let re = p.reissue_device(u.id, &nq.device.id).await.unwrap();
    assert_ne!(re.link, nq.link);
    p.delete_device(u.id, &wg.device.id).await.unwrap();
    let real = cp.list_devices(Some("tg:42")).await.unwrap();
    assert!(real
        .iter()
        .find(|d| d.id == wg.device.id)
        .unwrap()
        .is_revoked());
    assert_eq!(p.list_devices(u.id).await.unwrap().len(), 1);

    // Server management and sessions through the portal.
    let token = p
        .add_server(
            &owner,
            NewServer {
                id: "ams-1".into(),
                name: "Amsterdam".into(),
                host: "198.51.100.7".into(),
                country: Some("NL".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(token.len(), 64);
    assert!(matches!(
        p.add_server(&owner, fra()).await,
        Err(PortalError::InvalidInput(_))
    ));
    assert_eq!(p.list_servers().await.unwrap().len(), 2);
    p.remove_server(&owner, "ams-1").await.unwrap();
    assert_eq!(
        p.remove_server(&owner, "ams-1").await,
        Err(PortalError::NotFound)
    );
    node_report(
        &c,
        &node_token,
        vec![SessionReport {
            device_id: nq.device.id.clone(),
            transport: "nqx-quic".into(),
            rx_bytes: 1,
            tx_bytes: 2,
            age_s: 3,
            rtt_ms: None,
        }],
    )
    .await;
    let sessions = p.list_sessions().await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].device_id, nq.device.id);
    assert!(p
        .control_audit(50)
        .await
        .unwrap()
        .iter()
        .any(|a| a.actor == "portal" && a.action == "device.suspend"));
    assert_eq!(p.check_ledger_invariant().await.unwrap(), vec![]);
}

/// The production path: `PortalApp::from_config` reads the token from
/// `[control] token_file` (written as `nyqorix-control init` writes
/// `portal_token_file`) and talks to the control plane as «portal».
#[tokio::test]
async fn portal_app_from_config_uses_the_portal_token_file() {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let token = nyqorix_control::service::new_token();
    let (c, node_token) = ready_control(&token).await;
    let telegram = MockTelegram::start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path(), &telegram.api_base(), None);
    config.control.url = c.admin.clone();
    let write = |path: &std::path::Path, value: &str, mode: u32| {
        let _ = std::fs::remove_file(path);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(path)
            .unwrap();
        // `nyqorix-control init` writes the token and a newline.
        std::io::Write::write_all(&mut f, format!("{value}\n").as_bytes()).unwrap();
    };
    write(
        &config.telegram.token_file,
        nyqorix_portal_core::testing::MOCK_BOT_TOKEN,
        0o600,
    );
    write(&config.control.token_file, &token, 0o600);

    let app = PortalApp::from_config(config.clone()).await.unwrap();
    let p = &app.portal;
    assert_eq!(p.control_status().await.unwrap().product, "Nyqorix VPN");
    let u = p
        .upsert_tg_user(
            &nyqorix_portal_core::domain::TgUser {
                id: 77,
                username: None,
                first_name: "Пётр".into(),
                last_name: None,
            },
            None,
        )
        .await
        .unwrap()
        .0;
    p.start_trial(u.id).await.unwrap();
    let d = p
        .add_device(u.id, "Планшет", Platform::Nyqorix)
        .await
        .unwrap();
    let cp = client(&c, ADMIN_TOKEN);
    let real = cp.list_devices(Some("tg:77")).await.unwrap();
    assert_eq!(real.len(), 1);
    assert_eq!(real[0].id, d.device.id);
    let audit = cp.audit(100).await.unwrap();
    assert!(audit
        .iter()
        .any(|a| a.action == "device.add" && a.actor == "portal"));
    let st = node_get_state(&c, &node_token).await;
    assert!(st
        .devices
        .iter()
        .any(|x| x.id == d.device.id && x.has_access()));
    drop(app);

    // A token file readable by others is refused before anything starts.
    std::fs::set_permissions(
        &config.control.token_file,
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let e = PortalApp::from_config(config.clone()).await.unwrap_err();
    assert!(format!("{e:#}").contains("chmod 600"), "{e:#}");

    // A token the control plane does not know: a Control error with the
    // HTTP status, a generic text for users, the token nowhere.
    write(&config.control.token_file, &"0".repeat(64), 0o600);
    let app = PortalApp::from_config(config).await.unwrap();
    let e = app.portal.control_status().await.unwrap_err();
    let PortalError::Control(msg) = &e else {
        panic!("{e:?}")
    };
    assert!(msg.contains("401"), "{msg}");
    assert!(!msg.contains(&"0".repeat(64)) && !msg.contains(&token));
    assert!(!e.user_message().contains("401"));
}
