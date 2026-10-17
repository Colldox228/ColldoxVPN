//! ADMIN AREA `/admin*` (design §9 «Админка»).
//!
//! * Every route takes [`Admin`] (pages) or [`AdminForm`] (POST forms):
//!   no session → 303 to `/login?scope=admin`; a signed-in user who is not
//!   an administrator → 403; an administrator with an ordinary cabinet
//!   session → 303 to the admin sign-in (admin sessions are separate and
//!   live 12 hours). Owners come from the configuration, administrators
//!   are appointed by owners (`users.is_admin`).
//! * Every form carries the session's CSRF token; the guard middleware has
//!   already checked `Origin` and the rate limits.
//! * Every change goes through the domain facade, which writes the audit
//!   log with the actor `admin:<tg_id>`; the few changes made here directly
//!   (bot commands, APK upload) are audited here.
//! * Dangerous actions (money, blocking, rights, deletions, refunds, node
//!   tokens, broadcasts) need a confirmation step: the first POST renders a
//!   confirmation page, the action happens only on a POST with `confirm=1`.
//!
//! [`routes`] is merged into [`crate::router`] before the middleware, so
//! admin pages get the same security headers and limits; the APK upload
//! route raises the body limit for itself only.

// Handlers and extractors return `Result<_, Response>`: the error is the
// ready page (403, redirect, error page) that axum sends as is. Boxing it
// would only add an allocation on the error path (clippy >= 1.99 flags it).
#![allow(clippy::result_large_err)]

mod app;
mod audit;
mod bot;
mod dashboard;
mod payments;
mod plans;
mod servers;
mod settings;
mod users;

use askama::Template;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use nyqorix_portal_core::domain::User;
use nyqorix_portal_core::AppState;
use serde::de::DeserializeOwned;

use crate::ctx::{csrf_failed, csrf_ok, Ctx, FlashKind};
use crate::render::{error_page, page, redirect, redirect_flash};
use crate::views;

/// Largest APK accepted by `POST /admin/app` (200 MiB).
pub const APK_MAX_BYTES: u64 = app::MAX_APK_BYTES;
/// Body limit of `POST /admin/app` (the file plus the other form fields);
/// every other route keeps [`crate::FORM_BODY_LIMIT`].
pub const APK_UPLOAD_BODY_LIMIT: usize = app::UPLOAD_BODY_LIMIT;

/// Admin routes (all of design §9 «Админка»).
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin", get(dashboard::show))
        .route("/admin/users", get(users::list))
        .route("/admin/users/{id}", get(users::card))
        .route("/admin/users/{id}/balance", post(users::balance))
        .route("/admin/users/{id}/subscription", post(users::subscription))
        .route("/admin/users/{id}/block", post(users::block))
        .route("/admin/users/{id}/unblock", post(users::unblock))
        .route("/admin/users/{id}/admin", post(users::set_admin))
        .route(
            "/admin/users/{id}/devices/{dev}/suspend",
            post(users::device_suspend),
        )
        .route(
            "/admin/users/{id}/devices/{dev}/resume",
            post(users::device_resume),
        )
        .route(
            "/admin/users/{id}/devices/{dev}/delete",
            post(users::device_delete),
        )
        .route("/admin/users/{id}/message", post(users::message))
        .route("/admin/payments", get(payments::list))
        .route("/admin/payments/{id}/refund", post(payments::refund))
        .route("/admin/servers", get(servers::list).post(servers::add))
        .route("/admin/servers/{id}", get(servers::monitor))
        .route("/admin/servers/{id}/enable", post(servers::enable))
        .route("/admin/servers/{id}/disable", post(servers::disable))
        .route("/admin/servers/{id}/rotate-token", post(servers::rotate))
        .route("/admin/servers/{id}/remove", post(servers::remove))
        .route("/admin/sessions", get(servers::sessions))
        .route("/admin/plans", get(plans::show).post(plans::save))
        .route("/admin/settings", get(settings::show).post(settings::save))
        .route("/admin/bot", get(bot::show))
        .route("/admin/bot/commands", post(bot::commands))
        .route("/admin/bot/texts", post(bot::texts))
        .route("/admin/bot/broadcast", post(bot::broadcast))
        .route("/admin/bot/broadcast/{id}/cancel", post(bot::cancel))
        .route(
            "/admin/app",
            get(app::show)
                .post(app::upload)
                .layer(DefaultBodyLimit::max(app::UPLOAD_BODY_LIMIT)),
        )
        .route("/admin/app/link", post(app::link))
        .route("/admin/audit", get(audit::list))
}

