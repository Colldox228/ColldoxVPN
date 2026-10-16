//! Turning templates, errors and redirects into responses.

use askama::Template;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, LOCATION, PRAGMA, VARY};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use nyqorix_portal_core::PortalError;

use crate::cookies;
use crate::ctx::{Ctx, Flash, FlashKind};

/// The error page (`public/error.html`).
#[derive(Template)]
#[template(path = "public/error.html")]
pub(crate) struct ErrorTpl<'a> {
    pub ctx: &'a Ctx,
    pub status: u16,
    pub title: &'a str,
    pub text: &'a str,
}

/// Renders a page with status 200.
pub(crate) fn page<T: Template>(ctx: &Ctx, tpl: &T) -> Response {
    page_status(ctx, StatusCode::OK, tpl)
}

/// Renders a page: HTML, the shown flash message is cleared, pages of a
/// signed-in user are not cached by shared caches.
pub(crate) fn page_status<T: Template>(ctx: &Ctx, status: StatusCode, tpl: &T) -> Response {
    let html = match tpl.render() {
        Ok(h) => h,
        Err(e) => {
            tracing::error!(error = %e, code = "internal", "template rendering failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(CONTENT_TYPE, "text/plain; charset=utf-8")],
                "Внутренняя ошибка. Попробуйте позже.",
            )
                .into_response();
        }
    };
    let mut resp = (status, [(CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response();
    if ctx.flash.is_some() {
        cookies::add(&mut resp, cookies::clear(cookies::FLASH, ctx.secure));
    }
    let h = resp.headers_mut();
    h.insert(VARY, HeaderValue::from_static("Cookie"));
    if ctx.logged_in() {
        h.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    }
    resp
}

/// Marks a response as never to be stored (pages with keys).
pub(crate) fn no_store(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate, max-age=0"),
    );
    h.insert(PRAGMA, HeaderValue::from_static("no-cache"));
    resp
}

pub(crate) fn error_page(ctx: &Ctx, status: StatusCode, title: &str, text: &str) -> Response {
    page_status(
        ctx,
        status,
        &ErrorTpl {
            ctx,
            status: status.as_u16(),
            title,
            text,
        },
    )
}

/// Error page without request context (middleware).
pub(crate) fn error_page_bare(status: StatusCode, title: &str, text: &str) -> Response {
    error_page(&Ctx::bare(), status, title, text)
}

pub(crate) fn not_found_page(ctx: &Ctx) -> Response {
    error_page(
        ctx,
        StatusCode::NOT_FOUND,
        "Страница не найдена",
        "Такой страницы нет. Проверьте адрес или вернитесь на главную.",
    )
}

/// HTTP status for a domain error shown as a page.
pub(crate) fn status_of(e: &PortalError) -> StatusCode {
    match e {
        PortalError::NotFound => StatusCode::NOT_FOUND,
        PortalError::Forbidden | PortalError::Blocked => StatusCode::FORBIDDEN,
        PortalError::Control(_) | PortalError::PaymentProviderUnavailable => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        PortalError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    }
}

/// A domain error as a page (the message is the user text, never internals).
pub(crate) fn portal_error_page(ctx: &Ctx, e: &PortalError) -> Response {
    let title = match e {
        PortalError::NotFound => "Не найдено",
        PortalError::Blocked => "Аккаунт заблокирован",
        PortalError::Forbidden => "Нет доступа",
        PortalError::Control(_) | PortalError::PaymentProviderUnavailable => {
            "Сервис временно недоступен"
        }
        PortalError::Internal(_) => "Что-то пошло не так",
        _ => "Не получилось",
    };
    error_page(ctx, status_of(e), title, &e.user_message())
}

/// `303 See Other` to a local path or an external payment link.
pub(crate) fn redirect(to: &str) -> Response {
    let mut resp = StatusCode::SEE_OTHER.into_response();
    match HeaderValue::from_str(to) {
        Ok(v) => {
            resp.headers_mut().insert(LOCATION, v);
        }
        Err(_) => {
            resp.headers_mut()
                .insert(LOCATION, HeaderValue::from_static("/"));
        }
    }
    resp
}

/// 303 to `to` with a flash message for the next page.
pub(crate) fn redirect_flash(ctx: &Ctx, to: &str, kind: FlashKind, text: &str) -> Response {
    let mut resp = redirect(to);
    let f = Flash {
        kind,
        text: text.to_string(),
    };
    cookies::add(
        &mut resp,
        cookies::build(
            cookies::FLASH,
            &f.encode(),
            cookies::FLASH_MAX_AGE_S,
            ctx.secure,
        ),
    );
    resp
}

/// 303 back with the domain error as a flash message.
pub(crate) fn redirect_error(ctx: &Ctx, to: &str, e: &PortalError) -> Response {
    if matches!(e, PortalError::Internal(_) | PortalError::Control(_)) {
        tracing::warn!(code = e.code(), error = %e, path = %ctx.path, "action failed");
    }
    redirect_flash(ctx, to, FlashKind::Err, &e.user_message())
}
