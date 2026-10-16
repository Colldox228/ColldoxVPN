//! Signing in and out (design §9):
//!
//! * `GET /login` — the Telegram Login Widget (when the site has a public
//!   address and the bot name is known) and «Войти через бота»
//!   (`https://t.me/<bot>?start=login`); `?scope=admin` for the admin area;
//! * `GET /auth/telegram` — the widget callback: HMAC check and
//!   `auth_date` limits in the core (24 h; 1 h for an admin session);
//! * `GET /auth/link?t=<token>` — the one-time link from the bot. The GET
//!   only shows a «Войти» button; the token is spent by the POST that
//!   button sends. Link previews and prefetchers that open the link
//!   therefore cannot use it up, and a link planted by someone else does
//!   not sign the visitor in silently;
//! * `POST /logout`.
//!
//! Every sign-in creates a new session (the previous one is ended).
//! Admin tokens (purpose `admin`) and `scope=admin` widget logins create
//! a 12-hour admin session and lead to `/admin`.

use std::collections::BTreeMap;

use askama::Template;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::header::USER_AGENT;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use nyqorix_portal_core::domain::login::{WidgetError, ADMIN_SESSION_TTL_S, SESSION_TTL_S};
use nyqorix_portal_core::domain::{LoginPurpose, TgUser, User};
use nyqorix_portal_core::{AppState, PortalError};
use serde::Deserialize;

use crate::cookies;
use crate::ctx::{csrf_failed, csrf_ok, Ctx, FlashKind};
use crate::guard::ClientIp;
use crate::render::{error_page, page, page_status, portal_error_page, redirect, redirect_flash};

/// Fields the Telegram Login Widget signs.
pub(crate) const WIDGET_FIELDS: [&str; 7] = [
    "id",
    "first_name",
    "last_name",
    "username",
    "photo_url",
    "auth_date",
    "hash",
];

#[derive(Template)]
#[template(path = "public/login.html")]
struct LoginTpl<'a> {
    ctx: &'a Ctx,
    admin: bool,
    /// `data-auth-url` of the widget; empty — no widget.
    widget_auth_url: String,
    bot_login_url: String,
    error: String,
}

fn parse_query(raw: Option<&str>) -> Vec<(String, String)> {
    raw.and_then(|q| serde_urlencoded::from_str::<Vec<(String, String)>>(q).ok())
        .unwrap_or_default()
}

fn param<'a>(q: &'a [(String, String)], key: &str) -> Option<&'a str> {
    q.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn login_page(app: &AppState, ctx: &Ctx, admin: bool, status: StatusCode, error: &str) -> Response {
    let widget_auth_url = if app.config.has_public_site() && !app.bot_username.is_empty() {
        let scope = if admin { "?scope=admin" } else { "" };
        format!("{}/auth/telegram{scope}", app.public_url())
    } else {
        String::new()
    };
    let bot_login_url = if app.bot_username.is_empty() {
        String::new()
    } else {
        app.bot_link(if admin { "admin" } else { "login" })
    };
    let tpl = LoginTpl {
        ctx,
        admin,
        widget_auth_url,
        bot_login_url,
        error: error.to_string(),
    };
    page_status(ctx, status, &tpl)
}

/// `GET /login[?scope=admin]`
pub(crate) async fn login(
    State(app): State<AppState>,
    ctx: Ctx,
    RawQuery(q): RawQuery,
) -> Response {
    let q = parse_query(q.as_deref());
    let admin = param(&q, "scope") == Some("admin");
    if let Some(s) = &ctx.session {
        if !admin {
            return redirect("/cabinet");
        }
        if s.admin {
            return redirect("/admin");
        }
    }
    login_page(&app, &ctx, admin, StatusCode::OK, "")
}

/// Starts a session for `user` and sends the browser on.
async fn sign_in(
    app: &AppState,
    ctx: &Ctx,
    headers: &HeaderMap,
    ip: std::net::IpAddr,
    user: &User,
    admin: bool,
) -> Response {
    let ua = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let ip_s = ip.to_string();
    let (raw, _csrf) = match app
        .portal
        .create_session(user.id, admin, Some(&ip_s), ua)
        .await
    {
        Ok(v) => v,
        Err(e) => return portal_error_page(ctx, &e),
    };
    if let Some(old) = cookies::get(headers, cookies::SESSION) {
        if let Err(e) = app.portal.destroy_session(old).await {
            tracing::warn!(code = e.code(), error = %e, "old session not removed");
        }
    }
    tracing::info!(user_id = user.id, admin, "signed in");
    let (to, ttl) = if admin {
        ("/admin", ADMIN_SESSION_TTL_S)
    } else {
        ("/cabinet", SESSION_TTL_S)
    };
    let mut resp = redirect(to);
    cookies::add(
        &mut resp,
        cookies::build(cookies::SESSION, &raw, ttl, ctx.secure),
    );
    if cookies::get(headers, cookies::REF).is_some() {
        cookies::add(&mut resp, cookies::clear(cookies::REF, ctx.secure));
    }
    resp
}

