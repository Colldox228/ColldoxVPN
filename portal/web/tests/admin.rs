//! Admin area tests: access (403 for non-admins on every route, the admin
//! session, owner-only actions), CSRF, confirmation steps, the ledger and
//! the audit log of every change, node tokens shown once, the APK upload
//! (ZIP signature, size limit, SHA-256), broadcasts and messages, pages and
//! charts, settings and plans, HTML escaping.

mod common;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use common::{Resp, Session, Web};
use nyqorix_portal_core::domain::{
    BroadcastStatus, LedgerKind, Notification, PaymentStatus, Platform, Provider, TgUser, User,
};
use nyqorix_portal_core::testing::{TestApp, FAKE_SERVER_ID};
use nyqorix_portal_core::Money;

const SITE: &str = "https://vpn.example.com";

async fn site() -> Web {
    Web::with(TestApp::builder().public_url(SITE)).await
}

/// The owner with an admin session.
async fn owner(w: &Web) -> (User, Session) {
    let o = w.t.owner().await;
    let s = w.admin_login(&o).await;
    (o, s)
}

/// Text of the flash message a response sets.
fn flash(r: &Resp) -> String {
    let v = r.cookie_value("nq_flash").unwrap_or_default();
    let (_, t) = v.split_once('.').unwrap_or(("", ""));
    String::from_utf8(URL_SAFE_NO_PAD.decode(t).unwrap_or_default()).unwrap_or_default()
}

/// Follows a redirect carrying the flash cookie, as a browser would.
async fn follow(w: &Web, r: &Resp, s: &Session) -> Resp {
    let mut cookie = s.cookie.clone();
    if let Some(f) = r.cookie_value("nq_flash") {
        cookie.push_str(&format!("; nq_flash={f}"));
    }
    w.get_with_cookie(r.location(), &cookie).await
}

async fn audit_actions(w: &Web) -> Vec<(String, String, Option<String>, Option<String>)> {
    w.t.portal()
        .list_audit(1)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|e| (e.actor, e.action, e.target, e.details))
        .collect()
}

fn assert_no_inline_code(body: &str) {
    for (i, _) in body.match_indices("<script") {
        let tag = &body[i..i + body[i..].find('>').unwrap()];
        assert!(tag.contains("src="), "inline script: {tag}");
    }
    assert!(!body.contains("<style"), "inline <style>");
    assert!(!body.contains(" style=\""), "inline style attribute");
    assert!(!body.contains(" onclick="), "inline handler");
}

// ----------------------------------------------------------------- access

/// Every admin route with a sample path.
const GET_ROUTES: [&str; 13] = [
    "/admin",
    "/admin/users",
    "/admin/users/{uid}",
    "/admin/payments",
    "/admin/servers",
    "/admin/servers/fra-1",
    "/admin/sessions",
    "/admin/plans",
    "/admin/settings",
    "/admin/bot",
    "/admin/app",
    "/admin/audit",
    "/admin/payments?status=paid&provider=stars&page=2",
];

const POST_ROUTES: [&str; 21] = [
    "/admin/users/{uid}/balance",
    "/admin/users/{uid}/subscription",
    "/admin/users/{uid}/block",
    "/admin/users/{uid}/unblock",
    "/admin/users/{uid}/admin",
    "/admin/users/{uid}/devices/{dev}/suspend",
    "/admin/users/{uid}/devices/{dev}/resume",
    "/admin/users/{uid}/devices/{dev}/delete",
    "/admin/users/{uid}/message",
    "/admin/payments/{pay}/refund",
    "/admin/servers",
    "/admin/servers/fra-1/enable",
    "/admin/servers/fra-1/disable",
    "/admin/servers/fra-1/rotate-token",
    "/admin/servers/fra-1/remove",
    "/admin/plans",
    "/admin/settings",
    "/admin/bot/commands",
    "/admin/bot/texts",
    "/admin/bot/broadcast",
    "/admin/app/link",
];

/// A user with a subscription, a device and a paid Stars top-up; returns
/// `(user, device id, payment id)`.
async fn customer(w: &Web, tg: i64, name: &str) -> (User, String, String) {
    let p = w.t.portal();
    let u = w.t.user(tg, name).await;
    let paid = w.t.topup_stars(u.id, Money::rubles(300)).await.unwrap();
    w.t.subscribe(u.id, "standard", 1).await;
    let dev = p
        .add_device(u.id, "Телефон", Platform::Nyqorix)
        .await
        .unwrap();
    (
        p.user_by_id(u.id).await.unwrap(),
        dev.device.id,
        paid.payment.id,
    )
}

fn fill(route: &str, uid: i64, dev: &str, pay: &str) -> String {
    route
        .replace("{uid}", &uid.to_string())
        .replace("{dev}", dev)
        .replace("{pay}", pay)
}

