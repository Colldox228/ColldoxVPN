//! Per-request page context and the extractors every handler uses:
//!
//! * [`Ctx`] — session (if any), flash message, settings, current path;
//!   every template gets it as `ctx` (header, navigation, CSRF field);
//! * [`Lk`] — a page that needs a session (otherwise 303 to `/login`);
//! * [`LkForm`] — a POST that needs a session and the session's CSRF token
//!   in the `csrf` field (otherwise 303 to `/login` / 403).
//!
//! The admin area builds its own admin-only extractor on top of [`Ctx`].

use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use nyqorix_portal_core::domain::{SessionInfo, Settings, User};
use nyqorix_portal_core::AppState;
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::assets;
use crate::cookies;
use crate::render::{error_page, redirect};

/// Flash message kinds (CSS: `flash-ok`, `flash-err`, `flash-info`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlashKind {
    Ok,
    Err,
    Info,
}

impl FlashKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            FlashKind::Ok => "ok",
            FlashKind::Err => "err",
            FlashKind::Info => "info",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "ok" => Some(FlashKind::Ok),
            "err" => Some(FlashKind::Err),
            "info" => Some(FlashKind::Info),
            _ => None,
        }
    }
}

/// A one-shot message carried to the next page in the `nq_flash` cookie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Flash {
    pub kind: FlashKind,
    pub text: String,
}

impl Flash {
    pub(crate) fn encode(&self) -> String {
        format!(
            "{}.{}",
            self.kind.as_str(),
            cookies::encode_text(&self.text)
        )
    }

    pub(crate) fn decode(v: &str) -> Option<Self> {
        let (k, t) = v.split_once('.')?;
        let text = cookies::decode_text(t)?;
        let text: String = text.chars().filter(|c| !c.is_control()).take(500).collect();
        (!text.is_empty()).then_some(Flash {
            kind: FlashKind::parse(k)?,
            text,
        })
    }

    /// CSS modifier.
    pub(crate) fn kind(&self) -> &'static str {
        self.kind.as_str()
    }
}

/// What every page knows about the request.
#[derive(Debug, Clone)]
pub(crate) struct Ctx {
    pub session: Option<SessionInfo>,
    pub flash: Option<Flash>,
    pub settings: Settings,
    pub bot_username: String,
    pub public_url: String,
    /// Path of the request (navigation highlighting).
    pub path: String,
    pub is_admin: bool,
    pub now: i64,
    /// Cookies get `Secure` (public site on https).
    pub secure: bool,
}

impl Ctx {
    /// Context without the application (error pages of the middleware).
    pub(crate) fn bare() -> Self {
        Self {
            session: None,
            flash: None,
            settings: Settings::default(),
            bot_username: String::new(),
            public_url: String::new(),
            path: String::new(),
            is_admin: false,
            now: nyqorix_portal_core::util::unix_now(),
            secure: false,
        }
    }

