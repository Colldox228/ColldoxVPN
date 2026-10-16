//! Cookies of the site (design §9 «Безопасность веба»):
//!
//! * `nq_session` — the session id (32 random bytes, base64url); the
//!   database keeps only its SHA-256. `HttpOnly; Path=/; SameSite=Lax`,
//!   `Secure` when `public_url` is https;
//! * `nq_ref` — a referral code from `/?ref=`, applied at the first login
//!   through the widget (30 days);
//! * `nq_flash` — a one-shot message shown by the next page (2 minutes).

use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::Response;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

pub(crate) const SESSION: &str = "nq_session";
pub(crate) const REF: &str = "nq_ref";
pub(crate) const FLASH: &str = "nq_flash";

/// How long `nq_ref` is kept (30 days).
pub(crate) const REF_MAX_AGE_S: i64 = 30 * 86_400;
/// How long a flash message waits for the next page.
pub(crate) const FLASH_MAX_AGE_S: i64 = 120;

/// The value of cookie `name` (the first one when sent several times).
pub(crate) fn get<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim().trim_matches('"'))
        .filter(|v| !v.is_empty())
}

/// A `Set-Cookie` value. `value` must be cookie-safe (base64url, codes);
/// `max_age_s = 0` deletes the cookie.
pub(crate) fn build(name: &str, value: &str, max_age_s: i64, secure: bool) -> HeaderValue {
    let mut s = format!("{name}={value}; Path=/; Max-Age={max_age_s}; HttpOnly; SameSite=Lax");
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| HeaderValue::from_static("invalid=; Max-Age=0"))
}

/// Deletes a cookie.
pub(crate) fn clear(name: &str, secure: bool) -> HeaderValue {
    build(name, "", 0, secure)
}

/// Adds a `Set-Cookie` header to a response.
pub(crate) fn add(resp: &mut Response, value: HeaderValue) {
    resp.headers_mut().append(SET_COOKIE, value);
}

/// Cookie-safe encoding of arbitrary text (flash messages).
pub(crate) fn encode_text(s: &str) -> String {
    URL_SAFE_NO_PAD.encode(s.as_bytes())
}

pub(crate) fn decode_text(s: &str) -> Option<String> {
    let bytes = URL_SAFE_NO_PAD.decode(s.as_bytes()).ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_build() {
        let mut h = HeaderMap::new();
        h.append(COOKIE, HeaderValue::from_static("a=1; nq_session=abc_-9"));
        h.append(COOKIE, HeaderValue::from_static("nq_ref=\"code1234\""));
        assert_eq!(get(&h, SESSION), Some("abc_-9"));
        assert_eq!(get(&h, REF), Some("code1234"));
        assert_eq!(get(&h, "a"), Some("1"));
        assert_eq!(get(&h, "missing"), None);
        let c = build(SESSION, "xyz", 60, true);
        assert_eq!(
            c.to_str().unwrap(),
            "nq_session=xyz; Path=/; Max-Age=60; HttpOnly; SameSite=Lax; Secure"
        );
        assert!(!clear(FLASH, false).to_str().unwrap().contains("Secure"));
        let t = "Готово: <b> & ✓";
        assert_eq!(decode_text(&encode_text(t)).as_deref(), Some(t));
        assert_eq!(decode_text("%%%"), None);
    }
}
