//! Nyqorix VPN website (design: docs/PORTAL_DESIGN.md §9): the landing and
//! download pages, sign-in through Telegram, the personal cabinet, the
//! CryptoBot webhook and (in [`admin`]) the admin panel.
//!
//! Server-side rendering with askama (automatic HTML escaping of every
//! value; templates in `portal/web/templates`), a dark responsive design
//! (`portal/web/static`, compiled into the binary), no inline scripts or
//! styles, no external resources except the Telegram Login Widget script.
//!
//! Serve [`router`] with `into_make_service_with_connect_info::<SocketAddr>()`
//! so that rate limits see the client address (`X-Forwarded-For` is trusted
//! only from 127.0.0.1 with `trust_proxy = true`).
//!
//! `POST /tg/webhook` belongs to the bot crate; the server merges its router
//! next to this one (it does not pass through this router's middleware).

pub mod admin;
mod assets;
mod auth;
mod cabinet;
mod charts;
mod cookies;
mod ctx;
mod guard;
mod pay;
mod public;
mod render;
mod views;

use axum::extract::DefaultBodyLimit;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use nyqorix_portal_core::AppState;

pub use guard::CSP;

/// Largest request body outside the APK upload (forms, webhooks): 64 KiB.
pub const FORM_BODY_LIMIT: usize = 64 * 1024;

/// The whole site: public pages, sign-in, cabinet, CryptoBot webhook,
/// health check, static files and the admin area, with security headers,
/// the `Origin` check, rate limits and the body limit on every route.
pub fn router(app: AppState) -> Router {
    let guard_state = guard::Guard::new(app.clone());
    Router::new()
        .route("/", get(public::index))
        .route("/download", get(public::download))
        .route("/download/nyqorix.apk", get(public::apk))
        .route("/login", get(auth::login))
        .route("/auth/telegram", get(auth::telegram_callback))
        .route("/auth/link", get(auth::link_page).post(auth::link_submit))
        .route("/logout", post(auth::logout))
        .route("/pay/cryptobot", post(pay::cryptobot))
        .route("/healthz", get(public::healthz))
        .route("/static/{*path}", get(assets::static_file))
        .route("/favicon.ico", get(assets::favicon))
        .route("/robots.txt", get(assets::robots))
        .merge(cabinet::routes())
        .merge(admin::routes())
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(FORM_BODY_LIMIT))
        .layer(axum::middleware::from_fn_with_state(
            guard_state,
            guard::guard,
        ))
        .layer(axum::middleware::from_fn(guard::security_headers))
        .with_state(app)
}

async fn not_found(ctx: ctx::Ctx) -> Response {
    render::not_found_page(&ctx)
}