#[tokio::test]
async fn non_admins_get_403_on_every_admin_route() {
    let w = site().await;
    let (victim, dev, pay) = customer(&w, 501, "Вера").await;
    let (_, s) = w.user_session(502, "Пётр").await;
    // The same user also gets an admin-flagged attempt refused by the core.
    assert!(w
        .t
        .portal()
        .create_session(w.t.user(502, "Пётр").await.id, true, None, None)
        .await
        .is_err());
    for r in GET_ROUTES {
        let path = fill(r, victim.id, &dev, &pay);
        let resp = w.get(&path, Some(&s)).await;
        assert_eq!(resp.status, StatusCode::FORBIDDEN, "GET {path}");
        assert!(resp.body.contains("Нет доступа"), "GET {path}");
        assert!(!resp.body.contains(&victim.display_name()), "GET {path}");
    }
    let before = audit_actions(&w).await.len();
    for r in POST_ROUTES.iter().chain(["/admin/app"].iter()) {
        let path = fill(r, victim.id, &dev, &pay);
        let resp = w
            .submit(
                &path,
                &s,
                &[
                    ("confirm", "1"),
                    ("direction", "credit"),
                    ("amount", "100"),
                    ("reason", "x"),
                    ("on", "1"),
                    ("text", "x"),
                ],
            )
            .await;
        assert_eq!(resp.status, StatusCode::FORBIDDEN, "POST {path}");
    }
    // Nothing changed.
    let v = w.t.portal().user_by_id(victim.id).await.unwrap();
    assert_eq!(v.balance, victim.balance);
    assert!(!v.blocked && !v.is_admin);
    assert_eq!(audit_actions(&w).await.len(), before);
    assert!(w.t.fake().device(&dev).is_some_and(|d| !d.suspended));

    // Without a session: to the admin sign-in.
    for r in GET_ROUTES {
        let path = fill(r, victim.id, &dev, &pay);
        let resp = w.get(&path, None).await;
        assert_eq!(resp.status, StatusCode::SEE_OTHER, "{path}");
        assert_eq!(resp.location(), "/login?scope=admin");
    }
    let resp = w
        .post(
            &fill(POST_ROUTES[0], victim.id, &dev, &pay),
            None,
            &[("amount", "1")],
        )
        .await;
    assert_eq!(resp.location(), "/login?scope=admin");
}

