//! A demo server with seeded data, for screenshots of the pages
//! (docs/images/portal). Not a test; run it explicitly:
//!
//! ```text
//! NQ_DEMO_PORT=18090 cargo test -p nyqorix-portal-web --test demo -- --ignored --nocapture
//! ```
//!
//! `GET /__demo/login?next=/cabinet` signs the browser in as the demo user
//! and redirects; `GET /__demo/profile?platform=nyqorix|wireguard` shows the
//! one-time profile page (a device is added through the real POST and
//! removed again afterwards); `GET /__demo/admin?next=/admin` signs in as
//! the owner with an admin session.
//!
//! With `NQ_DEMO_ADMIN=1` the data is extended for the admin area: a month
//! of users and payments, servers with a week of monitoring samples, live
//! sessions, broadcasts, a refund, a blocked user and an administrator.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use nyqorix_portal_core::domain::{AmountCheck, Platform, Provider, TgUser, User};
use nyqorix_portal_core::testing::TestApp;
use nyqorix_portal_core::{AppState, Money};
use serde::Deserialize;
use tower::ServiceExt;

#[derive(Clone)]
struct Demo {
    app: AppState,
    web: Router,
    user: User,
    admin: User,
    origin: String,
}

#[derive(Deserialize)]
struct LoginQ {
    next: Option<String>,
}

async fn demo_login(State(d): State<Demo>, Query(q): Query<LoginQ>) -> Response {
    let (raw, _) = d
        .app
        .portal
        .create_session(d.user.id, false, None, None)
        .await
        .unwrap();
    let next = q
        .next
        .filter(|n| n.starts_with('/') && !n.starts_with("//"))
        .unwrap_or_else(|| "/cabinet".into());
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, next),
            (
                header::SET_COOKIE,
                format!("nq_session={raw}; Path=/; HttpOnly; SameSite=Lax"),
            ),
        ],
    )
        .into_response()
}

async fn demo_admin(State(d): State<Demo>, Query(q): Query<LoginQ>) -> Response {
    let (raw, _) = d
        .app
        .portal
        .create_session(d.admin.id, true, None, None)
        .await
        .unwrap();
    let next = q
        .next
        .filter(|n| n.starts_with('/') && !n.starts_with("//"))
        .unwrap_or_else(|| "/admin".into());
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, next),
            (
                header::SET_COOKIE,
                format!("nq_session={raw}; Path=/; HttpOnly; SameSite=Lax"),
            ),
        ],
    )
        .into_response()
}

#[derive(Deserialize)]
struct ProfileQ {
    platform: Option<String>,
}

async fn demo_profile(State(d): State<Demo>, Query(q): Query<ProfileQ>) -> Response {
    let platform = q.platform.unwrap_or_else(|| "nyqorix".into());
    let name = if platform == "wireguard" {
        "MacBook"
    } else {
        "Планшет"
    };
    let (raw, csrf) = d
        .app
        .portal
        .create_session(d.user.id, false, None, None)
        .await
        .unwrap();
    let body = serde_urlencoded::to_string([
        ("csrf", csrf.as_str()),
        ("name", name),
        ("platform", platform.as_str()),
    ])
    .unwrap();
    let mut req = Request::post("/cabinet/devices/add")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::ORIGIN, d.origin.clone())
        .header(header::HOST, d.origin.trim_start_matches("http://"))
        .header(header::COOKIE, format!("nq_session={raw}"))
        .body(Body::from(body))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
    let resp = d.web.clone().oneshot(req).await.unwrap();
    // Free the slot again so the page can be shown many times.
    if let Ok(devs) = d.app.portal.list_devices(d.user.id).await {
        for dev in devs.iter().filter(|x| x.name == name) {
            let _ = d.app.portal.delete_device(d.user.id, &dev.id).await;
        }
    }
    resp
}

