//! Shared HTTP/1.1 client for outgoing calls (Telegram Bot API, CryptoBot,
//! control plane): hyper + rustls with the *ring* provider and the Mozilla
//! root store compiled in (`webpki-roots`). No OpenSSL, no aws-lc.
//!
//! URLs of the Bot API contain the bot token, so neither requests nor
//! transport errors are ever formatted with their URL: errors carry only a
//! short description.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, StatusCode};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;

/// Largest response body accepted (Telegram updates, invoice lists).
pub const MAX_RESPONSE: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    #[error("invalid request: {0}")]
    Request(String),
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("timed out after {0} s")]
    Timeout(u64),
    #[error("reading the response failed: {0}")]
    Body(String),
}

/// A cheap-to-clone client (connection pool shared between clones).
#[derive(Clone)]
pub struct HttpClient {
    inner: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

impl std::fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HttpClient")
    }
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

/// A response: status and the whole body.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: StatusCode,
    pub body: Bytes,
}

impl HttpClient {
    pub fn new() -> Self {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(Duration::from_secs(10)));
        http.set_nodelay(true);
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_or_http()
            .enable_http1()
            .wrap_connector(http);
        let inner = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(60))
            .build(https);
        Self { inner }
    }

    /// Sends one request and reads the whole response (up to
    /// [`MAX_RESPONSE`]) within `timeout`.
    pub async fn send(
        &self,
        method: Method,
        url: &str,
        headers: &[(&str, &str)],
        body: Bytes,
        timeout: Duration,
    ) -> Result<HttpResponse, HttpError> {
        let mut b = Request::builder().method(method).uri(url);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        // The builder error would mention the URI: describe it generically.
        let req = b
            .body(Full::new(body))
            .map_err(|_| HttpError::Request("malformed URL or header".into()))?;
        let fut = async {
            let resp = self
                .inner
                .request(req)
                .await
                .map_err(|e| HttpError::Connect(describe(&e)))?;
            let status = resp.status();
            let body = Limited::new(resp.into_body(), MAX_RESPONSE)
                .collect()
                .await
                .map_err(|e| HttpError::Body(e.to_string()))?
                .to_bytes();
            Ok(HttpResponse { status, body })
        };
        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| HttpError::Timeout(timeout.as_secs()))?
    }

    /// POST with a JSON body.
    pub async fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &serde_json::Value,
        timeout: Duration,
    ) -> Result<HttpResponse, HttpError> {
        let mut h: Vec<(&str, &str)> = headers.to_vec();
        h.push(("content-type", "application/json"));
        self.send(
            Method::POST,
            url,
            &h,
            Bytes::from(body.to_string()),
            timeout,
        )
        .await
    }
}

/// Error chain of a hyper client error without the request URI.
fn describe(e: &hyper_util::client::legacy::Error) -> String {
    use std::error::Error;
    let mut parts = vec![if e.is_connect() {
        "cannot connect".to_string()
    } else {
        "request failed".to_string()
    }];
    let mut src = e.source();
    while let Some(s) = src {
        let t = s.to_string();
        if !t.contains("://") && !parts.contains(&t) {
            parts.push(t);
        }
        src = s.source();
    }
    parts.join(": ")
}

/// Builds a `multipart/form-data` body. Returns (content type, body).
#[derive(Debug, Default)]
pub struct Multipart {
    boundary: String,
    body: Vec<u8>,
}

impl Multipart {
    pub fn new() -> Self {
        Self {
            boundary: format!("nyqorix-{}", crate::util::random_code(24)),
            body: Vec::new(),
        }
    }

    fn header(&mut self, disposition: &str, content_type: Option<&str>) {
        self.body
            .extend_from_slice(format!("--{}\r\n", self.boundary).as_bytes());
        self.body.extend_from_slice(
            format!("Content-Disposition: form-data; {disposition}\r\n").as_bytes(),
        );
        if let Some(ct) = content_type {
            self.body
                .extend_from_slice(format!("Content-Type: {ct}\r\n").as_bytes());
        }
        self.body.extend_from_slice(b"\r\n");
    }

    pub fn text(&mut self, name: &str, value: &str) -> &mut Self {
        self.header(&format!("name=\"{}\"", quote(name)), None);
        self.body.extend_from_slice(value.as_bytes());
        self.body.extend_from_slice(b"\r\n");
        self
    }

    pub fn file(
        &mut self,
        name: &str,
        filename: &str,
        content_type: &str,
        data: &[u8],
    ) -> &mut Self {
        self.header(
            &format!("name=\"{}\"; filename=\"{}\"", quote(name), quote(filename)),
            Some(content_type),
        );
        self.body.extend_from_slice(data);
        self.body.extend_from_slice(b"\r\n");
        self
    }

    pub fn finish(mut self) -> (String, Bytes) {
        self.body
            .extend_from_slice(format!("--{}--\r\n", self.boundary).as_bytes());
        (
            format!("multipart/form-data; boundary={}", self.boundary),
            Bytes::from(self.body),
        )
    }
}

/// Quoted-string content for Content-Disposition: no quotes, backslashes
/// or line breaks.
fn quote(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '"' | '\\' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_layout() {
        let mut m = Multipart::new();
        m.text("chat_id", "42")
            .file("photo", "qr\".png", "image/png", b"\x89PNG");
        let (ct, body) = m.finish();
        let boundary = ct.strip_prefix("multipart/form-data; boundary=").unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with(&format!("--{boundary}\r\n")));
        assert!(text.contains("name=\"chat_id\"\r\n\r\n42\r\n"));
        assert!(text.contains("filename=\"qr_.png\"\r\nContent-Type: image/png\r\n\r\n"));
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));
    }

    #[tokio::test]
    async fn plain_http_roundtrip_and_errors_without_urls() {
        use axum::routing::post;
        let app = axum::Router::new().route(
            "/echo",
            post(|body: Bytes| async move { (StatusCode::CREATED, body) }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let c = HttpClient::new();
        let r = c
            .post_json(
                &format!("http://{addr}/echo"),
                &[],
                &serde_json::json!({"a": 1}),
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_eq!(r.status, StatusCode::CREATED);
        assert_eq!(&r.body[..], br#"{"a":1}"#);

        // Nothing listens on port 9 of 127.0.0.1: the error must not echo
        // the URL (Bot API URLs contain the token).
        let e = c
            .send(
                Method::GET,
                "http://127.0.0.1:9/botSECRET/getMe",
                &[],
                Bytes::new(),
                Duration::from_secs(5),
            )
            .await
            .unwrap_err();
        assert!(!e.to_string().contains("SECRET"), "{e}");
        let e = c
            .send(
                Method::GET,
                "not a url",
                &[],
                Bytes::new(),
                Duration::from_secs(1),
            )
            .await
            .unwrap_err();
        assert_eq!(e, HttpError::Request("malformed URL or header".into()));
    }
}