/// The signed-in administrator with the page context.
#[derive(Debug, Clone)]
pub(crate) struct AdminCtx {
    pub ctx: Ctx,
    /// An owner from the configuration (may appoint administrators).
    pub owner: bool,
}

impl AdminCtx {
    pub(crate) fn user(&self) -> &User {
        self.ctx.user()
    }

    // ---- for templates ----

    pub(crate) fn name(&self) -> String {
        self.ctx.user_name()
    }

    pub(crate) fn initial(&self) -> String {
        self.ctx.user_initial()
    }

    pub(crate) fn role(&self) -> &'static str {
        if self.owner {
            "Владелец"
        } else {
            "Администратор"
        }
    }

    /// `is-active` for the sidebar item `prefix`.
    pub(crate) fn nav(&self, prefix: &str) -> &'static str {
        let p = &self.ctx.path;
        let on = if prefix == "/admin" {
            p == "/admin"
        } else {
            p == prefix || p.starts_with(&format!("{prefix}/"))
        };
        if on {
            "is-active"
        } else {
            ""
        }
    }

    pub(crate) fn current(&self, prefix: &str) -> &'static str {
        if self.nav(prefix).is_empty() {
            "false"
        } else {
            "page"
        }
    }

    /// `сеанс ещё 11 ч 20 мин`
    pub(crate) fn session_left(&self) -> String {
        match &self.ctx.session {
            Some(s) => format!("сеанс ещё {}", views::duration(s.expires_at - self.ctx.now)),
            None => String::new(),
        }
    }
}

fn forbidden(ctx: &Ctx) -> Response {
    tracing::warn!(code = "forbidden", path = %ctx.path, "admin area: not an administrator");
    error_page(
        ctx,
        StatusCode::FORBIDDEN,
        "Нет доступа",
        "Админка доступна только администраторам сервиса. Личный кабинет открывается по обычной кнопке входа.",
    )
}

/// Decides whether the request may enter the admin area.
async fn admin_ctx(parts: &mut Parts, app: &AppState) -> Result<AdminCtx, Response> {
    let Ok(ctx) = Ctx::from_request_parts(parts, app).await;
    let Some(s) = &ctx.session else {
        return Err(redirect("/login?scope=admin"));
    };
    if !app.portal.is_admin(&s.user) {
        return Err(forbidden(&ctx));
    }
    if !s.admin {
        return Err(redirect_flash(
            &ctx,
            "/login?scope=admin",
            FlashKind::Info,
            "Для админки нужен отдельный вход: сеанс администратора действует 12 часов.",
        ));
    }
    let owner = app.portal.is_owner(&s.user);
    Ok(AdminCtx { ctx, owner })
}

/// An admin page.
pub(crate) struct Admin(pub AdminCtx);

impl FromRequestParts<AppState> for Admin {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        app: &AppState,
    ) -> Result<Self, Self::Rejection> {
        admin_ctx(parts, app).await.map(Admin)
    }
}

/// An admin form: administrator, CSRF token and an urlencoded body
/// (at most 64 KiB) parsed into `T` (which must accept the extra `csrf`
/// field, i.e. not deny unknown fields).
pub(crate) struct AdminForm<T>(pub AdminCtx, pub T);

impl<T: DeserializeOwned> FromRequest<AppState> for AdminForm<T> {
    type Rejection = Response;

    async fn from_request(req: Request, app: &AppState) -> Result<Self, Self::Rejection> {
        let (mut parts, body) = req.into_parts();
        let a = admin_ctx(&mut parts, app).await?;
        let req = Request::from_parts(parts, body);
        let bytes = Bytes::from_request(req, app)
            .await
            .map_err(IntoResponse::into_response)?;
        if !csrf_ok(&a.ctx, &bytes) {
            return Err(csrf_failed(&a.ctx));
        }
        match serde_urlencoded::from_bytes::<T>(&bytes) {
            Ok(v) => Ok(AdminForm(a, v)),
            Err(e) => {
                tracing::info!(error = %e, path = %a.ctx.path, "malformed admin form");
                Err(error_page(
                    &a.ctx,
                    StatusCode::BAD_REQUEST,
                    "Некорректный запрос",
                    "Форма заполнена неверно. Вернитесь назад и попробуйте снова.",
                ))
            }
        }
    }
}