async fn seed(t: &TestApp) -> User {
    let p = t.portal();
    let owner = t.owner().await;
    // The app release shown on /download.
    let downloads = t.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join("nyqorix-1.4.0.apk"), b"PK\x03\x04demo").unwrap();
    let patch = serde_json::json!({
        "app_version": "1.4.0",
        "app_file": "nyqorix-1.4.0.apk",
        "app_size": 25_480_000,
        "app_sha256": "9f2c4be1d07a3e5f68b1c0d2e4a6f8091b3d5e7f9a1c3e5d7b9f0a2c4e6d8b13",
        "app_changelog": "- Быстрее переключение между WireGuard и NQX\n- Импорт профиля из файла .nyqorix\n- Понятные сообщения, когда подписка закончилась",
    });
    p.admin_update_settings(&owner, patch.as_object().unwrap())
        .await
        .unwrap();

    let (anna, _) = p
        .upsert_tg_user(
            &TgUser {
                id: 777_001,
                username: Some("anna_smirnova".into()),
                first_name: "Анна".into(),
                last_name: Some("Смирнова".into()),
            },
            None,
        )
        .await
        .unwrap();
    p.start_trial(anna.id).await.unwrap();
    t.advance(2 * 86_400);
    t.topup_stars(anna.id, Money::rubles(1000)).await.unwrap();
    t.advance(3600);
    p.buy(anna.id, "standard", 3).await.unwrap();
    p.add_device(anna.id, "Телефон", Platform::Nyqorix)
        .await
        .unwrap();
    t.advance(600);
    p.add_device(anna.id, "Ноутбук", Platform::Wireguard)
        .await
        .unwrap();
    t.advance(86_400);
    t.topup_stars(anna.id, Money::rubles(300)).await.unwrap();
    t.advance(3600);
    // An unpaid CryptoBot invoice (when CryptoBot is enabled).
    let _ = p
        .create_topup(anna.id, Money::rubles(500), Provider::Cryptobot)
        .await;
    // Friends who came with the referral link.
    for (i, name) in ["Игорь", "Мария", "Олег", "Светлана"].iter().enumerate()
    {
        let u = t
            .user_with_start(
                777_100 + i as i64,
                name,
                Some(&format!("ref_{}", anna.ref_code)),
            )
            .await;
        if i < 2 {
            t.topup_stars(u.id, Money::rubles(300 + 200 * i as i64))
                .await
                .unwrap();
        }
    }
    t.advance(5 * 86_400);
    p.user_by_id(anna.id).await.unwrap()
}

/// Deterministic pseudo-random numbers for the demo data.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n.max(1)
    }
}

const PEOPLE: [(&str, &str, &str); 28] = [
    ("Дмитрий", "Волков", "dvolkov"),
    ("Екатерина", "Орлова", "kate_orlova"),
    ("Алексей", "Морозов", "amorozov"),
    ("Ольга", "Кузнецова", "olga_k"),
    ("Сергей", "Павлов", "spavlov"),
    ("Наталья", "Соколова", "nsokolova"),
    ("Илья", "Лебедев", "ilya_lebedev"),
    ("Мария", "Новикова", "mnovikova"),
    ("Павел", "Козлов", "pkozlov"),
    ("Анастасия", "Егорова", "nastya_e"),
    ("Роман", "Фёдоров", "rfedorov"),
    ("Татьяна", "Михайлова", "tmikh"),
    ("Кирилл", "Андреев", "kandreev"),
    ("Юлия", "Васильева", "yulia_v"),
    ("Максим", "Зайцев", "mzaitsev"),
    ("Виктория", "Белова", "vbelova"),
    ("Артём", "Семёнов", "artem_s"),
    ("Ксения", "Голубева", "kgolubeva"),
    ("Никита", "Виноградов", "nvinogradov"),
    ("Полина", "Богданова", "polina_b"),
    ("Глеб", "Титов", "gtitov"),
    ("Алина", "Киселёва", "alina_k"),
    ("Тимур", "Ахмедов", "tahmedov"),
    ("Вера", "Щербакова", "vshcherb"),
    ("Степан", "Поляков", "spolyakov"),
    ("Дарья", "Медведева", "dmedvedeva"),
    ("Олег", "Романов", "oromanov"),
    ("Лиана", "Гусейнова", "liana_g"),
];