#[tokio::test]
async fn admin_area_needs_an_admin_session() {
    let w = site().await;
    let o = w.t.owner().await;
    // An ordinary cabinet session of the owner is not enough.
    let lk = w.login(&o).await;
    let r = w.get("/admin", Some(&lk)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "/login?scope=admin");
    assert!(flash(&r).contains("12 часов"));
    // The admin session works and lives 12 hours.
    let s = w.admin_login(&o).await;
    let r = w.get("/admin", Some(&s)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Сводка") && r.body.contains("Владелец"));
    w.t.advance(12 * 3600 + 1);
    let r = w.get("/admin", Some(&s)).await;
    assert_eq!(r.location(), "/login?scope=admin");
}

#[tokio::test]
async fn appointed_admins_work_but_only_owners_appoint() {
    let w = site().await;
    let (o, os) = owner(&w).await;
    let helper = w.t.user(600, "Помощник").await;
    let target = w.t.user(601, "Клиент").await;
    w.t.portal().set_admin(&o, helper.id, true).await.unwrap();
    let hs = w.admin_login(&helper).await;
    // A helper sees the admin area, but not the rights switch.
    let card = w
        .get(&format!("/admin/users/{}", target.id), Some(&hs))
        .await;
    assert_eq!(card.status, StatusCode::OK);
    assert!(card.body.contains("Администратор"));
    assert!(!card
        .body
        .contains(&format!("/admin/users/{}/admin", target.id)));
    let r = w
        .submit(
            &format!("/admin/users/{}/admin", target.id),
            &hs,
            &[("on", "1"), ("confirm", "1")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.body.contains("Только для владельцев"));
    assert!(!w.t.portal().user_by_id(target.id).await.unwrap().is_admin);

    // The owner: confirmation first, then the change (audited).
    let card = w
        .get(&format!("/admin/users/{}", target.id), Some(&os))
        .await;
    assert!(card
        .body
        .contains(&format!("/admin/users/{}/admin", target.id)));
    let r = w
        .submit(
            &format!("/admin/users/{}/admin", target.id),
            &os,
            &[("on", "1")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Назначить") && r.body.contains("name=\"confirm\" value=\"1\""));
    assert!(!w.t.portal().user_by_id(target.id).await.unwrap().is_admin);
    let r = w
        .submit(
            &format!("/admin/users/{}/admin", target.id),
            &os,
            &[("on", "1"), ("confirm", "1")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(w.t.portal().user_by_id(target.id).await.unwrap().is_admin);
    let log = audit_actions(&w).await;
    assert_eq!(log[0].0, format!("admin:{}", o.tg_id));
    assert_eq!(log[0].1, "user.admin_grant");
    assert_eq!(log[0].2.as_deref(), Some(target.id.to_string().as_str()));

    // Revoking ends the helper's admin session at once.
    w.submit(
        &format!("/admin/users/{}/admin", helper.id),
        &os,
        &[("on", "0"), ("confirm", "1")],
    )
    .await;
    let r = w.get("/admin", Some(&hs)).await;
    assert_eq!(r.location(), "/login?scope=admin");
}

#[tokio::test]
async fn admin_posts_need_the_sessions_csrf_token() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    let u = w.t.user(700, "Анна").await;
    let path = format!("/admin/users/{}/balance", u.id);
    let form = [
        ("direction", "credit"),
        ("amount", "500"),
        ("reason", "тест"),
        ("confirm", "1"),
    ];
    // No token.
    let r = w.post(&path, Some(&s), &form).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // A wrong token.
    let mut f = vec![("csrf", "x".repeat(s.csrf.len()))];
    f.extend(form.iter().map(|(k, v)| (*k, v.to_string())));
    let f: Vec<(&str, &str)> = f.iter().map(|(k, v)| (*k, v.as_str())).collect();
    assert_eq!(
        w.post(&path, Some(&s), &f).await.status,
        StatusCode::FORBIDDEN
    );
    // The token of another (admin) session of the same owner.
    let other = w.admin_login(&w.t.owner().await).await;
    let mut f = vec![("csrf", other.csrf.as_str())];
    f.extend_from_slice(&form);
    assert_eq!(
        w.post(&path, Some(&s), &f).await.status,
        StatusCode::FORBIDDEN
    );
    // From another site.
    let mut f = vec![("csrf", s.csrf.as_str())];
    f.extend_from_slice(&form);
    let r = w
        .post_from(&path, Some(&s), &f, Some("https://evil.example"))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        w.t.portal().user_by_id(u.id).await.unwrap().balance,
        Money::ZERO
    );
    // The right token works.
    let r = w.submit(&path, &s, &form).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        w.t.portal().user_by_id(u.id).await.unwrap().balance,
        Money::rubles(500)
    );
}

// ------------------------------------------------------------------ users

#[tokio::test]
async fn balance_adjust_writes_ledger_and_audit() {
    let w = site().await;
    let (o, s) = owner(&w).await;
    let u = w.t.user(800, "Ирина").await;
    let p = w.t.portal();
    let path = format!("/admin/users/{}/balance", u.id);

    // Step 1: confirmation, nothing changes yet.
    let r = w
        .submit(
            &path,
            &s,
            &[
                ("direction", "credit"),
                ("amount", "150,50"),
                ("reason", "Компенсация <b>"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Начислить 150,50"), "{}", r.body);
    assert!(r.body.contains("Компенсация &#60;b&#62;"));
    assert!(p.ledger(u.id, 10).await.unwrap().is_empty());

    // Step 2: confirmed.
    let r = w
        .submit(
            &path,
            &s,
            &[
                ("direction", "credit"),
                ("amount", "150,50"),
                ("reason", "Компенсация <b>"),
                ("confirm", "1"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), format!("/admin/users/{}", u.id));
    assert!(flash(&r).contains("Теперь: 150,50"), "{}", flash(&r));
    let page = follow(&w, &r, &s).await;
    assert!(page.body.contains("Теперь: 150,50"));
    assert!(page.body.contains("Корректировка"));
    let l = p.ledger(u.id, 10).await.unwrap();
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].kind, LedgerKind::AdminAdjust);
    assert_eq!(l[0].delta, Money::from_minor(15_050));
    assert_eq!(l[0].note.as_deref(), Some("Компенсация <b>"));
    assert_eq!(l[0].actor, format!("admin:{}", o.tg_id));
    let log = audit_actions(&w).await;
    assert_eq!(log[0].0, format!("admin:{}", o.tg_id));
    assert_eq!(log[0].1, "balance.adjust");
    assert_eq!(log[0].2.as_deref(), Some(u.id.to_string().as_str()));
    assert!(log[0].3.as_deref().unwrap().contains("Компенсация"));

    // A debit may take the balance below zero (shown in red).
    let r = w
        .submit(
            &path,
            &s,
            &[
                ("direction", "debit"),
                ("amount", "200"),
                ("reason", "Ошибка"),
                ("confirm", "1"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        p.user_by_id(u.id).await.unwrap().balance,
        Money::from_minor(-4_950)
    );
    assert!(p.check_ledger_invariant().await.unwrap().is_empty());

    // The reason is required; the amount must be positive.
    for form in [
        [
            ("direction", "credit"),
            ("amount", "100"),
            ("reason", " "),
            ("confirm", "1"),
        ],
        [
            ("direction", "credit"),
            ("amount", "-5"),
            ("reason", "x"),
            ("confirm", "1"),
        ],
        [
            ("direction", "credit"),
            ("amount", "abc"),
            ("reason", "x"),
            ("confirm", "1"),
        ],
    ] {
        let r = w.submit(&path, &s, &form).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER);
        assert!(!flash(&r).is_empty());
    }
    assert_eq!(p.ledger(u.id, 10).await.unwrap().len(), 2);
}

#[tokio::test]
async fn subscription_block_devices_and_message() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    let p = w.t.portal();
    let (u, dev, _) = customer(&w, 900, "Глеб").await;
    let card = format!("/admin/users/{}", u.id);

    // Grant premium until a date (confirmation, then the change).
    let r = w
        .submit(
            &format!("{card}/subscription"),
            &s,
            &[("plan", "premium"), ("until", "2027-01-31")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Изменить подписку?") && r.body.contains("31.01.2027 23:59"));
    let r = w
        .submit(
            &format!("{card}/subscription"),
            &s,
            &[
                ("plan", "premium"),
                ("until", "2027-01-31"),
                ("confirm", "1"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", flash(&r));
    let sub = p.subscription(u.id).await.unwrap().unwrap();
    assert_eq!(sub.plan_id, "premium");
    assert_eq!(
        nyqorix_portal_core::util::format_datetime(sub.expires_at, 180),
        "31.01.2027 23:59"
    );

    // Device: suspend → resume → delete (delete needs confirmation).
    let base = format!("{card}/devices/{dev}");
    let r = w.submit(&format!("{base}/suspend"), &s, &[]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(w.t.fake().device(&dev).unwrap().suspended);
    let r = w.submit(&format!("{base}/resume"), &s, &[]).await;
    assert!(flash(&r).contains("нескольких секунд"));
    assert!(!w.t.fake().device(&dev).unwrap().suspended);
    let r = w.submit(&format!("{base}/delete"), &s, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Удалить устройство"));
    assert!(!w.t.fake().device(&dev).unwrap().is_revoked());
    let r = w
        .submit(&format!("{base}/delete"), &s, &[("confirm", "1")])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(w.t.fake().device(&dev).unwrap().is_revoked());
    assert!(p.list_devices(u.id).await.unwrap().is_empty());
    // Someone else's device through this user's card: not found.
    let (_, other_dev, _) = customer(&w, 901, "Чужой").await;
    let r = w
        .submit(&format!("{card}/devices/{other_dev}/suspend"), &s, &[])
        .await;
    assert!(flash(&r).contains("Не найдено"));
    assert!(!w.t.fake().device(&other_dev).unwrap().suspended);

    // Block: confirmation, then devices suspended; unblock resumes.
    let dev2 = p
        .add_device(u.id, "Ноутбук", Platform::Wireguard)
        .await
        .unwrap()
        .device
        .id;
    let r = w
        .submit(&format!("{card}/block"), &s, &[("reason", "спам")])
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!p.user_by_id(u.id).await.unwrap().blocked);
    w.submit(
        &format!("{card}/block"),
        &s,
        &[("reason", "спам"), ("confirm", "1")],
    )
    .await;
    let blocked = p.user_by_id(u.id).await.unwrap();
    assert!(blocked.blocked && blocked.blocked_reason.as_deref() == Some("спам"));
    assert!(w.t.fake().device(&dev2).unwrap().suspended);
    w.submit(&format!("{card}/unblock"), &s, &[]).await;
    assert!(!p.user_by_id(u.id).await.unwrap().blocked);
    assert!(!w.t.fake().device(&dev2).unwrap().suspended);

    // A message goes to the outbox.
    let r = w
        .submit(&format!("{card}/message"), &s, &[("text", "Привет <i>!")])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(flash(&r).contains("очередь"));
    let out = p.next_batch(50).await.unwrap();
    assert!(out.iter().any(|o| o.user_id == u.id
        && o.notification
            == Notification::AdminMessage {
                text: "Привет <i>!".into()
            }));

    let actions: Vec<String> = audit_actions(&w).await.into_iter().map(|a| a.1).collect();
    for a in [
        "subscription.set",
        "device.suspend",
        "device.resume",
        "device.delete",
        "user.block",
        "user.unblock",
        "user.message",
    ] {
        assert!(
            actions.iter().any(|x| x == a),
            "{a} not audited: {actions:?}"
        );
    }
}

#[tokio::test]
async fn pages_render_and_escape_user_input() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    let p = w.t.portal();
    let (evil, _) = p
        .upsert_tg_user(
            &TgUser {
                id: 1000,
                username: Some("x_script".into()),
                first_name: "<script>alert(1)</script>".into(),
                last_name: None,
            },
            None,
        )
        .await
        .unwrap();
    w.t.topup_stars(evil.id, Money::rubles(300)).await.unwrap();
    w.t.subscribe(evil.id, "standard", 1).await;
    p.add_device(evil.id, "<img src=x>", Platform::Wireguard)
        .await
        .unwrap();
    p.sample(w.t.now()).await.unwrap();
    for path in GET_ROUTES {
        let path = fill(path, evil.id, "", "");
        let r = w.get(&path, Some(&s)).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert_no_inline_code(&r.body);
        assert!(!r.body.contains("<script>alert"), "{path}");
        assert!(!r.body.contains("<img src=x>"), "{path}");
        assert!(r.body.contains("css/admin.css"), "{path}");
        assert_eq!(r.header("x-frame-options"), "DENY");
    }
    let card = w.get(&format!("/admin/users/{}", evil.id), Some(&s)).await;
    assert!(card
        .body
        .contains("&#60;script&#62;alert(1)&#60;/script&#62;"));
    assert!(card.body.contains("&#60;img src=x&#62;"));
    let list = w.get("/admin/users?q=x_script", Some(&s)).await;
    assert!(list.body.contains("&#60;script&#62;"));
    // Search by Telegram id.
    let list = w.get("/admin/users?q=1000", Some(&s)).await;
    assert!(list.body.contains(&format!("/admin/users/{}", evil.id)));
    // Unknown ids.
    assert_eq!(
        w.get("/admin/users/999999", Some(&s)).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.get("/admin/users/abc", Some(&s)).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.get("/admin/servers/nope", Some(&s)).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn dashboard_and_monitoring_draw_charts() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    let p = w.t.portal();
    // Empty: the charts still render (and say there is no data).
    let r = w.get("/admin", Some(&s)).await;
    assert_eq!(r.body.matches("<svg class=\"chart-svg\"").count(), 2);
    assert!(r.body.contains("Нет данных за этот период"));
    // A day of samples.
    let (_, dev, _) = customer(&w, 1100, "Олег").await;
    let start = w.t.now();
    for i in 0..60 {
        w.t.fake().clear_sessions();
        for _ in 0..(i % 5) {
            w.t.fake()
                .add_session(FAKE_SERVER_ID, &dev, 1000 * i, 5000 * i);
        }
        p.sample(start + i as i64 * 60).await.unwrap();
    }
    w.t.advance(60 * 60);
    let r = w.get("/admin", Some(&s)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("role=\"img\""));
    assert!(r.body.contains("class=\"chart-line\""));
    assert!(r.body.contains("Активные сессии за 24 часа"));
    for q in ["", "?range=7d"] {
        let r = w
            .get(&format!("/admin/servers/{FAKE_SERVER_ID}{q}"), Some(&s))
            .await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.body.matches("<svg class=\"chart-svg\"").count(), 3, "{q}");
        assert!(r.body.contains("Таблица значений"));
        assert!(r.body.contains("Передача (клиентам)"));
    }
    // Live sessions with the device name and its owner.
    w.t.fake().add_session(FAKE_SERVER_ID, &dev, 10, 20);
    let r = w.get("/admin/sessions", Some(&s)).await;
    assert!(r.body.contains("Телефон") && r.body.contains("Олег"));
}

// ----------------------------------------------------------------- servers

fn token_in(body: &str) -> String {
    let i = body.find("id=\"node-token\"").expect("token field");
    let v = &body[i..];
    let start = v.find("value=\"").unwrap() + 7;
    v[start..start + v[start..].find('"').unwrap()].to_string()
}

#[tokio::test]
async fn add_server_shows_the_node_token_once() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    let r = w
        .submit(
            "/admin/servers",
            &s,
            &[
                ("id", "ams-1"),
                ("name", "Amsterdam"),
                ("host", "198.51.100.20"),
                ("country", "nl"),
                ("control_url", "http://10.0.0.1:7801"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("cache-control").contains("no-store"));
    let token = token_in(&r.body);
    assert_eq!(token.len(), 64);
    assert!(r.body.contains("--server-id &#39;ams-1&#39;"));
    assert!(r.body.contains("--country NL"));
    assert!(r.body.contains("url = &#34;http://10.0.0.1:7801&#34;"));
    // Never again: not on the list, the server page, the audit log.
    for path in ["/admin/servers", "/admin/servers/ams-1", "/admin/audit"] {
        let page = w.get(path, Some(&s)).await;
        assert_eq!(page.status, StatusCode::OK, "{path}");
        assert!(!page.body.contains(&token), "{path}");
    }
    let log = audit_actions(&w).await;
    assert_eq!(log[0].1, "server.add");
    assert!(log
        .iter()
        .all(|e| !e.3.as_deref().unwrap_or("").contains(&token)));

    // A duplicate id: the form again with the error and the values.
    let r = w
        .submit(
            "/admin/servers",
            &s,
            &[
                ("id", "ams-1"),
                ("name", "Другой"),
                ("host", "198.51.100.21"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("value=\"Другой\""));
    // Invalid input.
    let r = w
        .submit(
            "/admin/servers",
            &s,
            &[("id", "bad id"), ("name", "X"), ("host", "198.51.100.22")],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("Код сервера"));

    // Rotating: confirmation first, then a new token, shown once.
    let r = w.submit("/admin/servers/ams-1/rotate-token", &s, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.body.contains("node-token"));
    let r = w
        .submit("/admin/servers/ams-1/rotate-token", &s, &[("confirm", "1")])
        .await;
    assert!(r.header("cache-control").contains("no-store"));
    let t2 = token_in(&r.body);
    assert_ne!(t2, token);
    assert!(r.body.contains("systemctl restart nyqorix-node"));

    // Disable (confirmed), enable, remove (confirmed).
    let r = w.submit("/admin/servers/ams-1/disable", &s, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Выключить сервер"));
    w.submit("/admin/servers/ams-1/disable", &s, &[("confirm", "1")])
        .await;
    let list = w.get("/admin/servers", Some(&s)).await;
    assert!(list.body.contains("Выключен"));
    w.submit("/admin/servers/ams-1/enable", &s, &[]).await;
    w.submit("/admin/servers/ams-1/remove", &s, &[("confirm", "1")])
        .await;
    assert_eq!(
        w.get("/admin/servers/ams-1", Some(&s)).await.status,
        StatusCode::NOT_FOUND
    );
    let actions: Vec<String> = audit_actions(&w).await.into_iter().map(|a| a.1).collect();
    for a in [
        "server.rotate_token",
        "server.disable",
        "server.enable",
        "server.remove",
    ] {
        assert!(actions.iter().any(|x| x == a), "{a}");
    }
}

// --------------------------------------------------------------- payments

#[tokio::test]
async fn stars_refund_needs_confirmation() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    let u = w.t.user(1200, "Лена").await;
    let paid = w.t.topup_stars(u.id, Money::rubles(300)).await.unwrap();
    let list = w.get("/admin/payments?status=paid", Some(&s)).await;
    assert!(list
        .body
        .contains(&format!("/admin/payments/{}/refund", paid.payment.id)));
    let path = format!("/admin/payments/{}/refund", paid.payment.id);
    let r = w.submit(&path, &s, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Вернуть 200 XTR?"), "{}", r.body);
    assert_eq!(w.t.telegram.call_count("refundStarPayment"), 0);
    let r = w.submit(&path, &s, &[("confirm", "1")]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", flash(&r));
    assert_eq!(w.t.telegram.call_count("refundStarPayment"), 1);
    let pay = w.t.portal().payment(&paid.payment.id).await.unwrap();
    assert_eq!(pay.status, PaymentStatus::Refunded);
    assert_eq!(
        w.t.portal().user_by_id(u.id).await.unwrap().balance,
        Money::ZERO
    );
    // A second refund is refused.
    let r = w.submit(&path, &s, &[("confirm", "1")]).await;
    assert!(flash(&r).contains("только оплаченный"));
    assert_eq!(w.t.telegram.call_count("refundStarPayment"), 1);
    // Filters.
    let r = w
        .get("/admin/payments?status=refunded&provider=stars", Some(&s))
        .await;
    assert!(r.body.contains("Возвращён"));
    let r = w.get("/admin/payments?status=pending", Some(&s)).await;
    assert!(r.body.contains("Ничего не найдено"));
    let r = w
        .get(&format!("/admin/payments?user={}", u.id), Some(&s))
        .await;
    assert!(r.body.contains("Платежи пользователя"));
    let _ = Provider::Stars;
}

// ---------------------------------------------------------------- the bot

#[tokio::test]
async fn broadcast_is_confirmed_then_queued_and_can_be_cancelled() {
    let w = site().await;
    let (o, s) = owner(&w).await;
    let p = w.t.portal();
    for i in 0..3 {
        w.t.user(1300 + i, "Получатель").await;
    }
    let text = "Новости <b>сервиса</b>\nвторая строка";
    let r = w
        .submit("/admin/bot/broadcast", &s, &[("text", text)])
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Новости &#60;b&#62;сервиса&#60;/b&#62;"));
    assert!(r.body.contains("Так увидит пользователь"));
    assert!(p.list_broadcasts(10).await.unwrap().is_empty());
    let r = w
        .submit(
            "/admin/bot/broadcast",
            &s,
            &[("text", text), ("confirm", "1")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let b = p.list_broadcasts(10).await.unwrap();
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].status, BroadcastStatus::Queued);
    assert_eq!(b[0].text, text);
    assert_eq!(b[0].total, 4, "three users and the owner");
    assert_eq!(b[0].created_by, format!("admin:{}", o.tg_id));
    assert!(flash(&r).contains("получателей — 4"));
    let page = w.get("/admin/bot", Some(&s)).await;
    assert!(page.body.contains("В очереди"));
    let r = w
        .submit(&format!("/admin/bot/broadcast/{}/cancel", b[0].id), &s, &[])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        p.broadcast(b[0].id).await.unwrap().status,
        BroadcastStatus::Cancelled
    );
    // Empty and too long texts are refused.
    let long = "я".repeat(3501);
    for t in ["  ", long.as_str()] {
        let r = w
            .submit("/admin/bot/broadcast", &s, &[("text", t), ("confirm", "1")])
            .await;
        assert!(flash(&r).contains("Текст рассылки"));
    }
    assert_eq!(p.list_broadcasts(10).await.unwrap().len(), 1);
    let actions: Vec<String> = audit_actions(&w).await.into_iter().map(|a| a.1).collect();
    assert!(actions.contains(&"broadcast.create".to_string()));
    assert!(actions.contains(&"broadcast.cancel".to_string()));
}

#[tokio::test]
async fn bot_commands_and_texts() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    let page = w.get("/admin/bot", Some(&s)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("@nyqorix_test_bot"));
    assert!(page.body.contains("Long polling"));
    // No commands yet: the standard list is offered.
    assert!(page.body.contains("/cabinet — Личный кабинет на сайте"));
    let r = w
        .submit(
            "/admin/bot/commands",
            &s,
            &[("commands", "/start — Меню\n/help - Помощь")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", flash(&r));
    let call = w.t.telegram.last_call("setMyCommands").unwrap();
    let cmds = call.params["commands"].to_string();
    assert!(
        cmds.contains("\"start\"") && cmds.contains("Помощь"),
        "{cmds}"
    );
    assert_eq!(audit_actions(&w).await[0].1, "bot.commands");
    let r = w
        .submit("/admin/bot/commands", &s, &[("commands", "/Bad — x")])
        .await;
    assert!(flash(&r).contains("Строка 1"));
    assert_eq!(w.t.telegram.call_count("setMyCommands"), 1);

    let r = w
        .submit(
            "/admin/bot/texts",
            &s,
            &[
                ("welcome_text", "Привет!\r\nЭто бот."),
                ("help_text", "Помощь"),
                ("terms_text", "Условия"),
                ("paysupport_text", "Оплата"),
                ("maintenance_text", "Работы"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let st = w.t.portal().settings().await.unwrap();
    assert_eq!(st.welcome_text, "Привет!\nЭто бот.");
    assert_eq!(st.maintenance_text, "Работы");
}

// ------------------------------------------------------- settings, plans

#[tokio::test]
async fn settings_are_validated_and_saved() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    let page = w.get("/admin/settings", Some(&s)).await;
    assert!(page.body.contains("value=\"1,50\""));
    let mut form = vec![
        ("trial_days", "5"),
        ("grace_hours", "6"),
        ("referral_percent", "15"),
        ("welcome_bonus", "75"),
        ("stars_rate", "1,80"),
        ("topup_amounts", "200; 500; 1 000"),
        ("topup_min", "100"),
        ("topup_max", "20 000"),
        ("profile_ttl", "30"),
        ("registration_open", "1"),
        ("support_contact", "@help_nyq"),
        ("brand_name", "Nyqorix VPN"),
        ("brand_tg", "@Nyqorix_vpn"),
        ("timezone", "240"),
    ];
    let r = w.submit("/admin/settings", &s, &form).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let st = w.t.portal().settings().await.unwrap();
    assert_eq!(st.trial_days, 5);
    assert_eq!(st.stars_rate_minor, 180);
    assert_eq!(st.topup_amounts_minor, vec![20_000, 50_000, 100_000]);
    assert_eq!(st.topup_max_minor, 2_000_000);
    assert!(!st.maintenance && st.registration_open);
    assert_eq!(st.timezone_offset_min, 240);
    assert_eq!(audit_actions(&w).await[0].1, "settings.update");

    // Invalid: shown again with the values and the core's message.
    form[0] = ("trial_days", "500");
    let r = w.submit("/admin/settings", &s, &form).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("Пробный период: от 0 до 90 дней"));
    assert!(r.body.contains("value=\"500\""));
    form[0] = ("trial_days", "-1");
    let r = w.submit("/admin/settings", &s, &form).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(w.t.portal().settings().await.unwrap().trial_days, 5);
}

#[tokio::test]
async fn plans_are_edited_and_created() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    let r = w
        .submit(
            "/admin/plans",
            &s,
            &[
                ("id", "standard"),
                ("name", "Стандарт+"),
                ("devices", "4"),
                ("sort", "10"),
                ("active", "1"),
                ("months", "1"),
                ("price", "219"),
                ("months", "3"),
                ("price", ""),
                ("months", "12"),
                ("price", "1 990"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", flash(&r));
    let p = w.t.portal().plan("standard").await.unwrap();
    assert_eq!(p.name, "Стандарт+");
    assert_eq!(p.devices, 4);
    assert_eq!(
        p.prices,
        vec![(1, Money::rubles(219)), (12, Money::rubles(1990))]
    );
    // New plan, withdrawn from sale.
    let r = w
        .submit(
            "/admin/plans",
            &s,
            &[
                ("id", "family"),
                ("name", "Семейный"),
                ("devices", "8"),
                ("months", "1"),
                ("price", "499"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(!w.t.portal().plan("family").await.unwrap().active);
    // No 1-month price: refused by the core.
    let r = w
        .submit(
            "/admin/plans",
            &s,
            &[
                ("id", "x"),
                ("name", "X"),
                ("devices", "1"),
                ("months", "3"),
                ("price", "1"),
            ],
        )
        .await;
    assert!(flash(&r).contains("1 месяц"));
    assert!(w.t.portal().plan("x").await.is_err());
}

// --------------------------------------------------------------- the APK

const BOUNDARY: &str = "----nqtestboundary7MA4YWxk";

fn multipart(parts: &[(&str, Option<&str>, &[u8])]) -> Vec<u8> {
    let mut b = Vec::new();
    for (name, file, data) in parts {
        b.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
        match file {
            Some(f) => b.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{f}\"\r\nContent-Type: application/vnd.android.package-archive\r\n\r\n"
                )
                .as_bytes(),
            ),
            None => b.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
            ),
        }
        b.extend_from_slice(data);
        b.extend_from_slice(b"\r\n");
    }
    b.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    b
}

async fn upload(w: &Web, s: &Session, body: Body, length: Option<u64>) -> Resp {
    let mut req = Request::post("/admin/app")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .header(header::ORIGIN, SITE)
        .header(header::COOKIE, s.cookie.clone());
    if let Some(n) = length {
        req = req.header(header::CONTENT_LENGTH, n);
    }
    w.send(req.body(body).unwrap()).await
}

fn downloads(w: &Web) -> Vec<String> {
    let dir = w.t.app.config.downloads_dir();
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[tokio::test]
async fn apk_upload_checks_signature_and_computes_sha256() {
    let w = site().await;
    let (o, s) = owner(&w).await;
    let apk: Vec<u8> = [b"PK\x03\x04".as_slice(), &[7u8; 300_000]].concat();
    let body = multipart(&[
        ("csrf", None, s.csrf.as_bytes()),
        ("version", None, b"1.5.0"),
        ("changelog", None, "- Быстрее\r\n- Лучше".as_bytes()),
        ("apk", Some("app-release.apk"), &apk),
    ]);
    let n = body.len() as u64;
    let r = upload(&w, &s, Body::from(body), Some(n)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert!(flash(&r).contains("1.5.0"));
    let st = w.t.portal().settings().await.unwrap();
    assert_eq!(st.app_file, "nyqorix-vpn-1.5.0.apk");
    assert_eq!(st.app_version, "1.5.0");
    assert_eq!(st.app_changelog, "- Быстрее\n- Лучше");
    assert_eq!(st.app_size, apk.len() as i64);
    assert_eq!(st.app_sha256, nyqorix_portal_core::util::sha256_hex(&apk));
    assert_eq!(downloads(&w), vec!["nyqorix-vpn-1.5.0.apk".to_string()]);
    let log = audit_actions(&w).await;
    assert_eq!(log[0].0, format!("admin:{}", o.tg_id));
    assert_eq!(log[0].1, "app.upload");
    // The public download serves it.
    let d = w.get("/download/nyqorix.apk", None).await;
    assert_eq!(d.status, StatusCode::OK);
    assert_eq!(d.body.len(), apk.len());
    let page = w.get("/admin/app", Some(&s)).await;
    assert!(page.body.contains(&st.app_sha256));

    // A newer version replaces the file.
    let apk2: Vec<u8> = [b"PK\x03\x04".as_slice(), b"second"].concat();
    let body = multipart(&[
        ("csrf", None, s.csrf.as_bytes()),
        ("version", None, b"1.6.0"),
        ("apk", Some("a.apk"), &apk2),
    ]);
    let r = upload(&w, &s, Body::from(body), None).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(downloads(&w), vec!["nyqorix-vpn-1.6.0.apk".to_string()]);

    // Not a ZIP: refused, nothing kept.
    let body = multipart(&[
        ("csrf", None, s.csrf.as_bytes()),
        ("version", None, b"9.9.9"),
        ("apk", Some("evil.apk"), b"MZ\x90\x00 this is not an apk"),
    ]);
    let r = upload(&w, &s, Body::from(body), None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("Это не APK"));
    assert_eq!(downloads(&w), vec!["nyqorix-vpn-1.6.0.apk".to_string()]);
    assert_eq!(w.t.portal().settings().await.unwrap().app_version, "1.6.0");
    // Too short to be a ZIP.
    let body = multipart(&[
        ("csrf", None, s.csrf.as_bytes()),
        ("version", None, b"9.9.9"),
        ("apk", Some("x.apk"), b"PK"),
    ]);
    assert_eq!(
        upload(&w, &s, Body::from(body), None).await.status,
        StatusCode::BAD_REQUEST
    );

    // CSRF: missing, wrong, or sent after the file.
    for parts in [
        vec![
            ("version", None, b"2.0".as_slice()),
            ("apk", Some("a.apk"), apk2.as_slice()),
        ],
        vec![
            ("csrf", None, b"nope".as_slice()),
            ("apk", Some("a.apk"), apk2.as_slice()),
        ],
        vec![
            ("apk", Some("a.apk"), apk2.as_slice()),
            ("csrf", None, s.csrf.as_bytes()),
        ],
    ] {
        let r = upload(&w, &s, Body::from(multipart(&parts)), None).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    // Version is required.
    let body = multipart(&[
        ("csrf", None, s.csrf.as_bytes()),
        ("apk", Some("a.apk"), &apk2),
    ]);
    let r = upload(&w, &s, Body::from(body), None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("Укажите версию"));
    assert_eq!(downloads(&w), vec!["nyqorix-vpn-1.6.0.apk".to_string()]);

    // A non-admin cannot upload (checked before the body is read).
    let (_, us) = w.user_session(1400, "Обычный").await;
    let body = multipart(&[
        ("csrf", None, us.csrf.as_bytes()),
        ("version", None, b"6.6.6"),
        ("apk", Some("a.apk"), &apk2),
    ]);
    assert_eq!(
        upload(&w, &us, Body::from(body), None).await.status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn apk_upload_over_200_mib_is_refused() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    // Declared too large: refused before reading.
    let r = upload(
        &w,
        &s,
        Body::from("x"),
        Some(nyqorix_portal_web::admin::APK_UPLOAD_BODY_LIMIT as u64 + 1),
    )
    .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(r.body.contains("Файл больше 200"));

    // Streamed without a length: cut off after 200 MiB (the route's body
    // limit), nothing kept.
    let head = {
        let mut h = Vec::new();
        h.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"csrf\"\r\n\r\n{}\r\n",
                s.csrf
            )
            .as_bytes(),
        );
        h.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"version\"\r\n\r\n7.0\r\n"
            )
            .as_bytes(),
        );
        h.extend_from_slice(format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"apk\"; filename=\"big.apk\"\r\n\r\nPK\x03\x04").as_bytes());
        h
    };
    let chunk = vec![0u8; 1024 * 1024];
    let chunks = 201usize;
    let stream = futures::stream::iter(
        std::iter::once(Ok::<_, std::io::Error>(head))
            .chain((0..chunks).map(move |_| Ok(chunk.clone())))
            .chain(std::iter::once(Ok(
                format!("\r\n--{BOUNDARY}--\r\n").into_bytes()
            ))),
    );
    let r = upload(&w, &s, Body::from_stream(stream), None).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.body);
    assert!(r.body.contains("Файл больше 200"));
    assert!(downloads(&w).is_empty(), "{:?}", downloads(&w));
    assert_eq!(w.t.portal().settings().await.unwrap().app_file, "");
}

#[tokio::test]
async fn app_link_and_file_removal() {
    let w = site().await;
    let (_, s) = owner(&w).await;
    let r = w
        .submit(
            "/admin/app/link",
            &s,
            &[
                ("url", "https://github.com/x/y/releases/download/v1/app.apk"),
                ("version", "1.0"),
                ("changelog", "Первый выпуск"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", flash(&r));
    let d = w.get("/download/nyqorix.apk", None).await;
    assert_eq!(d.status, StatusCode::FOUND);
    assert_eq!(
        d.location(),
        "https://github.com/x/y/releases/download/v1/app.apk"
    );
    let r = w
        .submit(
            "/admin/app/link",
            &s,
            &[("url", "javascript:alert(1)"), ("version", "1.0")],
        )
        .await;
    assert!(flash(&r).contains("https://"));
    assert_eq!(
        w.t.portal().settings().await.unwrap().app_external_url,
        "https://github.com/x/y/releases/download/v1/app.apk"
    );
}
