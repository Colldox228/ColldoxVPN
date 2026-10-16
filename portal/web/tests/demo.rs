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
//! removed again afterwards).

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use nyqorix_portal_core::domain::{Platform, Provider, TgUser, User};
use nyqorix_portal_core::testing::TestApp;
use nyqorix_portal_core::{AppState, Money};
use serde::Deserialize;
use tower::ServiceExt;

#[derive(Clone)]
struct Demo {
    app: AppState,
    web: Router,
    user: User,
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
    if !local_only {
        b = b.public_url(&origin);
    }
    let t = b.build().await;
    let user = seed(&t).await;
    let web = nyqorix_portal_web::router(t.app.clone());
    let demo = Router::new()
        .route("/__demo/login", get(demo_login))
        .route("/__demo/profile", get(demo_profile))
        .with_state(Demo {
            app: t.app.clone(),
            web: web.clone(),
            user,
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
