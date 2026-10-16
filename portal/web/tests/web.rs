//! Website tests: sign-in (widget, one-time links), sessions, CSRF and
//! `Origin`, security headers, rate limits, cabinet pages and flows (buy,
//! upgrade, trial, devices with one-time profiles, top-up redirects), the
//! CryptoBot webhook, downloads, and HTML escaping of user input.

mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, Request, StatusCode};
use common::{Resp, Session, Web};
use nyqorix_portal_core::domain::{LoginPurpose, PaymentStatus, Provider, TgUser};
use nyqorix_portal_core::testing::{TestApp, MOCK_BOT_TOKEN, MOCK_CRYPTOBOT_TOKEN, OWNER_TG_ID};
use nyqorix_portal_core::Money;

const SITE: &str = "https://vpn.example.com";

/// Query string of a Telegram Login Widget callback signed with the mock
/// bot token (or a wrong one).
fn widget_query(fields: &[(&str, &str)], token: &str) -> String {
    let mut m: BTreeMap<String, String> = fields
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let dcs = m
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let key = ring::hmac::Key::new(
        ring::hmac::HMAC_SHA256,
        &nyqorix_portal_core::util::sha256(token.as_bytes()),
    );
    m.insert(
        "hash".into(),
        hex::encode(ring::hmac::sign(&key, dcs.as_bytes()).as_ref()),
    );
    serde_urlencoded::to_string(&m).unwrap()
}

async fn public_site() -> Web {
    Web::with(TestApp::builder().public_url(SITE)).await
}

/// Follows a redirect carrying the flash cookie, as a browser would.
async fn follow(w: &Web, r: &Resp, s: &Session) -> Resp {
    let mut cookie = s.cookie.clone();
    if let Some(f) = r.cookie_value("nq_flash") {
        cookie.push_str(&format!("; nq_flash={f}"));
    }
    w.get_with_cookie(r.location(), &cookie).await
}

fn assert_security_headers(r: &Resp) {
    assert_eq!(r.header("content-security-policy"), nyqorix_portal_web::CSP);
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    assert_eq!(r.header("referrer-policy"), "same-origin");
    assert_eq!(r.header("x-frame-options"), "DENY");
}

// ---------------------------------------------------------------- sign-in