const DEVICE_NAMES: [(&str, Platform); 6] = [
    ("Телефон", Platform::Nyqorix),
    ("iPhone", Platform::Wireguard),
    ("Ноутбук", Platform::Wireguard),
    ("MacBook", Platform::Wireguard),
    ("Планшет", Platform::Nyqorix),
    ("Рабочий ПК", Platform::Wireguard),
];

/// A month of users, payments and purchases, then servers with a week of
/// monitoring samples and live sessions.
async fn seed_admin(t: &TestApp) {
    let p = t.portal();
    let (owner, _) = p
        .upsert_tg_user(
            &TgUser {
                id: nyqorix_portal_core::testing::OWNER_TG_ID,
                username: Some("arslan_nyqorix".into()),
                first_name: "Арслан".into(),
                last_name: Some("Буранбаев".into()),
            },
            None,
        )
        .await
        .unwrap();
    let mut rng = Lcg(20_261_016);
    let mut users: Vec<User> = Vec::new();
    let mut paid_stars: Vec<String> = Vec::new();
    let mut invoice = 5000;
    for day in 0..24 {
        let new_today = usize::from(rng.next(5) != 0) + usize::from(rng.next(4) == 0);
        for _ in 0..new_today {
            let i = users.len();
            if i >= PEOPLE.len() {
                break;
            }
            let (first, last, nick) = PEOPLE[i];
            let (u, _) = p
                .upsert_tg_user(
                    &TgUser {
                        id: 5_210_000 + i as i64 * 7919,
                        username: (i % 5 != 3).then(|| nick.to_string()),
                        first_name: first.into(),
                        last_name: Some(last.into()),
                    },
                    None,
                )
                .await
                .unwrap();
            users.push(u);
        }
        for _ in 0..(1 + rng.next(3)) {
            let u = &users[rng.next(users.len() as u64) as usize];
            let amount = Money::rubles([100, 300, 300, 500, 500, 1000][rng.next(6) as usize]);
            if rng.next(4) == 0 {
                if let Ok(pay) = p.create_topup(u.id, amount, Provider::Cryptobot).await {
                    invoice += 1;
                    let reference = pay
                        .provider_ref
                        .clone()
                        .unwrap_or_else(|| invoice.to_string());
                    if let Err(e) = p
                        .mark_paid(Provider::Cryptobot, &pay.id, &reference, AmountCheck::Skip)
                        .await
                    {
                        println!("cryptobot demo payment not marked paid: {e}");
                    }
                }
            } else if let Ok(out) = t.topup_stars(u.id, amount).await {
                paid_stars.push(out.payment.id.clone());
            }
        }
        // Some of them buy, others try the trial.
        let n = users.len();
        for u in users
            .iter()
            .skip(n.saturating_sub(4))
            .chain(users.iter().skip(day % 3).step_by(3).take(2))
        {
            let ov = p.account_overview(u.id).await.unwrap();
            if ov.subscription.as_ref().is_some_and(|s| s.active) {
                continue;
            }
            if ov.trial_available && rng.next(2) == 0 {
                let _ = p.start_trial(u.id).await;
            } else {
                let months = [1, 1, 3, 6, 12][rng.next(5) as usize];
                let plan = if rng.next(3) == 0 {
                    "premium"
                } else {
                    "standard"
                };
                if let Ok(q) = p.quote_buy(u.id, plan, months).await {
                    if !q.affordable() {
                        let rub = (q.missing().minor() + 9_999) / 10_000 * 100;
                        let _ = t.topup_stars(u.id, Money::rubles(rub)).await;
                    }
                    let _ = p.buy(u.id, plan, months).await;
                }
            }
            let ov = p.account_overview(u.id).await.unwrap();
            if ov.subscription.as_ref().is_some_and(|s| s.active) && ov.devices.is_empty() {
                let (name, platform) = DEVICE_NAMES[rng.next(6) as usize];
                let _ = p.add_device(u.id, name, platform).await;
                if rng.next(2) == 0 {
                    let (name, platform) = DEVICE_NAMES[rng.next(6) as usize];
                    let _ = p.add_device(u.id, name, platform).await;
                }
            }
        }
        t.advance(86_400 - 600 + rng.next(1200) as i64);
    }
    // Administrative history.
    let a = &users[4];
    p.admin_adjust_balance(
        &owner,
        a.id,
        Money::rubles(150),
        "Компенсация за перебой связи",
    )
    .await
    .unwrap();
    if let Some(id) = paid_stars.get(3) {
        let _ = p.admin_refund(&owner, id).await;
    }
    p.set_blocked(&owner, users[9].id, true, Some("Рассылка спама через VPN"))
        .await
        .unwrap();
    p.set_admin(&owner, users[1].id, true).await.unwrap();
    p.set_bot_blocked(users[13].id, true).await.unwrap();
    p.admin_set_subscription(&owner, users[6].id, "premium", t.now() + 45 * 86_400)
        .await
        .unwrap();
    let b = p
        .create_broadcast(
            &owner,
            "Вышла версия 1.4.0 приложения Nyqorix VPN: быстрее переключение между WireGuard и NQX и импорт профиля из файла. Обновите приложение в разделе «Приложение».",
        )
        .await
        .unwrap();
    p.broadcast_progress(b.id, i64::MAX / 2, b.total - 1, 1)
        .await
        .unwrap();
    p.finish_broadcast(b.id).await.unwrap();
    t.advance(3 * 3600);
    let b2 = p
        .create_broadcast(
            &owner,
            "Сегодня с 03:00 до 03:30 по Москве — плановые работы на сервере Helsinki. Остальные серверы работают как обычно.",
        )
        .await
        .unwrap();
    p.broadcast_progress(b2.id, 0, b2.total / 3, 0)
        .await
        .unwrap();
    let _ = t
        .app
        .telegram
        .set_my_commands(&[
            nyqorix_portal_core::telegram::BotCommand::new("start", "Главное меню"),
            nyqorix_portal_core::telegram::BotCommand::new("balance", "Баланс и пополнение"),
            nyqorix_portal_core::telegram::BotCommand::new("sub", "Подписка"),
            nyqorix_portal_core::telegram::BotCommand::new("devices", "Мои устройства"),
            nyqorix_portal_core::telegram::BotCommand::new("ref", "Пригласить друзей"),
            nyqorix_portal_core::telegram::BotCommand::new("app", "Скачать приложение"),
            nyqorix_portal_core::telegram::BotCommand::new("cabinet", "Личный кабинет на сайте"),
            nyqorix_portal_core::telegram::BotCommand::new("help", "Помощь"),
        ])
        .await;

    // Servers as nodes report them.
    let fake = t.fake();
    fake.add_fake_server("ams-1", "Amsterdam", "198.51.100.20");
    fake.add_fake_server("hel-1", "Helsinki", "192.0.2.30");
    for (id, cc, ip, warn) in [
        ("fra-1", "DE", "203.0.113.10", None),
        (
            "ams-1",
            "NL",
            "198.51.100.20",
            Some("kernel has IPv6 disabled: tunnels run IPv4-only (clients' IPv6 cannot leak because they get no IPv6 route)"),
        ),
        ("hel-1", "FI", "192.0.2.30", None),
    ] {
        fake.edit_server(id, |s| {
            s.country = Some(cc.into());
            s.info = Some(
                serde_json::from_value(serde_json::json!({
                    "wg_port": 51820, "wg_alt_ports": [443], "nqx_quic_port": 8443,
                    "nqx_tls_port": 8443, "public_ips": [ip], "node_version": "1.4.0",
                    "nqx_revision_min": 1, "nqx_revision_max": 2
                }))
                .unwrap(),
            );
            s.health = Some(
                serde_json::from_value(serde_json::json!({
                    "wireguard": "ok", "nqx": "ok", "firewall": "managed",
                    "warnings": warn.into_iter().collect::<Vec<_>>()
                }))
                .unwrap(),
            );
            s.applied_revision = 214;
        });
    }
    // Devices for sessions (real ones first, so that names resolve).
    let mut pool: Vec<String> = Vec::new();
    for u in users.iter().chain(std::iter::once(&owner)) {
        for d in p.list_devices(u.id).await.unwrap_or_default() {
            pool.push(d.id);
        }
    }
    let anna = p.user_by_tg(777_001).await.unwrap();
    for d in p.list_devices(anna.id).await.unwrap() {
        pool.push(d.id);
    }
    // Catch up with the real time, then a week of samples every 5 minutes.
    t.clock
        .set(nyqorix_portal_core::util::unix_now().max(t.now()));
    let now = t.now();
    let servers = [("fra-1", 9.0_f64), ("ams-1", 6.0), ("hel-1", 3.0)];
    let mut totals = [(0u64, 0u64); 3];
    let start = now - 7 * 86_400;
    let mut ts = start - start.rem_euclid(300);
    while ts <= now {
        fake.clear_sessions();
        let hour = ((ts + 3 * 3600).rem_euclid(86_400)) as f64 / 3600.0;
        let wave = 0.55 + 0.45 * ((hour - 15.0) / 24.0 * std::f64::consts::TAU).cos();
        for (si, (id, base)) in servers.iter().enumerate() {
            let hel_down = *id == "hel-1"
                && (ts > now - 2 * 3600 || (ts > now - 3 * 86_400 && ts < now - 3 * 86_400 + 2400));
            fake.set_server_seen(id, Some(if hel_down { ts - 1000 } else { ts }));
            if hel_down {
                continue;
            }
            let n = ((base * wave) + rng.next(3) as f64).round().max(0.0) as usize;
            totals[si].0 += n as u64 * (900_000 + rng.next(2_000_000));
            totals[si].1 += n as u64 * (6_000_000 + rng.next(20_000_000));
            for k in 0..n {
                let dev = pool
                    .get((si * 7 + k) % pool.len().max(1))
                    .cloned()
                    .unwrap_or_else(|| format!("dev-{k}"));
                fake.add_session(id, &dev, totals[si].0 / n as u64, totals[si].1 / n as u64);
            }
        }
        p.sample(ts).await.unwrap();
        ts += 300;
    }
    // Leave the latest state as the live one.
    fake.set_server_seen("fra-1", Some(now - 20));
    fake.set_server_seen("ams-1", Some(now - 35));
    fake.set_server_seen("hel-1", Some(now - 2 * 3600 - 300));
    fake.edit_server("ams-1", |s| s.in_sync = false);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "demo server for screenshots; run explicitly"]