/// `GET /auth/telegram?id=…&auth_date=…&hash=…[&scope=admin]`
pub(crate) async fn telegram_callback(
    State(app): State<AppState>,
    ctx: Ctx,
    headers: HeaderMap,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    RawQuery(q): RawQuery,
) -> Response {
    let q = parse_query(q.as_deref());
    let admin = param(&q, "scope") == Some("admin");
    // Only the widget's own fields are signed (and checked).
    let fields: BTreeMap<String, String> = q
        .iter()
        .filter(|(k, _)| WIDGET_FIELDS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let tg: TgUser = match app.verify_widget(&fields, admin) {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!(code = "widget_refused", reason = %e, "Telegram login refused");
            let msg = match e {
                WidgetError::Expired => {
                    "Данные входа устарели. Нажмите кнопку «Войти через Telegram» ещё раз."
                }
                _ => "Не удалось подтвердить вход через Telegram. Попробуйте ещё раз.",
            };
            return login_page(&app, &ctx, admin, StatusCode::FORBIDDEN, msg);
        }
    };
    let referral = cookies::get(&headers, cookies::REF);
    let user = match app.portal.upsert_tg_user(&tg, referral).await {
        Ok((u, created)) => {
            if created {
                tracing::info!(
                    user_id = u.id,
                    referred = u.referrer_id.is_some(),
                    "user registered on the site"
                );
            }
            u
        }
        Err(e) => return login_error(&app, &ctx, admin, &e),
    };
    if admin && !app.portal.is_admin(&user) {
        return error_page(
            &ctx,
            StatusCode::FORBIDDEN,
            "Нет доступа",
            "Вход в админку доступен только администраторам. Личный кабинет открывается по обычной кнопке входа.",
        );
    }
    sign_in(&app, &ctx, &headers, ip, &user, admin).await
}

fn login_error(app: &AppState, ctx: &Ctx, admin: bool, e: &PortalError) -> Response {
    match e {
        PortalError::Blocked | PortalError::RegistrationClosed | PortalError::InvalidInput(_) => {
            let status = if matches!(e, PortalError::InvalidInput(_)) {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::FORBIDDEN
            };
            login_page(app, ctx, admin, status, &e.user_message())
        }
        _ => portal_error_page(ctx, e),
    }
}

#[derive(Template)]
#[template(path = "public/link.html")]
struct LinkTpl<'a> {
    ctx: &'a Ctx,
    token: String,
}

fn token_ok(t: &str) -> bool {
    (16..=128).contains(&t.len())
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `GET /auth/link?t=<token>` — confirmation page (does not spend the token).
pub(crate) async fn link_page(
    State(app): State<AppState>,
    ctx: Ctx,
    RawQuery(q): RawQuery,
) -> Response {
    let q = parse_query(q.as_deref());
    let token = param(&q, "t").unwrap_or("").trim().to_string();
    if !token_ok(&token) {
        return login_page(
            &app,
            &ctx,
            false,
            StatusCode::BAD_REQUEST,
            "Ссылка для входа неполная. Получите новую в боте.",
        );
    }
    page(&ctx, &LinkTpl { ctx: &ctx, token })
}

#[derive(Deserialize)]
struct LinkForm {
    #[serde(default)]
    t: String,
}

/// `POST /auth/link` (field `t`) — spends the one-time token.
pub(crate) async fn link_submit(
    State(app): State<AppState>,
    ctx: Ctx,
    headers: HeaderMap,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    body: Bytes,
) -> Response {
    let token = serde_urlencoded::from_bytes::<LinkForm>(&body)
        .map(|f| f.t.trim().to_string())
        .unwrap_or_default();
    if !token_ok(&token) {
        return login_page(
            &app,
            &ctx,
            false,
            StatusCode::BAD_REQUEST,
            "Ссылка для входа неполная. Получите новую в боте.",
        );
    }
    let portal = &app.portal;
    let (user, admin) = match portal.consume_login_token(&token, LoginPurpose::Lk).await {
        Ok(u) => (u, false),
        Err(PortalError::InvalidInput(_)) => {
            match portal
                .consume_login_token(&token, LoginPurpose::Admin)
                .await
            {
                Ok(u) => (u, true),
                Err(e) => return login_error(&app, &ctx, false, &e),
            }
        }
        Err(e) => return login_error(&app, &ctx, false, &e),
    };
    sign_in(&app, &ctx, &headers, ip, &user, admin).await
}

/// `POST /logout`
pub(crate) async fn logout(
    State(app): State<AppState>,
    ctx: Ctx,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(raw) = cookies::get(&headers, cookies::SESSION) else {
        return redirect("/");
    };
    if ctx.session.is_some() && !csrf_ok(&ctx, &body) {
        return csrf_failed(&ctx);
    }
    if let Err(e) = app.portal.destroy_session(raw).await {
        tracing::warn!(code = e.code(), error = %e, "session not removed");
    }
    let mut resp = redirect_flash(&ctx, "/", FlashKind::Info, "Вы вышли из личного кабинета.");
    cookies::add(&mut resp, cookies::clear(cookies::SESSION, ctx.secure));
    resp
}
