//! Request guards for every route of the site (design §9 «Безопасность
//! веба»):
//!
//! * security headers on every response (CSP exactly as in the design);
//! * the client address: `X-Forwarded-For` only when `trust_proxy` is on
//!   and the connection comes from the loopback (Caddy on the same host);
//! * `Origin` (or `Referer`) must be the site itself for every state
//!   changing request except the payment webhooks;
//! * rate limits: login and one-time links 10/min per IP, form posts
//!   60/min per session (per IP without one), webhooks a separate limit.
//!
//! The router must be served with
//! `into_make_service_with_connect_info::<SocketAddr>()`; without the peer
//! address the forwarded header is never trusted.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{HeaderName, HOST, ORIGIN, REFERER, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use nyqorix_portal_core::AppState;

use crate::cookies;
use crate::render::error_page_bare;

/// `Content-Security-Policy` of design §9. The only external script is the
/// Telegram Login Widget; there are no inline scripts or styles.
pub const CSP: &str = "default-src 'self'; script-src 'self' https://telegram.org; \
frame-src https://oauth.telegram.org; img-src 'self' data: https://t.me https://telegram.org; \
style-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; \
form-action 'self' https://t.me https://pay.crypt.bot";

/// Requests that are not checked for `Origin` (servers post them).
pub(crate) const WEBHOOK_PATHS: [&str; 2] = ["/pay/cryptobot", "/tg/webhook"];

pub(crate) const LOGIN_PER_MIN: u32 = 10;
pub(crate) const POST_PER_MIN: u32 = 60;
pub(crate) const WEBHOOK_PER_MIN: u32 = 600;

/// Adds the security headers of design §9 to every response.
pub(crate) async fn security_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(CSP),
    );
    h.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("same-origin"),
    );
    h.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    resp
}

/// Address of the client as decided by [`guard`] (request extension).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClientIp(pub IpAddr);

/// The client address: the peer, or the last `X-Forwarded-For` entry when
/// the peer is the local reverse proxy and `trust_proxy` is set.
pub(crate) fn client_ip(
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
    trust_proxy: bool,
) -> IpAddr {
    let Some(peer) = peer else {
        return IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    };
    let peer_ip = peer.ip();
    if trust_proxy && peer_ip.is_loopback() {
        let forwarded = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .map(str::trim)
            .rfind(|s| !s.is_empty())
            .and_then(|s| s.parse::<IpAddr>().ok());
        if let Some(ip) = forwarded {
            return ip;
        }
    }
    peer_ip
}

/// `scheme://host[:port]` of a URL (lower case), `None` if it has none.
fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if scheme.is_empty() || host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host}").to_ascii_lowercase())
}

/// `Origin` (or, without it, `Referer`) names this site: `public_url`, or
/// with a local-only site (no `public_url`) the `Host` the request came to.
pub(crate) fn same_origin(headers: &HeaderMap, public_url: &str) -> bool {
    let header = |n| headers.get(n).and_then(|v: &HeaderValue| v.to_str().ok());
    let claimed = match header(ORIGIN) {
        Some("null") => return false,
        Some(o) => origin_of(o),
        None => header(REFERER).and_then(origin_of),
    };
    let Some(claimed) = claimed else {
        return false;
    };
    if !public_url.is_empty() {
        return origin_of(public_url).is_some_and(|o| o == claimed);
    }
    match header(HOST) {
        Some(host) => {
            let host = host.to_ascii_lowercase();
            claimed == format!("http://{host}") || claimed == format!("https://{host}")
        }
        None => false,
    }
}

/// Fixed-window counters per key.
pub(crate) struct RateLimiter {
    limit: u32,
    window: Duration,
    hasher: RandomState,
    map: Mutex<HashMap<u64, (Instant, u32)>>,
}

impl RateLimiter {
    pub(crate) fn new(limit: u32, window: Duration) -> Self {
        Self {
            limit,
            window,
            hasher: RandomState::new(),
            map: Mutex::new(HashMap::new()),
        }
    }

    /// Counts a hit; `Err(seconds to wait)` over the limit.
    pub(crate) fn hit(&self, key: &str) -> Result<(), u64> {
        let k = self.hasher.hash_one(key);
        let now = Instant::now();
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        if map.len() > 50_000 {
            let window = self.window;
            map.retain(|_, (start, _)| now.duration_since(*start) < window);
        }
        let entry = map.entry(k).or_insert((now, 0));
        if now.duration_since(entry.0) >= self.window {
            *entry = (now, 0);
        }
        if entry.1 >= self.limit {
            let left = self.window.saturating_sub(now.duration_since(entry.0));
            return Err(left.as_secs().max(1));
        }
        entry.1 += 1;
        Ok(())
    }
}

/// State of [`guard`].
pub(crate) struct Guard {
    pub app: AppState,
    pub login: RateLimiter,
    pub post: RateLimiter,
    pub webhook: RateLimiter,
}