#[tokio::test]
async fn widget_login_checks_hash_and_age() {
    let w = public_site().await;
    let now = w.t.now();
    let fresh = (now - 60).to_string();
    let q = widget_query(
        &[
            ("id", "4242"),
            ("first_name", "Иван"),
            ("username", "ivan"),
            ("auth_date", &fresh),
        ],
        MOCK_BOT_TOKEN,
    );
    let r = w.get(&format!("/auth/telegram?{q}"), None).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(r.location(), "/cabinet");
    let c = r.set_cookie("nq_session").expect("session cookie");
    for flag in [
        "HttpOnly",
        "SameSite=Lax",
        "Path=/",
        "Secure",
        "Max-Age=2592000",
    ] {
        assert!(c.contains(flag), "{c}");
    }
    let u = w.t.portal().user_by_tg(4242).await.unwrap();
    assert_eq!(u.first_name.as_deref(), Some("Иван"));
    let s = Session {
        cookie: format!("nq_session={}", r.cookie_value("nq_session").unwrap()),
        csrf: String::new(),
    };
    let page = w.get("/cabinet", Some(&s)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Здравствуйте, Иван"));

    // Wrong signature (another bot's token) and a tampered field.
    let bad = widget_query(&[("id", "4243"), ("auth_date", &fresh)], "999:WRONG");
    let r = w.get(&format!("/auth/telegram?{bad}"), None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.set_cookie("nq_session").is_none());
    assert!(r.body.contains("Не удалось подтвердить вход"));
    let tampered = q.replace("4242", "4244");
    let r = w.get(&format!("/auth/telegram?{tampered}"), None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(w.t.portal().user_by_tg(4244).await.is_err());

    // Older than 24 h.
    let old = (now - 2 * 86_400).to_string();
    let q = widget_query(
        &[("id", "4245"), ("first_name", "А"), ("auth_date", &old)],
        MOCK_BOT_TOKEN,
    );
    let r = w.get(&format!("/auth/telegram?{q}"), None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.body.contains("устарели"));
    assert!(r.set_cookie("nq_session").is_none());

    // Admin scope: 1 hour, admins only; the scope parameter is not signed.
    let owner = OWNER_TG_ID.to_string();
    let two_h = (now - 7200).to_string();
    let q = widget_query(
        &[("id", &owner), ("first_name", "В"), ("auth_date", &two_h)],
        MOCK_BOT_TOKEN,
    );
    let r = w
        .get(&format!("/auth/telegram?scope=admin&{q}"), None)
        .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "too old for an admin session"
    );
    let r = w.get(&format!("/auth/telegram?{q}"), None).await;
    assert_eq!(r.location(), "/cabinet", "fine for the cabinet");
    let q = widget_query(
        &[("id", &owner), ("first_name", "В"), ("auth_date", &fresh)],
        MOCK_BOT_TOKEN,
    );
    let r = w
        .get(&format!("/auth/telegram?scope=admin&{q}"), None)
        .await;
    assert_eq!(r.location(), "/admin");
    assert!(r
        .set_cookie("nq_session")
        .unwrap()
        .contains("Max-Age=43200"));
    let q = widget_query(
        &[
            ("id", "4242"),
            ("first_name", "Иван"),
            ("auth_date", &fresh),
        ],
        MOCK_BOT_TOKEN,
    );
    let r = w
        .get(&format!("/auth/telegram?scope=admin&{q}"), None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "not an admin");
    assert!(r.set_cookie("nq_session").is_none());
}

#[tokio::test]
async fn referral_cookie_is_applied_on_first_widget_login() {
    let w = public_site().await;
    let referrer = w.t.user(500, "Реферер").await;
    let r = w.get(&format!("/?ref={}", referrer.ref_code), None).await;
    assert_eq!(r.status, StatusCode::OK);
    let c = r.set_cookie("nq_ref").expect("nq_ref cookie");
    assert!(
        c.contains(&referrer.ref_code) && c.contains("Max-Age=2592000"),
        "{c}"
    );
    // Junk codes are not remembered.
    let r = w.get("/?ref=%3Cscript%3E", None).await;
    assert!(r.set_cookie("nq_ref").is_none());

    let fresh = (w.t.now() - 10).to_string();
    let q = widget_query(
        &[("id", "501"), ("first_name", "Друг"), ("auth_date", &fresh)],
        MOCK_BOT_TOKEN,
    );
    let r = w
        .get_with_cookie(
            &format!("/auth/telegram?{q}"),
            &format!("nq_ref={}", referrer.ref_code),
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(
        r.set_cookie("nq_ref").unwrap().contains("Max-Age=0"),
        "cleared"
    );
    let friend = w.t.portal().user_by_tg(501).await.unwrap();
    assert_eq!(friend.referrer_id, Some(referrer.id));
}

#[tokio::test]
async fn one_time_link_is_confirmed_and_single_use() {
    let w = Web::new().await;
    let u = w.t.user(700, "Мария").await;
    let token =
        w.t.portal()
            .create_login_token(u.id, LoginPurpose::Lk)
            .await
            .unwrap();
    // GET only shows the button: link previews cannot spend the token.
    let r = w.get(&format!("/auth/link?t={token}"), None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("action=\"/auth/link\"") && r.body.contains(&token));
    assert!(r.set_cookie("nq_session").is_none());
    let r = w.get(&format!("/auth/link?t={token}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "still unused");

    let r = w.post("/auth/link", None, &[("t", &token)]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(r.location(), "/cabinet");
    let c = r.set_cookie("nq_session").unwrap();
    assert!(c.contains("HttpOnly") && c.contains("SameSite=Lax") && c.contains("Path=/"));
    assert!(!c.contains("Secure"), "plain http site: no Secure flag");
    let s = Session {
        cookie: format!("nq_session={}", r.cookie_value("nq_session").unwrap()),
        csrf: String::new(),
    };
    assert_eq!(w.get("/cabinet", Some(&s)).await.status, StatusCode::OK);

    // Second use.
    let r = w.post("/auth/link", None, &[("t", &token)]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("недействительна"));
    assert!(r.set_cookie("nq_session").is_none());
    // Junk.
    let r = w.get("/auth/link?t=%3Cx%3E", None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // An admin token opens an admin session.
    let owner = w.t.owner().await;
    let t2 =
        w.t.portal()
            .create_login_token(owner.id, LoginPurpose::Admin)
            .await
            .unwrap();
    let r = w.post("/auth/link", None, &[("t", &t2)]).await;
    assert_eq!(r.location(), "/admin");
    let raw = r.cookie_value("nq_session").unwrap();
    assert!(w.t.portal().session(&raw).await.unwrap().unwrap().admin);
}

#[tokio::test]
async fn secure_cookie_on_https_site_and_logout() {
    let w = public_site().await;
    let u = w.t.user(710, "Олег").await;
    let token =
        w.t.portal()
            .create_login_token(u.id, LoginPurpose::Lk)
            .await
            .unwrap();
    let r = w.post("/auth/link", None, &[("t", &token)]).await;
    assert!(r.set_cookie("nq_session").unwrap().contains("; Secure"));

    let s = w.login(&u).await;
    // Logout needs the CSRF token.
    let r = w.post("/logout", Some(&s), &[]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = w.submit("/logout", &s, &[]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "/");
    assert!(r.set_cookie("nq_session").unwrap().contains("Max-Age=0"));
    let r = w.get("/cabinet", Some(&s)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "/login");
}

// ---------------------------------------------------------------- web security

#[tokio::test]
async fn csrf_token_is_required() {
    let w = Web::new().await;
    let (u, s) = w.user_session(800, "Пётр").await;
    let r = w.post("/cabinet/plans/trial", Some(&s), &[]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = w
        .post("/cabinet/plans/trial", Some(&s), &[("csrf", "wrong-token")])
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Another session's token.
    let other = w.login(&u).await;
    let r = w
        .post("/cabinet/plans/trial", Some(&s), &[("csrf", &other.csrf)])
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(w.t.portal().subscription(u.id).await.unwrap().is_none());
    // No session: to the login page.
    let r = w
        .post("/cabinet/plans/trial", None, &[("csrf", &s.csrf)])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "/login");

    let r = w.submit("/cabinet/plans/trial", &s, &[]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(w.t.portal().subscription(u.id).await.unwrap().is_some());
}

#[tokio::test]
async fn cross_site_posts_are_refused() {
    let w = public_site().await;
    let (u, s) = w.user_session(810, "Анна").await;
    let form = [("csrf", s.csrf.as_str())];
    for origin in [
        Some("https://evil.example"),
        Some("null"),
        Some("http://vpn.example.com"),
        None,
    ] {
        let r = w
            .post_from("/cabinet/plans/trial", Some(&s), &form, origin)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{origin:?}");
        assert_security_headers(&r);
    }
    assert!(w.t.portal().subscription(u.id).await.unwrap().is_none());
    // Referer of the site is accepted when Origin is missing.
    let req = Request::post("/cabinet/plans/trial")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::REFERER, format!("{SITE}/cabinet/plans"))
        .header(header::COOKIE, s.cookie.clone())
        .body(Body::from(format!("csrf={}", s.csrf)))
        .unwrap();
    let r = w.send(req).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(w.t.portal().subscription(u.id).await.unwrap().is_some());
    // Sign-in by link is a POST too.
    let token =
        w.t.portal()
            .create_login_token(u.id, LoginPurpose::Lk)
            .await
            .unwrap();
    let r = w
        .post_from(
            "/auth/link",
            None,
            &[("t", &token)],
            Some("https://evil.example"),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn security_headers_everywhere() {
    let w = Web::new().await;
    let (_, s) = w.user_session(820, "Ира").await;
    for (path, sess) in [
        ("/", None),
        ("/download", None),
        ("/login", None),
        ("/healthz", None),
        ("/static/css/nyqorix.css", None),
        ("/no-such-page", None),
        ("/cabinet", Some(&s)),
    ] {
        let r = w.get(path, sess).await;
        assert_security_headers(&r);
    }
    assert!(!nyqorix_portal_web::CSP.contains("unsafe-inline"));
    let r = w.get("/no-such-page", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.body.contains("Страница не найдена"));
    // No inline scripts or styles in the pages.
    let r = w.get("/", None).await;
    assert!(!r.body.contains("<script>") && !r.body.contains("style=\""));
    assert!(r.body.contains("<script src=\"/static/js/app.js?v="));
}

#[tokio::test]
async fn rate_limits() {
    let w = Web::new().await;
    let from = |ip: [u8; 4]| {
        let mut req = Request::get("/auth/link?t=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((ip, 5000))));
        req
    };
    for _ in 0..10 {
        assert_eq!(w.send(from([203, 0, 113, 1])).await.status, StatusCode::OK);
    }
    let r = w.send(from([203, 0, 113, 1])).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(!r.header("retry-after").is_empty());
    assert_eq!(w.send(from([203, 0, 113, 2])).await.status, StatusCode::OK);
    // Behind the local proxy the forwarded address counts…
    let via_proxy = |client: &str| {
        let mut req = from([127, 0, 0, 1]);
        req.headers_mut()
            .insert("x-forwarded-for", client.parse().unwrap());
        req
    };
    for _ in 0..10 {
        assert_eq!(
            w.send(via_proxy("198.51.100.20")).await.status,
            StatusCode::OK
        );
    }
    assert_eq!(
        w.send(via_proxy("198.51.100.20")).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        w.send(via_proxy("198.51.100.21")).await.status,
        StatusCode::OK
    );
    // …but a remote client cannot pick its address with the header.
    let mut spoof = from([203, 0, 113, 1]);
    spoof
        .headers_mut()
        .insert("x-forwarded-for", "198.51.100.99".parse().unwrap());
    assert_eq!(w.send(spoof).await.status, StatusCode::TOO_MANY_REQUESTS);

    // Form posts: 60 per minute per session.
    let (u, s) = w.user_session(830, "Лев").await;
    w.t.subscribe(u.id, "standard", 1).await;
    for i in 0..60 {
        let r = w
            .submit("/cabinet/plans/autorenew", &s, &[("on", "1")])
            .await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "post {i}");
    }
    let r = w
        .submit("/cabinet/plans/autorenew", &s, &[("on", "1")])
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn form_bodies_are_limited() {
    let w = Web::new().await;
    let (_, s) = w.user_session(840, "Ян").await;
    let big = "x".repeat(70 * 1024);
    let r = w
        .submit("/cabinet/devices/add", &s, &[("name", &big)])
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
}

// ---------------------------------------------------------------- cabinet

#[tokio::test]
async fn cabinet_requires_a_session() {
    let w = Web::new().await;
    for p in [
        "/cabinet",
        "/cabinet/plans",
        "/cabinet/devices",
        "/cabinet/topup",
        "/cabinet/referral",
        "/cabinet/payments",
    ] {
        let r = w.get(p, None).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{p}");
        assert_eq!(r.location(), "/login");
    }
    let r = w.get_with_cookie("/cabinet", "nq_session=forged").await;
    assert_eq!(r.location(), "/login");
    // A blocked user's session stops working.
    let (u, s) = w.user_session(850, "Бан").await;
    let owner = w.t.owner().await;
    w.t.portal()
        .set_blocked(&owner, u.id, true, Some("спам"))
        .await
        .unwrap();
    assert_eq!(w.get("/cabinet", Some(&s)).await.location(), "/login");
}

#[tokio::test]
async fn cabinet_pages_render_for_a_seeded_user() {
    let w = public_site().await;
    let (u, s) = w.user_session(900, "Анна").await;
    w.t.topup_stars(u.id, Money::rubles(1000)).await.unwrap();
    w.t.portal().buy(u.id, "standard", 3).await.unwrap();
    w.t.portal()
        .add_device(
            u.id,
            "Телефон",
            nyqorix_portal_core::domain::Platform::Nyqorix,
        )
        .await
        .unwrap();
    w.t.user_with_start(901, "Друг", Some(&format!("ref_{}", u.ref_code)))
        .await;

    let pages: [(&str, &[&str]); 6] = [
        (
            "/cabinet",
            &[
                "Здравствуйте, Анна",
                "451\u{a0}₽",
                "Стандарт",
                "Телефон",
                "1<span class=\"kpi-of\"> из 3",
            ],
        ),
        (
            "/cabinet/plans",
            &[
                "Текущая подписка",
                "Ваш тариф",
                "Улучшить до «Премиум»",
                "Автопродление",
            ],
        ),
        (
            "/cabinet/devices",
            &[
                "Телефон",
                "Приложение Nyqorix VPN",
                "Добавить устройство",
                "1/3",
            ],
        ),
        (
            "/cabinet/topup",
            &[
                "Telegram Stars",
                "300\u{a0}₽",
                "200",
                "От 50\u{a0}₽ до 50\u{a0}000\u{a0}₽",
            ],
        ),
        (
            "/cabinet/referral",
            &[
                "1\u{a0}человек",
                &format!("https://t.me/nyqorix_test_bot?start=ref_{}", u.ref_code),
                &format!("{SITE}/?ref={}", u.ref_code),
            ],
        ),
        (
            "/cabinet/payments",
            &[
                "Telegram Stars",
                "667 XTR",
                "Оплачен",
                "Покупка",
                "549\u{a0}₽",
            ],
        ),
    ];
    for (path, needles) in pages {
        let r = w.get(path, Some(&s)).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert_eq!(r.header("cache-control"), "private, no-cache", "{path}");
        assert!(
            r.body.contains(&format!("value=\"{}\"", s.csrf)),
            "{path}: logout form has the CSRF token"
        );
        for n in needles {
            assert!(r.body.contains(n), "{path}: missing {n:?}");
        }
    }
}

#[tokio::test]
async fn buy_with_quote_confirmation() {
    let w = Web::new().await;
    let (u, s) = w.user_session(910, "Покупатель").await;
    w.t.credit(u.id, Money::rubles(1000)).await;
    let p = w.t.portal();

    let r = w
        .get("/cabinet/plans?plan=standard&months=3", Some(&s))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    for n in [
        "Новая подписка",
        "549\u{a0}₽",
        "451\u{a0}₽",
        "Оплатить 549\u{a0}₽ с баланса",
        "action=\"/cabinet/plans/buy\"",
        "name=\"price\" value=\"54900\"",
    ] {
        assert!(r.body.contains(n), "missing {n:?}");
    }
    assert!(
        p.subscription(u.id).await.unwrap().is_none(),
        "a quote buys nothing"
    );

    // The price went up between the quote and the click: nothing is bought.
    let r = w
        .submit(
            "/cabinet/plans/buy",
            &s,
            &[("plan", "standard"), ("months", "3"), ("price", "50000")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "/cabinet/plans?plan=standard&months=3");
    assert!(p.subscription(u.id).await.unwrap().is_none());
    let page = follow(&w, &r, &s).await;
    assert!(page.body.contains("Стоимость изменилась"));
    assert!(
        page.set_cookie("nq_flash").unwrap().contains("Max-Age=0"),
        "shown once"
    );

    let r = w
        .submit(
            "/cabinet/plans/buy",
            &s,
            &[("plan", "standard"), ("months", "3"), ("price", "54900")],
        )
        .await;
    assert_eq!(r.location(), "/cabinet");
    let sub = p.subscription(u.id).await.unwrap().unwrap();
    assert_eq!(sub.plan_id, "standard");
    assert_eq!(
        p.user_by_id(u.id).await.unwrap().balance,
        Money::rubles(451)
    );
    let page = follow(&w, &r, &s).await;
    assert!(
        page.body.contains("Подписка «Стандарт» оформлена до"),
        "{}",
        page.body
    );

    // Renewal of the same plan.
    let r = w
        .get("/cabinet/plans?plan=standard&months=1", Some(&s))
        .await;
    assert!(r.body.contains("Продление") && r.body.contains("199\u{a0}₽"));

    // A higher plan while active is an upgrade; months are ignored.
    let r = w
        .get("/cabinet/plans?plan=premium&months=12", Some(&s))
        .await;
    assert!(r.body.contains("Повышение тарифа"));
    assert!(r.body.contains("Выбранный срок не учитывается"));
    assert!(r.body.contains("action=\"/cabinet/plans/upgrade\""));
    assert!(!r.body.contains("2\u{a0}699\u{a0}₽ с баланса"));
    let q = p.quote_upgrade(u.id, "premium").await.unwrap();
    assert!(r.body.contains(&format!("Оплатить {} с баланса", q.price)));
    let r = w
        .submit(
            "/cabinet/plans/upgrade",
            &s,
            &[
                ("plan", "premium"),
                ("months", "0"),
                ("price", &q.price.minor().to_string()),
            ],
        )
        .await;
    assert_eq!(r.location(), "/cabinet");
    let after = p.subscription(u.id).await.unwrap().unwrap();
    assert_eq!(after.plan_id, "premium");
    assert_eq!(after.expires_at, sub.expires_at, "upgrade keeps the term");
    let page = follow(&w, &r, &s).await;
    assert!(page.body.contains("Тариф повышен до «Премиум»"));

    // A cheaper plan while active is refused at the quote.
    let r = w
        .get("/cabinet/plans?plan=standard&months=1", Some(&s))
        .await;
    assert!(r.body.contains("более дешёвый тариф"));
    assert!(!r.body.contains("action=\"/cabinet/plans/buy\""));

    // Auto-renewal toggle.
    let r = w
        .submit("/cabinet/plans/autorenew", &s, &[("on", "1")])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(p.subscription(u.id).await.unwrap().unwrap().auto_renew);
    w.submit("/cabinet/plans/autorenew", &s, &[("on", "0")])
        .await;
    assert!(!p.subscription(u.id).await.unwrap().unwrap().auto_renew);
}

#[tokio::test]
async fn not_enough_money_and_trial() {
    let w = Web::new().await;
    let (u, s) = w.user_session(920, "Новичок").await;
    let r = w
        .get("/cabinet/plans?plan=premium&months=12", Some(&s))
        .await;
    assert!(r.body.contains("Не хватает"));
    assert!(r.body.contains("/cabinet/topup?amount=269900"));
    assert!(!r.body.contains("action=\"/cabinet/plans/buy\""));
    let r = w
        .submit(
            "/cabinet/plans/buy",
            &s,
            &[("plan", "premium"), ("months", "12"), ("price", "269900")],
        )
        .await;
    let page = follow(&w, &r, &s).await;
    assert!(page.body.contains("Недостаточно средств"));
    assert!(w.t.portal().subscription(u.id).await.unwrap().is_none());

    // The suggested top-up amount is preselected.
    let r = w.get("/cabinet/topup?amount=269900", Some(&s)).await;
    assert!(r.body.contains("value=\"2699\""));

    // Trial.
    let r = w.get("/cabinet", Some(&s)).await;
    assert!(r.body.contains("Начать пробный период"));
    let r = w.submit("/cabinet/plans/trial", &s, &[]).await;
    assert_eq!(r.location(), "/cabinet/devices");
    let page = follow(&w, &r, &s).await;
    assert!(page.body.contains("Пробный период активирован"));
    let r = w.submit("/cabinet/plans/trial", &s, &[]).await;
    let page = follow(&w, &r, &s).await;
    assert!(page.body.contains("Пробный период уже использован"));
}

#[tokio::test]
async fn resumed_devices_are_announced_after_a_purchase() {
    let w = Web::new().await;
    let (u, s) = w.user_session(925, "Вернувшийся").await;
    w.t.subscribe(u.id, "standard", 1).await;
    w.t.portal()
        .add_device(
            u.id,
            "Телефон",
            nyqorix_portal_core::domain::Platform::Nyqorix,
        )
        .await
        .unwrap();
    w.t.advance(31 * 86_400);
    w.t.tick().await;
    assert!(
        w.t.portal()
            .subscription(u.id)
            .await
            .unwrap()
            .unwrap()
            .devices_suspended
    );
    assert_eq!(
        w.get("/cabinet", Some(&s)).await.location(),
        "/login",
        "30-day session over"
    );
    let s = w.login(&u).await;
    let r = w.get("/cabinet", Some(&s)).await;
    assert!(r.body.contains("Доступ приостановлен"));
    w.t.credit(u.id, Money::rubles(199)).await;
    let r = w
        .submit(
            "/cabinet/plans/buy",
            &s,
            &[("plan", "standard"), ("months", "1"), ("price", "19900")],
        )
        .await;
    let page = follow(&w, &r, &s).await;
    assert!(page
        .body
        .contains("восстановится в течение нескольких секунд"));
}

#[tokio::test]
async fn devices_and_one_time_profiles() {
    let w = Web::new().await;
    let (u, s) = w.user_session(930, "Дмитрий").await;
    // No subscription: refused.
    let r = w
        .submit(
            "/cabinet/devices/add",
            &s,
            &[("name", "Телефон"), ("platform", "nyqorix")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(follow(&w, &r, &s)
        .await
        .body
        .contains("Нет активной подписки"));
    w.t.subscribe(u.id, "standard", 1).await;

    let r = w
        .submit(
            "/cabinet/devices/add",
            &s,
            &[("name", "Телефон"), ("platform", "nyqorix")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.header("cache-control").contains("no-store"));
    for n in [
        "Профиль «Телефон» готов",
        "nyqorix://import/",
        "<svg",
        "data:application/octet-stream;base64,",
        "download=\"nyqorix-Телефон.nyqorix\"",
        "Показывается один раз",
    ] {
        assert!(r.body.contains(n), "missing {n:?}");
    }
    let fake = w.t.fake();
    let devs = fake.devices();
    assert_eq!(devs.len(), 1);
    assert_eq!(
        devs[0].owner.as_deref(),
        Some(format!("tg:{}", u.tg_id).as_str())
    );
    // The list never shows the profile again.
    let list = w.get("/cabinet/devices", Some(&s)).await;
    assert!(list.body.contains("Телефон"));
    assert!(!list.body.contains("nyqorix://import/") && !list.body.contains("data:application"));

    let r = w
        .submit(
            "/cabinet/devices/add",
            &s,
            &[("name", "Ноутбук"), ("platform", "wireguard")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("cache-control").contains("no-store"));
    assert!(
        r.body.contains("[Interface]") && r.body.contains("data:text/plain;charset=utf-8;base64,")
    );
    assert!(
        r.body.contains("download=\"nyqorix-Noutbuk.conf\""),
        "transliterated"
    );

    // Empty name → default; third device fills the plan; the fourth is refused.
    let r = w
        .submit(
            "/cabinet/devices/add",
            &s,
            &[("name", ""), ("platform", "nyqorix")],
        )
        .await;
    assert!(r.body.contains("Устройство 3"));
    let r = w
        .submit(
            "/cabinet/devices/add",
            &s,
            &[("name", "Лишнее"), ("platform", "nyqorix")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(follow(&w, &r, &s)
        .await
        .body
        .contains("Достигнут лимит устройств по тарифу (3)"));
    assert_eq!(fake.devices().len(), 3);
    let list = w.get("/cabinet/devices", Some(&s)).await;
    assert!(list.body.contains("Достигнут лимит устройств"));

    // Rename, reissue, delete.
    let id = w.t.portal().list_devices(u.id).await.unwrap()[0].id.clone();
    let r = w
        .submit(
            &format!("/cabinet/devices/{id}/rename"),
            &s,
            &[("name", "Рабочий телефон")],
        )
        .await;
    assert!(follow(&w, &r, &s)
        .await
        .body
        .contains("Имя устройства изменено"));
    assert_eq!(
        w.t.portal().device(u.id, &id).await.unwrap().name,
        "Рабочий телефон"
    );
    let r = w
        .submit(
            &format!("/cabinet/devices/{id}/rename"),
            &s,
            &[("name", "")],
        )
        .await;
    assert!(follow(&w, &r, &s)
        .await
        .body
        .contains("Имя устройства: от 1 до 32 символов"));
    let issued_before = fake.issued();
    let r = w
        .submit(&format!("/cabinet/devices/{id}/reissue"), &s, &[])
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("cache-control").contains("no-store"));
    assert!(r.body.contains("Новый профиль «Рабочий телефон»"));
    assert!(fake.issued() > issued_before);
    let r = w
        .submit(&format!("/cabinet/devices/{id}/delete"), &s, &[])
        .await;
    assert!(follow(&w, &r, &s).await.body.contains("Устройство удалено"));
    assert!(fake.device(&id).unwrap().revoked_at.is_some());
    assert_eq!(w.t.portal().list_devices(u.id).await.unwrap().len(), 2);

    // Someone else's device.
    let (_, other) = w.user_session(931, "Чужой").await;
    let mine = w.t.portal().list_devices(u.id).await.unwrap()[0].id.clone();
    let r = w
        .submit(&format!("/cabinet/devices/{mine}/delete"), &other, &[])
        .await;
    assert!(follow(&w, &r, &other).await.body.contains("Не найдено"));
    let r = w
        .submit(&format!("/cabinet/devices/{mine}/reissue"), &other, &[])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(fake.device(&mine).unwrap().revoked_at.is_none());
}

#[tokio::test]
async fn topup_redirects_to_the_payment_link() {
    let w = Web::with(TestApp::builder().cryptobot(true)).await;
    let (u, s) = w.user_session(940, "Плательщик").await;
    let r = w
        .submit(
            "/cabinet/topup",
            &s,
            &[("amount", "300"), ("custom", ""), ("method", "stars")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert!(
        r.location().starts_with("https://t.me/$MockInvoice"),
        "{}",
        r.location()
    );
    let inv = w.t.telegram.last_invoice().expect("createInvoiceLink");
    assert_eq!(inv.currency, "XTR");
    assert_eq!(inv.prices[0].amount, 200);
    let pay = w.t.portal().payment(&inv.payload).await.unwrap();
    assert_eq!(pay.user_id, u.id);
    assert_eq!(pay.amount, Money::rubles(300));
    assert_eq!(pay.status, PaymentStatus::Pending);

    // A custom amount wins over the preset.
    let r = w
        .submit(
            "/cabinet/topup",
            &s,
            &[("amount", "100"), ("custom", "750,50"), ("method", "stars")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let inv = w.t.telegram.last_invoice().unwrap();
    assert_eq!(
        w.t.portal().payment(&inv.payload).await.unwrap().amount,
        Money::from_minor(75_050)
    );

    // CryptoBot: its invoice link.
    let r = w
        .submit(
            "/cabinet/topup",
            &s,
            &[("amount", "500"), ("method", "cryptobot")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(
        r.location()
            .starts_with("https://t.me/CryptoTestnetBot?start="),
        "{}",
        r.location()
    );

    // Bad input.
    for (form, text) in [
        (
            vec![("amount", "abc"), ("method", "stars")],
            "Укажите сумму",
        ),
        (vec![("amount", "10"), ("method", "stars")], "от 50"),
        (
            vec![("amount", "300"), ("method", "manual")],
            "Выберите способ оплаты",
        ),
    ] {
        let r = w.submit("/cabinet/topup", &s, &form).await;
        assert_eq!(r.location(), "/cabinet/topup");
        assert!(follow(&w, &r, &s).await.body.contains(text), "{text}");
    }
    // Telegram refuses: a clear message, no redirect to nowhere.
    w.t.telegram
        .fail_next("createInvoiceLink", 400, "Bad Request: something", None);
    let r = w
        .submit(
            "/cabinet/topup",
            &s,
            &[("amount", "300"), ("method", "stars")],
        )
        .await;
    assert_eq!(r.location(), "/cabinet/topup");
    assert!(follow(&w, &r, &s)
        .await
        .body
        .contains("способ оплаты сейчас недоступен"));
}

#[tokio::test]
async fn cryptobot_webhook_signature_and_idempotency() {
    let w = Web::with(TestApp::builder().cryptobot(true).public_url(SITE)).await;
    let u = w.t.user(950, "Крипто").await;
    let pay =
        w.t.portal()
            .create_topup(u.id, Money::rubles(300), Provider::Cryptobot)
            .await
            .unwrap();
    let invoice_id: i64 = pay.provider_ref.as_deref().unwrap().parse().unwrap();
    let cb = w.t.cryptobot.as_ref().unwrap();
    cb.mark_paid(invoice_id, "USDT", "3.21");
    let (body, sig) = cb.webhook_paid(invoice_id);
    let hook = |body: Vec<u8>, sig: &str| {
        Request::post("/pay/cryptobot")
            .header(header::CONTENT_TYPE, "application/json")
            .header("crypto-pay-api-signature", sig)
            .body(Body::from(body))
            .unwrap()
    };
    // Wrong signature (another token) and a tampered body.
    let wrong = nyqorix_portal_core::payments::cryptobot::signature("other-token", &body);
    let r = w.send(hook(body.clone(), &wrong)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let mut tampered = body.clone();
    tampered.extend_from_slice(b" ");
    let r = w.send(hook(tampered, &sig)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        w.t.portal().user_by_id(u.id).await.unwrap().balance,
        Money::ZERO
    );

    // Correct: credited once, no Origin needed.
    let r = w.send(hook(body.clone(), &sig)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        w.t.portal().user_by_id(u.id).await.unwrap().balance,
        Money::rubles(300)
    );
    assert_eq!(
        w.t.portal().payment(&pay.id).await.unwrap().status,
        PaymentStatus::Paid
    );
    let r = w.send(hook(body.clone(), &sig)).await;
    assert_eq!(r.status, StatusCode::OK, "repeated delivery");
    assert_eq!(
        w.t.portal().user_by_id(u.id).await.unwrap().balance,
        Money::rubles(300)
    );
    assert!(MOCK_CRYPTOBOT_TOKEN.len() > 10);

    // CryptoBot not enabled.
    let plain = Web::new().await;
    let r = plain.send(hook(body, &sig)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn user_input_is_escaped_everywhere() {
    let w = public_site().await;
    let evil = "<script>alert(1)</script>";
    let (u, _) =
        w.t.portal()
            .upsert_tg_user(
                &TgUser {
                    id: 960,
                    username: Some("x\"onmouseover=\"alert(2)".into()),
                    first_name: evil.into(),
                    last_name: Some("<img src=x onerror=alert(3)>".into()),
                },
                None,
            )
            .await
            .unwrap();
    let s = w.login(&u).await;
    w.t.subscribe(u.id, "standard", 1).await;
    w.t.topup_stars(u.id, Money::rubles(100)).await.unwrap();
    let dev_name = "<b onclick=alert(4)>Тел</b>";
    let r = w
        .submit(
            "/cabinet/devices/add",
            &s,
            &[("name", dev_name), ("platform", "wireguard")],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let mut bodies = vec![("profile", r.body)];
    for p in [
        "/",
        "/download",
        "/cabinet",
        "/cabinet/plans",
        "/cabinet/devices",
        "/cabinet/topup",
        "/cabinet/referral",
        "/cabinet/payments",
        "/cabinet/plans?plan=%3Cscript%3E&months=1",
        "/no-such-%3Cscript%3E",
    ] {
        let r = w.get(p, Some(&s)).await;
        bodies.push((p, r.body));
    }
    for (p, b) in &bodies {
        for raw in ["<script>alert", "<img src=x", "<b onclick", "\"onmouseover"] {
            assert!(!b.contains(raw), "{p}: unescaped {raw:?}");
        }
    }
    let cabinet = &bodies.iter().find(|(p, _)| *p == "/cabinet").unwrap().1;
    assert!(cabinet.contains("&#60;script&#62;alert(1)&#60;/script&#62;"));
    let devices = &bodies
        .iter()
        .find(|(p, _)| *p == "/cabinet/devices")
        .unwrap()
        .1;
    assert!(devices.contains("&#60;b onclick=alert(4)&#62;Тел&#60;/b&#62;"));

    // The same through the widget sign-in.
    let fresh = (w.t.now() - 5).to_string();
    let q = widget_query(
        &[("id", "961"), ("first_name", evil), ("auth_date", &fresh)],
        MOCK_BOT_TOKEN,
    );
    let r = w.get(&format!("/auth/telegram?{q}"), None).await;
    let cookie = format!("nq_session={}", r.cookie_value("nq_session").unwrap());
    let page = w.get_with_cookie("/cabinet", &cookie).await;
    assert!(!page.body.contains("<script>alert"));
    assert!(page.body.contains("&#60;script&#62;"));
}

// ---------------------------------------------------------------- public

#[tokio::test]
async fn landing_and_download_pages() {
    let w = public_site().await;
    let r = w.get("/", None).await;
    assert_eq!(r.status, StatusCode::OK);
    for n in [
        "Стандарт",
        "Премиум",
        "199\u{a0}₽",
        "2\u{a0}699\u{a0}₽",
        "https://t.me/nyqorix_test_bot",
        "3\u{a0}дня бесплатно",
    ] {
        assert!(r.body.contains(n), "missing {n:?}");
    }
    for claim in ["без логов", "no logs", "обходит любые", "разблокирует всё"]
    {
        assert!(
            !r.body.to_lowercase().contains(claim),
            "dishonest claim {claim:?}"
        );
    }
    let r = w.get("/login", None).await;
    assert!(r.body.contains("data-telegram-login=\"nyqorix_test_bot\""));
    assert!(r
        .body
        .contains("data-auth-url=\"https://vpn.example.com/auth/telegram\""));
    assert!(r.body.contains("https://t.me/nyqorix_test_bot?start=login"));
    let r = w.get("/login?scope=admin", None).await;
    assert!(r.body.contains("auth/telegram?scope=admin"));
    assert!(r.body.contains("?start=admin"));
    // Local-only site: no widget, the bot link stays.
    let local = Web::new().await;
    let r = local.get("/login", None).await;
    assert!(!r.body.contains("telegram-widget.js"));
    assert!(r.body.contains("Войти через бота"));

    // No app uploaded yet.
    let r = w.get("/download", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Сборка скоро появится"));
    assert!(r
        .body
        .contains("https://apps.apple.com/app/wireguard/id1441195209"));
    assert_eq!(
        w.get("/download/nyqorix.apk", None).await.status,
        StatusCode::NOT_FOUND
    );

    let owner = w.t.owner().await;
    let set = |v: serde_json::Value| {
        let owner = owner.clone();
        let p = w.t.portal();
        async move {
            p.admin_update_settings(&owner, v.as_object().unwrap())
                .await
                .unwrap();
        }
    };
    set(serde_json::json!({"app_external_url": "https://github.com/example/releases/app.apk"}))
        .await;
    let r = w.get("/download/nyqorix.apk", None).await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert_eq!(r.location(), "https://github.com/example/releases/app.apk");

    let dir = w.t.dir.path().join("downloads");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("nyqorix-1.2.0.apk"), b"PK\x03\x04apk-bytes").unwrap();
    let sha = "ab".repeat(32);
    set(serde_json::json!({
        "app_file": "nyqorix-1.2.0.apk", "app_version": "1.2.0", "app_sha256": sha,
        "app_size": 25_480_000, "app_changelog": "- Первое\n- <script>x</script>"
    }))
    .await;
    let r = w.get("/download", None).await;
    for n in [
        "1.2.0",
        "24,2\u{a0}МБ",
        sha.as_str(),
        "Первое",
        "/download/nyqorix.apk",
    ] {
        assert!(r.body.contains(n), "missing {n:?}");
    }
    assert!(!r.body.contains("<script>x"));
    let r = w.get("/download/nyqorix.apk", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.header("content-type"),
        "application/vnd.android.package-archive"
    );
    assert_eq!(
        r.header("content-disposition"),
        "attachment; filename=\"nyqorix-vpn-1.2.0.apk\""
    );
    assert_eq!(r.body.as_bytes(), b"PK\x03\x04apk-bytes");
}

#[tokio::test]
async fn health_static_and_robots() {
    let w = Web::new().await;
    let r = w.get("/healthz", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body, "{\"status\":\"ok\"}");
    let r = w.get("/static/css/nyqorix.css", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), "text/css; charset=utf-8");
    assert!(r.header("cache-control").contains("max-age"));
    assert!(r.body.contains("#3DDC97"));
    for p in [
        "/static/js/app.js",
        "/static/img/logo.svg",
        "/static/favicon.svg",
        "/favicon.ico",
        "/robots.txt",
    ] {
        assert_eq!(w.get(p, None).await.status, StatusCode::OK, "{p}");
    }
    assert_eq!(
        w.get("/static/../Cargo.toml", None).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.get("/static/nope.css", None).await.status,
        StatusCode::NOT_FOUND
    );
    // Signed-in visitors go from /login to the cabinet.
    let (_, s) = w.user_session(970, "Гость").await;
    assert_eq!(w.get("/login", Some(&s)).await.location(), "/cabinet");
}