/// `confirm=1` in a form.
pub(crate) fn confirmed(v: &str) -> bool {
    v == "1"
}

/// The confirmation step of a dangerous action.
#[derive(Debug, Clone, Default)]
pub(crate) struct Confirm {
    /// `Списать 500 ₽?`
    pub title: String,
    /// What will happen, in plain words.
    pub lead: String,
    /// Facts shown as a definition list.
    pub facts: Vec<(String, String)>,
    /// Text shown as it will be sent (broadcasts, messages).
    pub preview: String,
    /// Where the confirmed form goes.
    pub action: String,
    /// Fields sent again (besides `csrf` and `confirm=1`).
    pub fields: Vec<(String, String)>,
    pub button: String,
    pub danger: bool,
    /// «Отмена» link.
    pub back: String,
}

#[derive(Template)]
#[template(path = "admin/confirm.html")]
struct ConfirmTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    c: &'a Confirm,
}

pub(crate) fn confirm_page(a: &AdminCtx, c: Confirm) -> Response {
    page(
        &a.ctx,
        &ConfirmTpl {
            ctx: &a.ctx,
            a,
            c: &c,
        },
    )
}

/// Parses a numeric path id (users, broadcasts); anything else is 404.
pub(crate) fn parse_id(s: &str) -> Option<i64> {
    s.parse::<i64>().ok().filter(|v| *v > 0)
}

/// Page number from a query (`1..=10 000`).
pub(crate) fn page_no(p: Option<u32>) -> u32 {
    p.unwrap_or(1).clamp(1, 10_000)
}

/// Shortens an identifier for tables (`3f2a…9c1e`).
pub(crate) fn short(s: &str) -> String {
    let n = s.chars().count();
    if n <= 14 {
        s.to_string()
    } else {
        let head: String = s.chars().take(6).collect();
        let tail: String = s.chars().skip(n - 4).collect();
        format!("{head}…{tail}")
    }
}

/// A user's label for tables: name and `@username`/id.
#[derive(Debug, Clone)]
pub(crate) struct UserRef {
    pub id: i64,
    pub name: String,
    pub handle: String,
}

impl UserRef {
    pub(crate) fn new(u: &User) -> Self {
        Self {
            id: u.id,
            name: u.display_name(),
            handle: match &u.username {
                Some(n) => format!("@{n}"),
                None => format!("tg {}", u.tg_id),
            },
        }
    }

    /// A user that no longer exists (or could not be loaded).
    pub(crate) fn unknown(id: i64) -> Self {
        Self {
            id,
            name: format!("Пользователь #{id}"),
            handle: String::new(),
        }
    }
}

/// Loads users for a list of rows, each id once.
pub(crate) async fn user_refs(
    app: &AppState,
    ids: Vec<i64>,
) -> std::collections::HashMap<i64, UserRef> {
    let mut out = std::collections::HashMap::new();
    for id in ids {
        if out.contains_key(&id) {
            continue;
        }
        let r = match app.portal.user_by_id(id).await {
            Ok(u) => UserRef::new(&u),
            Err(_) => UserRef::unknown(id),
        };
        out.insert(id, r);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert!(confirmed("1") && !confirmed("") && !confirmed("yes"));
        assert_eq!(parse_id("12"), Some(12));
        assert_eq!(parse_id("-1"), None);
        assert_eq!(parse_id("x"), None);
        assert_eq!(page_no(None), 1);
        assert_eq!(page_no(Some(0)), 1);
        assert_eq!(short("short"), "short");
        assert_eq!(short("3f2a1b0c-aaaa-bbbb-cccc-9c1e"), "3f2a1b…9c1e");
        let mut a = AdminCtx {
            ctx: Ctx::bare(),
            owner: true,
        };
        a.ctx.path = "/admin/users/5".into();
        assert_eq!(a.nav("/admin/users"), "is-active");
        assert_eq!(a.nav("/admin"), "");
        assert_eq!(a.current("/admin/users"), "page");
        a.ctx.path = "/admin".into();
        assert_eq!(a.nav("/admin"), "is-active");
        assert_eq!(a.role(), "Владелец");
    }
}
