//! End-to-end: the portal service exactly as `nyqorix-portal run` starts it
//! (configuration file, secret files, `PortalApp::from_config`, one HTTP
//! listener, the bot in long-polling mode, the scheduler) against
//!
//! * the **real control plane** (`nyqorix-control`, in-process on loopback
//!   ports, in-memory store, a separate «portal» token, one ready server),
//! * a **mock Telegram Bot API** (`MockTelegram`: records calls, serves
//!   `getUpdates`, simulates Stars payments).
//!
//! Scenario: `/start` → trial → Stars top-up (pre-checkout → payment, a
//! repeated delivery credits nothing) → renewal → a device (created in the
//! control plane with `owner = tg:<id>`, profile sent as photo + file) →
//! sign-in on the website with the bot's one-time link → the cabinet shows
//! the device → the owner signs in to the admin panel through the bot and
//! sends a message to the user (website → outbox → bot) → a non-owner gets
//! 403 and no admin link → expiry suspends the device in the control plane
//! → renewal resumes it → graceful shutdown.

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{COOKIE, LOCATION, SET_COOKIE};
use hyper::{HeaderMap, Method, Request};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use nyqorix_common::api::{NodeHealth, NodeReport, NodeState, ServerInfo};
use nyqorix_control::config::Config;
use nyqorix_control::http::{admin_router, node_router, App};
use nyqorix_control::service::Service;
use nyqorix_control::store::SqliteStore;
use nyqorix_portal::ops;
use nyqorix_portal_core::control::{ControlPlane, CpDevice, HttpControlPlane, NewServer};
use nyqorix_portal_core::domain::LedgerKind;
use nyqorix_portal_core::httpc::HttpClient;
use nyqorix_portal_core::testing::{
    tg_user, write_secret_files, MockTelegram, TgCall, CONTROL_TOKEN, OWNER_TG_ID,
};
use nyqorix_portal_core::util::SecretString;
use nyqorix_portal_core::{Money, PortalApp, PortalConfig};

/// Admin token of the in-process control plane (the portal never sees it).
const ADMIN_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";
const WAIT: Duration = Duration::from_secs(15);
const ANNA: i64 = 555_001;
/// Message id the test's button presses refer to (the bot edits it).
const MENU: i64 = 1;

// ---- the real control plane ------------------------------------------------------------

struct Control {
    admin: String,
    node: String,
}

async fn start_control() -> Control {
    let cfg: Config = toml::from_str("product_name = \"Nyqorix VPN\"").unwrap();
    let app = App::new(
        Service {
            store: Box::new(SqliteStore::in_memory().unwrap()),
            cfg,
        },
        ADMIN_TOKEN,
    )
    .with_portal_token(CONTROL_TOKEN);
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

fn server_info() -> ServerInfo {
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
        node_version: "e2e".into(),
        nqx_revision_min: 1,
        nqx_revision_max: 1,
    }
}