impl Guard {
    pub(crate) fn new(app: AppState) -> Arc<Self> {
        let min = Duration::from_secs(60);
        Arc::new(Self {
            app,
            login: RateLimiter::new(LOGIN_PER_MIN, min),
            post: RateLimiter::new(POST_PER_MIN, min),
            webhook: RateLimiter::new(WEBHOOK_PER_MIN, min),
        })
    }
}

fn too_many(retry_after: u64) -> Response {
    let mut resp = error_page_bare(
        StatusCode::TOO_MANY_REQUESTS,
        "Слишком много запросов",
        "Подождите минуту и попробуйте снова.",
    );
    if let Ok(v) = HeaderValue::from_str(&retry_after.to_string()) {
        resp.headers_mut().insert(RETRY_AFTER, v);
    }
    resp
}

/// Client address, `Origin` check and rate limits.
pub(crate) async fn guard(State(g): State<Arc<Guard>>, mut req: Request, next: Next) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    let ip = client_ip(peer, req.headers(), g.app.config.trust_proxy);
    req.extensions_mut().insert(ClientIp(ip));
    let path = req.uri().path().to_string();
    let ip_key = ip.to_string();

    if WEBHOOK_PATHS.contains(&path.as_str()) {
        if let Err(s) = g.webhook.hit(&ip_key) {
            return too_many(s);
        }
        return next.run(req).await;
    }
    if path.starts_with("/auth/") {
        if let Err(s) = g.login.hit(&ip_key) {
            tracing::warn!(code = "rate_limited", %ip, "login rate limit");
            return too_many(s);
        }
    }
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe {
        if !same_origin(req.headers(), g.app.public_url()) {
            tracing::warn!(code = "bad_origin", %ip, path, "cross-site request refused");
            return error_page_bare(
                StatusCode::FORBIDDEN,
                "Запрос отклонён",
                "Проверка безопасности не пройдена: запрос пришёл не с этого сайта. Обновите страницу и повторите.",
            );
        }
        let key = match cookies::get(req.headers(), cookies::SESSION) {
            Some(s) => format!("s:{s}"),
            None => format!("ip:{ip_key}"),
        };
        if let Err(s) = g.post.hit(&key) {
            return too_many(s);
        }
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, HeaderValue::from_static(v));
        }
        h
    }

    #[test]
    fn forwarded_for_only_from_loopback() {
        let h = headers(&[("x-forwarded-for", "10.0.0.1, 198.51.100.7")]);
        let local: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let remote: SocketAddr = "203.0.113.5:5000".parse().unwrap();
        assert_eq!(
            client_ip(Some(local), &h, true),
            "198.51.100.7".parse::<IpAddr>().unwrap()
        );
        assert_eq!(client_ip(Some(local), &h, false), local.ip());
        assert_eq!(client_ip(Some(remote), &h, true), remote.ip());
        assert_eq!(client_ip(None, &h, true), IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let junk = headers(&[("x-forwarded-for", "not-an-ip")]);
        assert_eq!(client_ip(Some(local), &junk, true), local.ip());
    }

    #[test]
    fn origin_rules() {
        let site = "https://vpn.example.com";
        assert!(same_origin(
            &headers(&[("origin", "https://vpn.example.com")]),
            site
        ));
        assert!(same_origin(
            &headers(&[("origin", "https://VPN.example.com")]),
            site
        ));
        assert!(!same_origin(
            &headers(&[("origin", "https://evil.example")]),
            site
        ));
        assert!(!same_origin(
            &headers(&[("origin", "http://vpn.example.com")]),
            site
        ));
        assert!(!same_origin(&headers(&[("origin", "null")]), site));
        assert!(!same_origin(&headers(&[]), site));
        assert!(same_origin(
            &headers(&[("referer", "https://vpn.example.com/cabinet?x=1")]),
            site
        ));
        assert!(!same_origin(
            &headers(&[("referer", "https://vpn.example.com.evil.example/")]),
            site
        ));
        // Local-only site: the Host header decides.
        assert!(same_origin(
            &headers(&[
                ("origin", "http://127.0.0.1:8090"),
                ("host", "127.0.0.1:8090")
            ]),
            ""
        ));
        assert!(!same_origin(
            &headers(&[
                ("origin", "http://evil.example"),
                ("host", "127.0.0.1:8090")
            ]),
            ""
        ));
    }

    #[test]
    fn limiter_counts_per_key() {
        let l = RateLimiter::new(2, Duration::from_secs(60));
        assert!(l.hit("a").is_ok());
        assert!(l.hit("a").is_ok());
        let wait = l.hit("a").unwrap_err();
        assert!((1..=60).contains(&wait));
        assert!(l.hit("b").is_ok());
        let z = RateLimiter::new(1, Duration::from_millis(0));
        assert!(z.hit("a").is_ok());
        assert!(z.hit("a").is_ok(), "window elapsed");
    }
}