    pub(crate) async fn load(parts: &Parts, app: &AppState) -> Self {
        let portal = &app.portal;
        let session = match cookies::get(&parts.headers, cookies::SESSION) {
            Some(raw) => match portal.session(raw).await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(code = e.code(), error = %e, "session lookup failed");
                    None
                }
            },
            None => None,
        };
        let settings = match portal.settings().await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(code = e.code(), error = %e, "settings unavailable");
                Settings::default()
            }
        };
        let is_admin = session.as_ref().is_some_and(|s| portal.is_admin(&s.user));
        Self {
            flash: cookies::get(&parts.headers, cookies::FLASH).and_then(Flash::decode),
            session,
            settings,
            bot_username: app.bot_username.clone(),
            public_url: app.public_url().to_string(),
            path: parts.uri.path().to_string(),
            is_admin,
            now: portal.now(),
            secure: app.config.secure_cookies(),
        }
    }

    // ---- for handlers ----

    /// The signed-in user (handlers behind [`Lk`] always have one).
    pub(crate) fn user(&self) -> &User {
        &self
            .session
            .as_ref()
            .expect("handler behind Lk has a session")
            .user
    }

    pub(crate) fn tz(&self) -> i32 {
        self.settings.timezone_offset_min
    }

    // ---- for templates ----

    pub(crate) fn logged_in(&self) -> bool {
        self.session.is_some()
    }

    pub(crate) fn csrf(&self) -> &str {
        self.session.as_ref().map(|s| s.csrf.as_str()).unwrap_or("")
    }

    pub(crate) fn user_name(&self) -> String {
        self.session
            .as_ref()
            .map(|s| s.user.display_name())
            .unwrap_or_default()
    }

    /// First letter of the name for the avatar circle.
    pub(crate) fn user_initial(&self) -> String {
        self.user_name()
            .trim_start_matches('@')
            .chars()
            .find(|c| c.is_alphanumeric())
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_else(|| "N".into())
    }

    pub(crate) fn user_handle(&self) -> String {
        match &self.session {
            Some(s) => match &s.user.username {
                Some(u) => format!("@{u}"),
                None => format!("ID {}", s.user.tg_id),
            },
            None => String::new(),
        }
    }

    pub(crate) fn brand(&self) -> &str {
        &self.settings.brand_name
    }

    /// `@Nyqorix_vpn` (Telegram channel / support handle of the brand).
    pub(crate) fn brand_tg(&self) -> &str {
        &self.settings.brand_tg
    }

    pub(crate) fn has_bot(&self) -> bool {
        !self.bot_username.is_empty()
    }

    /// `https://t.me/<bot>` (or the brand's Telegram when the bot name is
    /// unknown).
    pub(crate) fn bot_url(&self) -> String {
        if self.has_bot() {
            format!("https://t.me/{}", self.bot_username)
        } else {
            tg_url(&self.settings.brand_tg)
        }
    }

    pub(crate) fn bot_handle(&self) -> String {
        if self.has_bot() {
            format!("@{}", self.bot_username)
        } else {
            self.settings.brand_tg.clone()
        }
    }

    pub(crate) fn support(&self) -> &str {
        &self.settings.support_contact
    }

    /// A link for the support contact (`@name` → t.me, URLs as they are).
    pub(crate) fn support_url(&self) -> String {
        tg_url(&self.settings.support_contact)
    }

    /// `is-active` when the navigation item `prefix` is the current page.
    pub(crate) fn active(&self, prefix: &str) -> &'static str {
        let on = if prefix == "/cabinet" || prefix == "/" {
            self.path == prefix
        } else {
            self.path == prefix || self.path.starts_with(&format!("{prefix}/"))
        };
        if on {
            "is-active"
        } else {
            ""
        }
    }

    /// `aria-current` value for navigation links.
    pub(crate) fn current(&self, prefix: &str) -> &'static str {
        if self.active(prefix).is_empty() {
            "false"
        } else {
            "page"
        }
    }

    pub(crate) fn asset(&self, path: &str) -> String {
        assets::url(path)
    }

    pub(crate) fn year(&self) -> i64 {
        let (y, _, _) =
            nyqorix_portal_core::util::civil_from_days((self.now + 3 * 3600).div_euclid(86_400));
        y
    }
}

/// `@name` → `https://t.me/name`; `https://…` stays; anything else → "".
pub(crate) fn tg_url(contact: &str) -> String {
    let c = contact.trim();
    if let Some(name) = c.strip_prefix('@') {
        if !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            return format!("https://t.me/{name}");
        }
    }
    if c.starts_with("https://") && !c.contains(['"', '<', '>', ' ']) {
        return c.to_string();
    }
    String::new()
}

impl FromRequestParts<AppState> for Ctx {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        app: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(c) = parts.extensions.get::<Ctx>() {
            return Ok(c.clone());
        }
        let c = Ctx::load(parts, app).await;
        parts.extensions.insert(c.clone());
        Ok(c)
    }
}

/// A cabinet page: a session is required (303 to `/login` otherwise).
pub(crate) struct Lk(pub Ctx);