/// Registers server `fra-1` and reports its configuration as its node
/// would, so the control plane can issue profiles.
async fn ready_server(c: &Control) {
    let cp = HttpControlPlane::new(&c.admin, SecretString::new(ADMIN_TOKEN), HttpClient::new());
    let node_token = cp
        .add_server(&NewServer {
            id: "fra-1".into(),
            name: "Frankfurt".into(),
            host: "203.0.113.10".into(),
            country: Some("DE".into()),
        })
        .await
        .unwrap();
    let auth = format!("Bearer {node_token}");
    let r = HttpClient::new()
        .send(
            hyper::Method::GET,
            &format!("{}/node/v1/state", c.node),
            &[("authorization", auth.as_str())],
            Default::default(),
            WAIT,
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    let state: NodeState = serde_json::from_slice(&r.body).unwrap();
    let rep = NodeReport {
        server_id: "fra-1".into(),
        applied_revision: state.revision,
        uptime_s: 10,
        info: server_info(),
        sessions: vec![],
        health: NodeHealth::default(),
    };
    let r = HttpClient::new()
        .post_json(
            &format!("{}/node/v1/report", c.node),
            &[("authorization", auth.as_str())],
            &serde_json::to_value(&rep).unwrap(),
            WAIT,
        )
        .await
        .unwrap();
    assert_eq!(r.status, 204);
}

/// The control plane as its administrator sees it (admin token).
fn admin_cp(c: &Control) -> HttpControlPlane {
    HttpControlPlane::new(&c.admin, SecretString::new(ADMIN_TOKEN), HttpClient::new())
}

async fn devices_of(c: &Control, owner: &str) -> Vec<CpDevice> {
    admin_cp(c).list_devices(Some(owner)).await.unwrap()
}

// ---- HTTP ------------------------------------------------------------------------------

struct Resp {
    status: u16,
    headers: HeaderMap,
    body: String,
}

impl Resp {
    fn location(&self) -> &str {
        self.headers
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }

    /// `nq_session=<value>` from `Set-Cookie`.
    fn session_cookie(&self) -> Option<String> {
        self.headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|v| v.starts_with("nq_session=") && !v.starts_with("nq_session=;"))
            .map(|v| v.split(';').next().unwrap().to_string())
    }

    /// The hidden `csrf` field of the first form.
    fn csrf(&self) -> String {
        let at = self
            .body
            .find("name=\"csrf\" value=\"")
            .expect("page has a form with csrf");
        let rest = &self.body[at + "name=\"csrf\" value=\"".len()..];
        rest[..rest.find('"').unwrap()].to_string()
    }
}