async fn demo_server() {
    let port: u16 = std::env::var("NQ_DEMO_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(18090);
    let origin = format!("http://127.0.0.1:{port}");
    let local_only = std::env::var("NQ_DEMO_LOCAL").is_ok();
    let mut b = TestApp::builder().cryptobot(true);
    if std::env::var("NQ_DEMO_ADMIN").is_ok() {
        // The admin data spans about 33 days and ends at the real time
        // (live sessions and node reports carry the real time).
        let now = nyqorix_portal_core::util::unix_now();
        b = b.start_at(now - now.rem_euclid(3600) - 34 * 86_400);
    }
    if !local_only {
        b = b.public_url(&origin);
    }
    let t = b.build().await;
    let user = seed(&t).await;
    if std::env::var("NQ_DEMO_ADMIN").is_ok() {
        seed_admin(&t).await;
    }
    let admin = t
        .portal()
        .user_by_tg(nyqorix_portal_core::testing::OWNER_TG_ID)
        .await
        .unwrap();
    let web = nyqorix_portal_web::router(t.app.clone());
    let demo = Router::new()
        .route("/__demo/login", get(demo_login))
        .route("/__demo/profile", get(demo_profile))
        .route("/__demo/admin", get(demo_admin))
        .with_state(Demo {
            app: t.app.clone(),
            web: web.clone(),
            user,
            admin,
            origin: origin.clone(),
        });
    let all = web.merge(demo);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    println!("demo server: {origin}");
    axum::serve(
        listener,
        all.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .unwrap();
}
