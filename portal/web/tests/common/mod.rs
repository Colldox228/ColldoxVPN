//! Helpers for the website tests: a router on a [`TestApp`] and a tiny
//! HTTP client on top of `tower::ServiceExt::oneshot`.
#![allow(dead_code)]

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use nyqorix_portal_core::domain::User;
use nyqorix_portal_core::testing::{TestApp, TestAppBuilder};
use tower::ServiceExt;

pub struct Web {
    pub t: TestApp,
    pub router: Router,
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Resp {
    pub fn location(&self) -> &str {
        self.headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }

    pub fn set_cookies(&self) -> Vec<String> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok().map(str::to_string))
            .collect()
    }

    /// `Set-Cookie` line for `name`.
    pub fn set_cookie(&self, name: &str) -> Option<String> {
        self.set_cookies()
            .into_iter()
            .find(|c| c.starts_with(&format!("{name}=")))
    }

    /// The value set for cookie `name`.
    pub fn cookie_value(&self, name: &str) -> Option<String> {
        self.set_cookie(name)
            .map(|c| c.split(';').next().unwrap_or("")[name.len() + 1..].to_string())
    }
}

/// A signed-in browser.
#[derive(Clone)]
pub struct Session {
    pub cookie: String,
    pub csrf: String,
}

impl Web {
    pub async fn new() -> Self {
        Self::with(TestApp::builder()).await
    }

    pub async fn with(b: TestAppBuilder) -> Self {
        let t = b.build().await;
        let router = nyqorix_portal_web::router(t.app.clone());
        Self { t, router }
    }

    /// The origin browsers send for this site.
    pub fn origin(&self) -> String {
        let p = self.t.app.public_url();
        if p.is_empty() {
            "http://localhost".to_string()
        } else {
            p.to_string()
        }
    }

    fn host(&self) -> String {
        self.origin()
            .split("://")
            .nth(1)
            .unwrap_or("localhost")
            .to_string()
    }

    pub async fn send(&self, mut req: Request<Body>) -> Resp {
        if !req.headers().contains_key(header::HOST) {
            req.headers_mut()
                .insert(header::HOST, self.host().parse().unwrap());
        }
        if req.extensions().get::<ConnectInfo<SocketAddr>>().is_none() {
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([198, 51, 100, 7], 40000))));
        }
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        Resp {
            status,
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    pub async fn get(&self, path: &str, s: Option<&Session>) -> Resp {
        let mut b = Request::get(path);
        if let Some(s) = s {
            b = b.header(header::COOKIE, s.cookie.clone());
        }
        self.send(b.body(Body::empty()).unwrap()).await
    }

    pub async fn get_with_cookie(&self, path: &str, cookie: &str) -> Resp {
        self.send(
            Request::get(path)
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    /// POST a form from this site (correct `Origin`).
    pub async fn post(&self, path: &str, s: Option<&Session>, form: &[(&str, &str)]) -> Resp {
        self.post_from(path, s, form, Some(&self.origin())).await
    }

    /// POST a form with the given `Origin` (or none).
    pub async fn post_from(
        &self,
        path: &str,
        s: Option<&Session>,
        form: &[(&str, &str)],
        origin: Option<&str>,
    ) -> Resp {
        let body = serde_urlencoded::to_string(form).unwrap();
        let mut b =
            Request::post(path).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        if let Some(s) = s {
            b = b.header(header::COOKIE, s.cookie.clone());
        }
        self.send(b.body(Body::from(body)).unwrap()).await
    }

    /// POST a form with the session's CSRF token added.
    pub async fn submit(&self, path: &str, s: &Session, form: &[(&str, &str)]) -> Resp {
        let mut f: Vec<(&str, &str)> = vec![("csrf", s.csrf.as_str())];
        f.extend_from_slice(form);
        self.post(path, Some(s), &f).await
    }

    /// A session for `user` (as if signed in).
    pub async fn login(&self, user: &User) -> Session {
        let (raw, csrf) = self
            .t
            .portal()
            .create_session(user.id, false, Some("198.51.100.7"), Some("test"))
            .await
            .unwrap();
        Session {
            cookie: format!("nq_session={raw}"),
            csrf,
        }
    }

    /// An admin session (12 hours) for `user`, as after `/login?scope=admin`.
    pub async fn admin_login(&self, user: &User) -> Session {
        let (raw, csrf) = self
            .t
            .portal()
            .create_session(user.id, true, Some("198.51.100.7"), Some("test"))
            .await
            .unwrap();
        Session {
            cookie: format!("nq_session={raw}"),
            csrf,
        }
    }

    /// Registers a user and signs them in.
    pub async fn user_session(&self, tg_id: i64, name: &str) -> (User, Session) {
        let u = self.t.user(tg_id, name).await;
        let s = self.login(&u).await;
        (u, s)
    }
}