async fn http(
    method: Method,
    url: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
    form: Option<&[(&str, &str)]>,
) -> Resp {
    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
    let mut req = Request::builder().method(method).uri(url);
    if let Some(c) = cookie {
        req = req.header(COOKIE, c);
    }
    if let Some(o) = origin {
        req = req.header("origin", o);
    }
    let body = match form {
        Some(f) => {
            req = req.header("content-type", "application/x-www-form-urlencoded");
            form_urlencoded(f)
        }
        None => String::new(),
    };
    let resp = tokio::time::timeout(
        WAIT,
        client.request(req.body(Full::new(Bytes::from(body))).unwrap()),
    )
    .await
    .expect("HTTP request timed out")
    .expect("HTTP request");
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    Resp {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

fn form_urlencoded(pairs: &[(&str, &str)]) -> String {
    fn enc(s: &str) -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                b' ' => "+".into(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    }
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

// ---- helpers ---------------------------------------------------------------------------

async fn until<F, Fut>(what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if cond().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// Calls of the bot to `chat` that carry a text or caption containing `needle`.
fn texts_with(tg: &MockTelegram, chat: i64, needle: &str) -> Vec<TgCall> {
    tg.calls_to_chat(chat)
        .into_iter()
        .filter(|c| c.ok && c.text().is_some_and(|t| t.contains(needle)))
        .collect()
}

/// The newest `/auth/link?t=` URL button the bot sent to `chat`.
fn last_login_url(tg: &MockTelegram, chat: i64) -> Option<String> {
    tg.calls_to_chat(chat)
        .into_iter()
        .rev()
        .flat_map(|c| c.buttons())
        .filter_map(|b| b.get("url").and_then(|u| u.as_str()).map(str::to_string))
        .find(|u| u.contains("/auth/link?t="))
}

/// Signs in with a one-time link like a browser: the page, then the
/// «Войти» form. Returns the redirect target and the session cookie.
async fn sign_in(url: &str, origin: &str) -> (String, String) {
    let page = http(Method::GET, url, None, None, None).await;
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.body.contains("Войти"));
    let token = url.split("t=").nth(1).unwrap();
    let post = http(
        Method::POST,
        &format!("{origin}/auth/link"),
        None,
        Some(origin),
        Some(&[("t", token)]),
    )
    .await;
    assert_eq!(post.status, 303, "{}", post.body);
    let cookie = post.session_cookie().expect("session cookie");
    (post.location().to_string(), cookie)
}

fn write_config(path: &Path, dir: &Path, port: u16, control: &str, tg_api: &str) {
    let text = format!(
        r#"# portal.toml written by the end-to-end test
listen = "127.0.0.1:{port}"
public_url = "http://127.0.0.1:{port}"
database = "{db}"
data_dir = "{dir}"

[control]
url = "{control}"
token_file = "{dir}/control.token"

[telegram]
token_file = "{dir}/bot.token"
mode = "polling"
api_base = "{tg_api}"
owners = [{OWNER_TG_ID}]

[payments.stars]
enabled = true
"#,
        db = dir.join("portal.db").display(),
        dir = dir.display(),
    );
    std::fs::write(path, text).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bot_site_admin_and_control_plane_end_to_end() {
    // --- the world: control plane with a ready server, mock Telegram -----------------
    let control = start_control().await;
    ready_server(&control).await;
    let tg = MockTelegram::start().await;

    // --- the portal, started like `nyqorix-portal init` + `run` --------------------------
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let site = format!("http://127.0.0.1:{port}");
    let config_path = dir.path().join("portal.toml");
    write_config(
        &config_path,
        dir.path(),
        port,
        &control.admin,
        &tg.api_base(),
    );
    let config = PortalConfig::load(&config_path).unwrap();
    write_secret_files(&config).unwrap();
    assert!(ops::check_config(&config_path).is_ok());
    let init = ops::init(&config_path, &[]).await.unwrap();
    assert_eq!(init.owners_registered, vec![OWNER_TG_ID]);
    let app = PortalApp::from_config(config).await.unwrap();
    assert_eq!(app.bot_username, "nyqorix_test_bot", "name from getMe");
    let running = nyqorix_portal::start(app.clone(), listener).await.unwrap();
    assert_eq!(running.addr.port(), port);
    let portal = &app.portal;

    // Start-up: the bot drops any webhook and sets its commands.
    until("deleteWebhook + setMyCommands", || async {
        tg.call_count("deleteWebhook") >= 1 && tg.call_count("setMyCommands") == 1
    })
    .await;
    let health = http(Method::GET, &format!("{site}/healthz"), None, None, None).await;
    assert_eq!(health.status, 200);
    assert!(health.body.contains("ok"));
    let landing = http(Method::GET, &format!("{site}/"), None, None, None).await;
    assert_eq!(landing.status, 200);
    assert!(landing.body.contains("Nyqorix VPN"));
    // Polling mode: the webhook path is not served.
    let wh = http(
        Method::POST,
        &format!("{site}/tg/webhook"),
        None,
        None,
        Some(&[]),
    )
    .await;
    assert_ne!(wh.status, 200);

    // --- /start → main menu ---------------------------------------------------------------
    let anna = tg_user(ANNA, "Анна");
    tg.push_text(&anna, "/start");
    until("main menu", || async {
        !texts_with(&tg, ANNA, "Nyqorix VPN").is_empty()
    })
    .await;
    let user = portal.user_by_tg(ANNA).await.unwrap();
    assert_eq!(user.first_name.as_deref(), Some("Анна"));

    // --- trial ----------------------------------------------------------------------------
    tg.push_callback(&anna, "trial", MENU);
    until("trial started", || async {
        portal
            .account_overview(user.id)
            .await
            .unwrap()
            .subscription
            .is_some_and(|s| s.active && s.is_trial)
    })
    .await;

    // --- Stars top-up: invoice → pre_checkout_query → successful_payment -------------------
    tg.push_callback(&anna, "tp:30000:stars", MENU);
    let inv = tg.wait_for_calls("sendInvoice", 1, WAIT).await;
    assert_eq!(inv[0].params["currency"], "XTR");
    let payload = inv[0].params["payload"].as_str().unwrap().to_string();
    let stars = inv[0].params["prices"][0]["amount"].as_i64().unwrap();
    let sim = tg.pay_last_invoice(&anna).unwrap();
    until("balance credited", || async {
        portal.user_by_tg(ANNA).await.unwrap().balance == Money::rubles(300)
    })
    .await;
    let ans = tg.last_call("answerPreCheckoutQuery").unwrap();
    assert_eq!(ans.params["ok"], true);
    // Telegram delivers the same payment again: nothing more is credited.
    let again = tg.push_successful_payment(&anna, &payload, "XTR", stars, &sim.charge_id);
    until("repeated payment processed", || async {
        portal
            .kv_get("bot_offset")
            .await
            .unwrap()
            .and_then(|v| v.parse::<i64>().ok())
            .is_some_and(|o| o > again)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        portal.user_by_tg(ANNA).await.unwrap().balance,
        Money::rubles(300)
    );
    let topups = portal
        .ledger(user.id, 50)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == LedgerKind::Topup)
        .count();
    assert_eq!(topups, 1, "credited once");

    // --- renewal: the quote names the kind and the price before the button -----------------
    let trial_end = portal
        .account_overview(user.id)
        .await
        .unwrap()
        .subscription
        .unwrap()
        .expires_at;
    tg.push_callback(&anna, "sub:q:standard:1", MENU);
    until("renewal quote", || async {
        tg.calls_to_chat(ANNA).iter().any(|c| {
            c.text().is_some_and(|t| t.contains("Продление подписки"))
                && c.button_data().contains(&"sub:ok:standard:1".to_string())
        })
    })
    .await;
    tg.push_callback(&anna, "sub:ok:standard:1", MENU);
    until("renewed", || async {
        portal.user_by_tg(ANNA).await.unwrap().balance == Money::rubles(101)
    })
    .await;
    let sub = portal
        .account_overview(user.id)
        .await
        .unwrap()
        .subscription
        .unwrap();
    assert_eq!(sub.expires_at, trial_end + 30 * 86_400);
    assert!(!sub.is_trial);

    // --- a device: created in the real control plane with the owner -----------------------
    tg.push_callback(&anna, "dv:add:nyqorix", MENU);
    until("profile sent as photo and file", || async {
        tg.calls_to_chat(ANNA)
            .iter()
            .any(|c| c.method == "sendPhoto" && c.ok)
            && tg
                .calls_to_chat(ANNA)
                .iter()
                .any(|c| c.method == "sendDocument" && c.ok)
    })
    .await;
    let owner_label = format!("tg:{ANNA}");
    let cp_devices = devices_of(&control, &owner_label).await;
    assert_eq!(cp_devices.len(), 1, "{cp_devices:?}");
    assert!(!cp_devices[0].suspended);
    let ov = portal.account_overview(user.id).await.unwrap();
    assert_eq!(ov.devices.len(), 1);
    assert_eq!(ov.devices[0].id, cp_devices[0].id);
    let device_name = ov.devices[0].name.clone();
    // The messages with keys are scheduled for deletion.
    let due = portal.db().with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM scheduled_deletes WHERE chat_id = ?1",
            [ANNA],
            |r| r.get::<_, i64>(0),
        )
    });
    assert!(due.unwrap() >= 2);

    // --- the website: one-time link from the bot → cabinet ---------------------------------
    tg.push_text(&anna, "/cabinet");
    until("cabinet link", || async {
        last_login_url(&tg, ANNA).is_some()
    })
    .await;
    let url = last_login_url(&tg, ANNA).unwrap();
    assert!(url.starts_with(&format!("{site}/auth/link?t=")), "{url}");
    let (to, anna_cookie) = sign_in(&url, &site).await;
    assert_eq!(to, "/cabinet");
    let cab = http(
        Method::GET,
        &format!("{site}/cabinet"),
        Some(&anna_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(cab.status, 200);
    assert!(cab.body.contains("Стандарт"), "plan shown");
    assert!(cab.body.contains(&device_name), "device shown");
    // The link was spent.
    let again = http(
        Method::POST,
        &format!("{site}/auth/link"),
        None,
        Some(&site),
        Some(&[("t", url.split("t=").nth(1).unwrap())]),
    )
    .await;
    assert_ne!(again.status, 303);

    // --- the owner: admin link from the bot → admin panel → message to the user ------------
    let owner = tg_user(OWNER_TG_ID, "Ольга");
    tg.push_text(&owner, "/admin");
    until("admin link", || async {
        last_login_url(&tg, OWNER_TG_ID).is_some()
    })
    .await;
    let (to, owner_cookie) = sign_in(&last_login_url(&tg, OWNER_TG_ID).unwrap(), &site).await;
    assert_eq!(to, "/admin");
    let dash = http(
        Method::GET,
        &format!("{site}/admin"),
        Some(&owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(dash.status, 200);
    let users = http(
        Method::GET,
        &format!("{site}/admin/users"),
        Some(&owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(users.status, 200);
    assert!(users.body.contains("Анна"));
    let card_url = format!("{site}/admin/users/{}", user.id);
    let card = http(Method::GET, &card_url, Some(&owner_cookie), None, None).await;
    assert_eq!(card.status, 200);
    let csrf = card.csrf();
    // Without the CSRF token the action is refused.
    let refused = http(
        Method::POST,
        &format!("{card_url}/message"),
        Some(&owner_cookie),
        Some(&site),
        Some(&[("text", "без токена")]),
    )
    .await;
    assert_eq!(refused.status, 403);
    let sent = http(
        Method::POST,
        &format!("{card_url}/message"),
        Some(&owner_cookie),
        Some(&site),
        Some(&[("csrf", &csrf), ("text", "Привет из админки")]),
    )
    .await;
    assert_eq!(sent.status, 303, "{}", sent.body);
    until("admin message delivered by the bot", || async {
        !texts_with(&tg, ANNA, "Привет из админки").is_empty()
    })
    .await;
    assert!(texts_with(&tg, ANNA, "без токена").is_empty());

    // --- a non-owner: no admin panel ----------------------------------------------------
    let denied = http(
        Method::GET,
        &format!("{site}/admin"),
        Some(&anna_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(denied.status, 403);
    assert!(!denied.body.contains("Привет из админки"));
    let e = ops::login_link(portal, ANNA, true).await.unwrap_err();
    assert!(e.to_string().contains("нет прав администратора"), "{e}");
    let before = tg.calls_to_chat(ANNA).len();
    tg.push_text(&anna, "/admin");
    until("answer to /admin", || async {
        tg.calls_to_chat(ANNA).len() > before
    })
    .await;
    // Whatever the bot answered, an admin token was not created for her.
    let admin_tokens = portal.db().with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM login_tokens WHERE user_id = ?1 AND purpose = 'admin'",
            [user.id],
            |r| r.get::<_, i64>(0),
        )
    });
    assert_eq!(admin_tokens.unwrap(), 0);

    // --- expiry → suspended in the control plane → renewal → resumed ----------------------
    let owner_user = portal.user_by_tg(OWNER_TG_ID).await.unwrap();
    let now = portal.now();
    portal
        .admin_set_subscription(&owner_user, user.id, "standard", now - 60)
        .await
        .unwrap();
    let report = nyqorix_portal_core::scheduler::tick(portal, now).await;
    assert_eq!(report.subscriptions.expired, 1, "{report:?}");
    let d = devices_of(&control, &owner_label).await;
    assert!(d[0].suspended, "suspended in the control plane");
    portal
        .admin_adjust_balance(&owner_user, user.id, Money::rubles(200), "e2e")
        .await
        .unwrap();
    tg.push_callback(&anna, "sub:q:standard:1", MENU);
    tg.push_callback(&anna, "sub:ok:standard:1", MENU);
    until("resumed in the control plane", || async {
        devices_of(&control, &owner_label)
            .await
            .first()
            .is_some_and(|d| !d.suspended)
    })
    .await;
    until("the user is told access returns in seconds", || async {
        !texts_with(&tg, ANNA, "нескольких секунд").is_empty()
    })
    .await;

    // --- graceful shutdown ------------------------------------------------------------------
    running.shutdown();
    tokio::time::timeout(Duration::from_secs(30), running.wait())
        .await
        .expect("stops in time")
        .expect("clean stop");
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err(),
        "listener closed"
    );
}
