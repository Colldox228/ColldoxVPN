//! Static files compiled into the binary (`portal/web/static`), served at
//! `/static/*`. URLs carry `?v=<hash of all files>` so browsers may cache
//! them for a long time and still see a new release at once.

use std::sync::LazyLock;

use axum::extract::Path;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

pub(crate) struct Asset {
    pub path: &'static str,
    pub mime: &'static str,
    pub body: &'static [u8],
}

macro_rules! asset {
    ($path:literal, $mime:literal) => {
        Asset {
            path: $path,
            mime: $mime,
            body: include_bytes!(concat!("../static/", $path)),
        }
    };
}

pub(crate) static ASSETS: &[Asset] = &[
    asset!("css/nyqorix.css", "text/css; charset=utf-8"),
    asset!("css/admin.css", "text/css; charset=utf-8"),
    asset!("js/app.js", "text/javascript; charset=utf-8"),
    asset!("img/logo.svg", "image/svg+xml"),
    asset!("img/mark.svg", "image/svg+xml"),
    asset!("favicon.svg", "image/svg+xml"),
];

/// Short content hash of every asset (cache busting).
pub(crate) static VERSION: LazyLock<String> = LazyLock::new(|| {
    let mut all = Vec::new();
    for a in ASSETS {
        all.extend_from_slice(a.path.as_bytes());
        all.extend_from_slice(a.body);
    }
    nyqorix_portal_core::util::sha256_hex(&all)[..10].to_string()
});

pub(crate) fn find(path: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|a| a.path == path)
}

/// `/static/<path>?v=<hash>`
pub(crate) fn url(path: &str) -> String {
    format!("/static/{path}?v={}", *VERSION)
}

fn serve(a: &'static Asset) -> Response {
    let mut resp = a.body.into_response();
    let h = resp.headers_mut();
    h.insert(CONTENT_TYPE, HeaderValue::from_static(a.mime));
    h.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=604800"),
    );
    resp
}

/// `GET /static/{*path}`
pub(crate) async fn static_file(Path(path): Path<String>) -> Response {
    match find(&path) {
        Some(a) => serve(a),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// `GET /favicon.ico` (browsers ask for it without looking at the page).
pub(crate) async fn favicon() -> Response {
    match find("favicon.svg") {
        Some(a) => serve(a),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `GET /robots.txt`
pub(crate) async fn robots() -> Response {
    (
        [(CONTENT_TYPE, "text/plain; charset=utf-8")],
        "User-agent: *\nDisallow: /cabinet\nDisallow: /admin\nDisallow: /auth\nAllow: /\n",
    )
        .into_response()
}