impl FromRequestParts<AppState> for Lk {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        app: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Ok(ctx) = Ctx::from_request_parts(parts, app).await;
        if ctx.session.is_none() {
            return Err(redirect("/login"));
        }
        Ok(Lk(ctx))
    }
}

#[derive(Deserialize)]
struct CsrfField {
    #[serde(default)]
    csrf: String,
}

/// A form posted from a cabinet page: session + CSRF token checked, body
/// (`application/x-www-form-urlencoded`, at most 64 KiB) parsed into `T`.
/// `T` must not deny unknown fields (the `csrf` field is in the body too).
pub(crate) struct LkForm<T>(pub Ctx, pub T);

/// Checks the `csrf` field of a urlencoded body against the session.
pub(crate) fn csrf_ok(ctx: &Ctx, body: &[u8]) -> bool {
    let Some(s) = &ctx.session else {
        return false;
    };
    match serde_urlencoded::from_bytes::<CsrfField>(body) {
        Ok(f) => s.check_csrf(&f.csrf),
        Err(_) => false,
    }
}

pub(crate) fn csrf_failed(ctx: &Ctx) -> Response {
    tracing::warn!(code = "bad_csrf", path = %ctx.path, "CSRF token missing or wrong");
    error_page(
        ctx,
        StatusCode::FORBIDDEN,
        "Запрос отклонён",
        "Форма устарела или отправлена не с этого сайта. Обновите страницу и повторите действие.",
    )
}

impl<T: DeserializeOwned> FromRequest<AppState> for LkForm<T> {
    type Rejection = Response;

    async fn from_request(req: Request, app: &AppState) -> Result<Self, Self::Rejection> {
        let (mut parts, body) = req.into_parts();
        let Ok(ctx) = Ctx::from_request_parts(&mut parts, app).await;
        if ctx.session.is_none() {
            return Err(redirect("/login"));
        }
        let req = Request::from_parts(parts, body);
        let bytes = Bytes::from_request(req, app)
            .await
            .map_err(IntoResponse::into_response)?;
        if !csrf_ok(&ctx, &bytes) {
            return Err(csrf_failed(&ctx));
        }
        match serde_urlencoded::from_bytes::<T>(&bytes) {
            Ok(v) => Ok(LkForm(ctx, v)),
            Err(e) => {
                tracing::info!(error = %e, path = %ctx.path, "malformed form");
                Err(error_page(
                    &ctx,
                    StatusCode::BAD_REQUEST,
                    "Некорректный запрос",
                    "Форма заполнена неверно. Вернитесь назад и попробуйте снова.",
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flash_roundtrip_and_junk() {
        let f = Flash {
            kind: FlashKind::Err,
            text: "Не хватает 49 ₽ <b>".into(),
        };
        assert_eq!(Flash::decode(&f.encode()), Some(f));
        assert_eq!(Flash::decode("bad"), None);
        assert_eq!(Flash::decode("zz.QQ"), None);
        assert_eq!(Flash::decode("ok."), None);
    }

    #[test]
    fn telegram_links() {
        assert_eq!(tg_url("@Nyqorix_vpn"), "https://t.me/Nyqorix_vpn");
        assert_eq!(tg_url("https://t.me/x"), "https://t.me/x");
        assert_eq!(tg_url("mail me"), "");
        assert_eq!(tg_url("@bad name"), "");
        assert_eq!(tg_url("javascript:alert(1)"), "");
    }

    #[test]
    fn navigation_state() {
        let mut c = Ctx::bare();
        c.path = "/cabinet/devices".into();
        assert_eq!(c.active("/cabinet/devices"), "is-active");
        assert_eq!(c.active("/cabinet"), "");
        assert_eq!(c.current("/cabinet/devices"), "page");
        c.path = "/cabinet".into();
        assert_eq!(c.active("/cabinet"), "is-active");
        assert_eq!(c.user_initial(), "N");
        assert!(!c.logged_in() && c.csrf().is_empty());
    }
}
