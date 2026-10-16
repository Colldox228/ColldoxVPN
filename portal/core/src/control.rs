//! Client of the control plane admin API (docs/CONTROL_PLANE_API.md and
//! design §2), used with the separate «portal» token.
//!
//! The portal talks to the control plane only through [`ControlPlane`]:
//! [`HttpControlPlane`] in production, `testing::FakeControlPlane` in tests.
//! Issued profiles contain private keys: they pass through to the user and
//! are never stored or logged ([`CpIssued`]'s `Debug` hides them).

use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use hyper::{Method, StatusCode};
use nyqorix_common::api::{NodeHealth, ServerInfo};
use nyqorix_common::Profile;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::httpc::HttpClient;
use crate::util::{percent_encode, SecretString};

/// Owner label of a portal user's devices in the control plane.
pub fn owner_label(tg_id: i64) -> String {
    format!("tg:{tg_id}")
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ControlError {
    #[error("control plane unreachable: {0}")]
    Unreachable(String),
    #[error("control plane answered {status}: {message}")]
    Http { status: u16, message: String },
    #[error("unexpected control plane response: {0}")]
    Decode(String),
}

impl ControlError {
    pub fn status(&self) -> Option<u16> {
        match self {
            ControlError::Http { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn is_not_found(&self) -> bool {
        self.status() == Some(404)
    }

    pub fn is_conflict(&self) -> bool {
        self.status() == Some(409)
    }
}

/// A device as listed by the control plane (no secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpDevice {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub suspended: bool,
    #[serde(default)]
    pub suspend_reason: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub revoked_at: Option<i64>,
    #[serde(default)]
    pub revoke_reason: Option<String>,
    #[serde(default)]
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default)]
    pub tx_bytes: u64,
}

impl CpDevice {
    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
}

/// `POST /admin/v1/devices` and `…/reissue`: the device and its profile
/// with private keys (shown once).
#[derive(Clone, Serialize, Deserialize)]
pub struct CpIssued {
    pub device: CpDevice,
    pub profile: Profile,
    pub link: String,
}

impl std::fmt::Debug for CpIssued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CpIssued")
            .field("device", &self.device)
            .field("profile", &"<redacted>")
            .field("link", &"<redacted>")
            .finish()
    }
}

/// A server with its latest report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CpServer {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub country: Option<String>,
    pub host: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub info: Option<ServerInfo>,
    #[serde(default)]
    pub health: Option<NodeHealth>,
    #[serde(default)]
    pub applied_revision: u64,
    #[serde(default)]
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub created_at: i64,
    /// As judged by the control plane (report within its window).
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub in_sync: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct ServerEnvelope {
    server: CpServer,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    in_sync: bool,
}

/// An active session reported by a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpSession {
    pub server_id: String,
    pub device_id: String,
    pub transport: String,
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default)]
    pub tx_bytes: u64,
    #[serde(default)]
    pub age_s: u64,
    #[serde(default)]
    pub rtt_ms: Option<u32>,
    #[serde(default)]
    pub reported_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpStatus {
    #[serde(default)]
    pub product: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub servers: u64,
    #[serde(default)]
    pub servers_online: u64,
    #[serde(default)]
    pub devices: u64,
    /// Neither revoked nor suspended.
    #[serde(default)]
    pub devices_active: u64,
    /// Suspended and not revoked (subscription not active, blocked user,
    /// administrator's suspension).
    #[serde(default)]
    pub devices_suspended: u64,
    #[serde(default)]
    pub sessions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpAudit {
    #[serde(default)]
    pub id: i64,
    pub ts: i64,
    pub actor: String,
    pub action: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
}

/// `POST /admin/v1/servers`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewServer {
    pub id: String,
    pub name: String,
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
}

/// `PATCH /admin/v1/servers/{id}`: only the fields that are set change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// `Some(None)` clears the country.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// The control plane operations the portal uses.
#[async_trait]
pub trait ControlPlane: Send + Sync {
    async fn status(&self) -> Result<CpStatus, ControlError>;
    async fn list_servers(&self) -> Result<Vec<CpServer>, ControlError>;
    /// Returns the node token (shown once).
    async fn add_server(&self, server: &NewServer) -> Result<String, ControlError>;
    async fn update_server(&self, id: &str, patch: &ServerPatch) -> Result<(), ControlError>;
    async fn remove_server(&self, id: &str) -> Result<(), ControlError>;
    /// Returns the new node token (shown once).
    async fn rotate_server_token(&self, id: &str) -> Result<String, ControlError>;
    /// Devices, optionally only those with this owner label.
    async fn list_devices(&self, owner: Option<&str>) -> Result<Vec<CpDevice>, ControlError>;
    async fn create_device(
        &self,
        name: &str,
        owner: Option<&str>,
    ) -> Result<CpIssued, ControlError>;
    async fn reissue_device(&self, id: &str) -> Result<CpIssued, ControlError>;
    async fn revoke_device(&self, id: &str, reason: Option<&str>) -> Result<(), ControlError>;
    /// Idempotent; 409 for revoked devices.
    async fn suspend_device(&self, id: &str, reason: &str) -> Result<(), ControlError>;
    /// Idempotent; 409 for revoked devices.
    async fn resume_device(&self, id: &str) -> Result<(), ControlError>;
    async fn list_sessions(&self) -> Result<Vec<CpSession>, ControlError>;
    async fn audit(&self, limit: u32) -> Result<Vec<CpAudit>, ControlError>;
}

/// [`ControlPlane`] over HTTP (loopback, bearer token).
pub struct HttpControlPlane {
    base: String,
    token: SecretString,
    http: HttpClient,
    timeout: Duration,
}

impl std::fmt::Debug for HttpControlPlane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpControlPlane")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl HttpControlPlane {
    pub fn new(base: &str, token: SecretString, http: HttpClient) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            token,
            http,
            timeout: Duration::from_secs(30),
        }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Bytes, ControlError> {
        let auth = format!("Bearer {}", self.token.expose());
        let mut headers = vec![("authorization", auth.as_str())];
        let payload = match body {
            Some(b) => {
                headers.push(("content-type", "application/json"));
                Bytes::from(b.to_string())
            }
            None => Bytes::new(),
        };
        let resp = self
            .http
            .send(
                method,
                &format!("{}{}", self.base, path),
                &headers,
                payload,
                self.timeout,
            )
            .await
            .map_err(|e| ControlError::Unreachable(e.to_string()))?;
        if resp.status.is_success() {
            return Ok(resp.body);
        }
        let message = serde_json::from_slice::<Value>(&resp.body)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
            .unwrap_or_else(|| {
                resp.status
                    .canonical_reason()
                    .unwrap_or("request failed")
                    .to_string()
            });
        Err(ControlError::Http {
            status: resp.status.as_u16(),
            message,
        })
    }

    async fn call_json<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T, ControlError> {
        let bytes = self.call(method, path, body).await?;
        serde_json::from_slice(&bytes).map_err(|e| ControlError::Decode(e.to_string()))
    }
}

fn seg(id: &str) -> String {
    percent_encode(id)
}

fn node_token(v: &Value) -> Result<String, ControlError> {
    v.get("node_token")
        .and_then(|t| t.as_str())
        .map(str::to_string)
        .ok_or_else(|| ControlError::Decode("node_token missing".into()))
}

#[async_trait]
impl ControlPlane for HttpControlPlane {
    async fn status(&self) -> Result<CpStatus, ControlError> {
        self.call_json(Method::GET, "/admin/v1/status", None).await
    }

    async fn list_servers(&self) -> Result<Vec<CpServer>, ControlError> {
        let v: Vec<ServerEnvelope> = self
            .call_json(Method::GET, "/admin/v1/servers", None)
            .await?;
        Ok(v.into_iter()
            .map(|e| CpServer {
                online: e.online,
                in_sync: e.in_sync,
                ..e.server
            })
            .collect())
    }

    async fn add_server(&self, server: &NewServer) -> Result<String, ControlError> {
        let v: Value = self
            .call_json(Method::POST, "/admin/v1/servers", Some(json!(server)))
            .await?;
        node_token(&v)
    }

    async fn update_server(&self, id: &str, patch: &ServerPatch) -> Result<(), ControlError> {
        self.call(
            Method::PATCH,
            &format!("/admin/v1/servers/{}", seg(id)),
            Some(json!(patch)),
        )
        .await
        .map(|_| ())
    }

    async fn remove_server(&self, id: &str) -> Result<(), ControlError> {
        self.call(
            Method::DELETE,
            &format!("/admin/v1/servers/{}", seg(id)),
            None,
        )
        .await
        .map(|_| ())
    }

    async fn rotate_server_token(&self, id: &str) -> Result<String, ControlError> {
        let v: Value = self
            .call_json(
                Method::POST,
                &format!("/admin/v1/servers/{}/rotate-token", seg(id)),
                None,
            )
            .await?;
        node_token(&v)
    }

    async fn list_devices(&self, owner: Option<&str>) -> Result<Vec<CpDevice>, ControlError> {
        let path = match owner {
            Some(o) => format!("/admin/v1/devices?owner={}", percent_encode(o)),
            None => "/admin/v1/devices".to_string(),
        };
        let v: Vec<CpDevice> = self.call_json(Method::GET, &path, None).await?;
        // Defence in depth: a control plane that ignores the filter must not
        // make the portal act on other users' devices.
        Ok(match owner {
            Some(o) => v
                .into_iter()
                .filter(|d| d.owner.as_deref() == Some(o))
                .collect(),
            None => v,
        })
    }

    async fn create_device(
        &self,
        name: &str,
        owner: Option<&str>,
    ) -> Result<CpIssued, ControlError> {
        let body = match owner {
            Some(o) => json!({ "name": name, "owner": o }),
            None => json!({ "name": name }),
        };
        self.call_json(Method::POST, "/admin/v1/devices", Some(body))
            .await
    }

    async fn reissue_device(&self, id: &str) -> Result<CpIssued, ControlError> {
        self.call_json(
            Method::POST,
            &format!("/admin/v1/devices/{}/reissue", seg(id)),
            None,
        )
        .await
    }

    async fn revoke_device(&self, id: &str, reason: Option<&str>) -> Result<(), ControlError> {
        let body = match reason {
            Some(r) => json!({ "reason": r }),
            None => json!({}),
        };
        self.call(
            Method::POST,
            &format!("/admin/v1/devices/{}/revoke", seg(id)),
            Some(body),
        )
        .await
        .map(|_| ())
    }

    async fn suspend_device(&self, id: &str, reason: &str) -> Result<(), ControlError> {
        self.call(
            Method::POST,
            &format!("/admin/v1/devices/{}/suspend", seg(id)),
            Some(json!({ "reason": reason })),
        )
        .await
        .map(|_| ())
    }

    async fn resume_device(&self, id: &str) -> Result<(), ControlError> {
        self.call(
            Method::POST,
            &format!("/admin/v1/devices/{}/resume", seg(id)),
            None,
        )
        .await
        .map(|_| ())
    }

    async fn list_sessions(&self) -> Result<Vec<CpSession>, ControlError> {
        self.call_json(Method::GET, "/admin/v1/sessions", None)
            .await
    }

    async fn audit(&self, limit: u32) -> Result<Vec<CpAudit>, ControlError> {
        self.call_json(
            Method::GET,
            &format!("/admin/v1/audit?limit={}", limit.clamp(1, 1000)),
            None,
        )
        .await
    }
}

/// HTTP status code helper for callers matching on errors.
pub fn is_status(e: &ControlError, s: StatusCode) -> bool {
    e.status() == Some(s.as_u16())
}

#[cfg(test)]
mod tests {
    //! [`HttpControlPlane`] against a small axum imitation of the admin API
    //! (paths, bodies, status codes and JSON shapes of the real one).
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use axum::extract::{Path, Query, State};
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use axum::{Json, Router};

    const TOKEN: &str = "portal-token-0123456789abcdef0123456789abcdef";

    #[derive(Default)]
    struct Mock {
        devices: Mutex<Vec<CpDevice>>,
        bodies: Mutex<Vec<(String, Value)>>,
    }

    fn sample_profile(id: &str) -> Profile {
        crate::testing::sample_profile(id, "Phone")
    }

    fn authed(h: &HeaderMap) -> bool {
        h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"))
    }

    fn unauthorized() -> axum::response::Response {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "invalid or missing admin token"})),
        )
            .into_response()
    }

    async fn devices_get(
        State(m): State<Arc<Mock>>,
        h: HeaderMap,
        Query(q): Query<HashMap<String, String>>,
    ) -> axum::response::Response {
        if !authed(&h) {
            return unauthorized();
        }
        let all = m.devices.lock().unwrap().clone();
        let v: Vec<CpDevice> = match q.get("owner") {
            Some(o) => all
                .into_iter()
                .filter(|d| d.owner.as_deref() == Some(o.as_str()))
                .collect(),
            None => all,
        };
        Json(v).into_response()
    }

    async fn devices_post(
        State(m): State<Arc<Mock>>,
        h: HeaderMap,
        Json(b): Json<Value>,
    ) -> axum::response::Response {
        if !authed(&h) {
            return unauthorized();
        }
        m.bodies.lock().unwrap().push(("create".into(), b.clone()));
        let id = format!("dev-{}", m.devices.lock().unwrap().len() + 1);
        let d = CpDevice {
            id: id.clone(),
            name: b["name"].as_str().unwrap().into(),
            owner: b["owner"].as_str().map(str::to_string),
            suspended: false,
            suspend_reason: None,
            created_at: 1,
            revoked_at: None,
            revoke_reason: None,
            last_seen: None,
            rx_bytes: 0,
            tx_bytes: 0,
        };
        m.devices.lock().unwrap().push(d.clone());
        let p = sample_profile(&id);
        (
            StatusCode::CREATED,
            Json(json!({"device": d, "link": p.to_link(), "profile": p})),
        )
            .into_response()
    }

    async fn device_action(
        State(m): State<Arc<Mock>>,
        h: HeaderMap,
        Path((id, action)): Path<(String, String)>,
        body: Option<Json<Value>>,
    ) -> axum::response::Response {
        if !authed(&h) {
            return unauthorized();
        }
        m.bodies.lock().unwrap().push((
            format!("{action}:{id}"),
            body.map(|b| b.0).unwrap_or(Value::Null),
        ));
        let mut devs = m.devices.lock().unwrap();
        let Some(d) = devs.iter_mut().find(|d| d.id == id) else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("device '{id}' not found")})),
            )
                .into_response();
        };
        match action.as_str() {
            "suspend" | "resume" if d.revoked_at.is_some() => (
                StatusCode::CONFLICT,
                Json(json!({"error": "device is revoked"})),
            )
                .into_response(),
            "suspend" => {
                d.suspended = true;
                d.suspend_reason = Some("subscription expired".into());
                StatusCode::NO_CONTENT.into_response()
            }
            "resume" => {
                d.suspended = false;
                d.suspend_reason = None;
                StatusCode::NO_CONTENT.into_response()
            }
            "revoke" => {
                d.revoked_at = Some(2);
                Json(json!({"device_id": id, "revoked": true, "changed": true})).into_response()
            }
            "reissue" => {
                let p = sample_profile(&id);
                Json(json!({"device": d.clone(), "link": p.to_link(), "profile": p}))
                    .into_response()
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn start() -> (String, Arc<Mock>) {
        let m = Arc::new(Mock::default());
        let app = Router::new()
            .route("/admin/v1/devices", get(devices_get).post(devices_post))
            .route("/admin/v1/devices/{id}/{action}", post(device_action))
            .route(
                "/admin/v1/servers",
                get(|| async {
                    Json(json!([{
                        "server": {"id": "fra-1", "name": "Frankfurt", "country": "DE",
                            "host": "203.0.113.10", "enabled": true, "info": null, "health": null,
                            "applied_revision": 3, "last_seen": 1000, "created_at": 1},
                        "online": true, "in_sync": true
                    }]))
                })
                .post(|Json(b): Json<Value>| async move {
                    (
                        StatusCode::CREATED,
                        Json(json!({"server_id": b["id"], "node_token": "n".repeat(64)})),
                    )
                }),
            )
            .route(
                "/admin/v1/servers/{id}",
                axum::routing::patch(|| async { StatusCode::NO_CONTENT })
                    .delete(|Path(id): Path<String>| async move {
                        if id == "fra-1" {
                            StatusCode::NO_CONTENT.into_response()
                        } else {
                            (StatusCode::NOT_FOUND, Json(json!({"error": "server not found"})))
                                .into_response()
                        }
                    }),
            )
            .route(
                "/admin/v1/servers/{id}/rotate-token",
                post(|Path(id): Path<String>| async move {
                    Json(json!({"server_id": id, "node_token": "r".repeat(64)}))
                }),
            )
            .route(
                "/admin/v1/sessions",
                get(|| async {
                    Json(json!([{"server_id": "fra-1", "device_id": "dev-1", "transport": "wireguard",
                        "rx_bytes": 10, "tx_bytes": 20, "age_s": 5, "rtt_ms": null, "reported_at": 990}]))
                }),
            )
            .route(
                "/admin/v1/status",
                get(|| async {
                    Json(json!({"product": "Nyqorix VPN", "version": "0.1.0", "revision": 7,
                        "servers": 1, "servers_online": 1, "devices": 3, "devices_active": 1,
                        "devices_suspended": 1, "sessions": 1}))
                }),
            )
            .route(
                "/admin/v1/audit",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    assert_eq!(q.get("limit").map(String::as_str), Some("5"));
                    Json(json!([{"id": 1, "ts": 5, "actor": "portal", "action": "device.add",
                        "target": "dev-1", "detail": null}]))
                }),
            )
            .with_state(m.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (format!("http://{addr}"), m)
    }

    #[tokio::test]
    async fn http_control_plane_against_mock_api() {
        let (base, mock) = start().await;
        let cp = HttpControlPlane::new(&base, SecretString::new(TOKEN), HttpClient::new());
        assert!(!format!("{cp:?}").contains(TOKEN));

        let issued = cp.create_device("42:Телефон", Some("tg:42")).await.unwrap();
        assert_eq!(issued.device.owner.as_deref(), Some("tg:42"));
        assert_eq!(issued.profile.device_id, issued.device.id);
        assert!(issued.link.starts_with("nyqorix://import/"));
        let dbg = format!("{issued:?}");
        assert!(!dbg.contains(&issued.link) && dbg.contains("<redacted>"));
        cp.create_device("7:Ноутбук", Some("tg:7")).await.unwrap();
        cp.create_device("admin box", None).await.unwrap();
        assert_eq!(
            mock.bodies.lock().unwrap()[0].1,
            json!({"name": "42:Телефон", "owner": "tg:42"})
        );
        assert_eq!(
            mock.bodies.lock().unwrap()[2].1,
            json!({"name": "admin box"})
        );

        assert_eq!(cp.list_devices(None).await.unwrap().len(), 3);
        let mine = cp.list_devices(Some("tg:42")).await.unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].id, issued.device.id);

        cp.suspend_device(&issued.device.id, "subscription expired")
            .await
            .unwrap();
        let d = &cp.list_devices(Some("tg:42")).await.unwrap()[0];
        assert!(d.suspended);
        assert_eq!(d.suspend_reason.as_deref(), Some("subscription expired"));
        assert!(mock.bodies.lock().unwrap().contains(&(
            format!("suspend:{}", issued.device.id),
            json!({"reason": "subscription expired"})
        )));
        cp.resume_device(&issued.device.id).await.unwrap();
        assert!(!cp.list_devices(Some("tg:42")).await.unwrap()[0].suspended);

        let re = cp.reissue_device(&issued.device.id).await.unwrap();
        assert_eq!(re.device.id, issued.device.id);

        cp.revoke_device(&issued.device.id, Some("deleted by user"))
            .await
            .unwrap();
        let e = cp.suspend_device(&issued.device.id, "x").await.unwrap_err();
        assert!(e.is_conflict(), "{e}");
        assert!(is_status(&e, StatusCode::CONFLICT));
        let e = cp.resume_device("nope").await.unwrap_err();
        assert!(e.is_not_found());
        assert_eq!(
            e.to_string(),
            "control plane answered 404: device 'nope' not found"
        );

        let servers = cp.list_servers().await.unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].id, "fra-1");
        assert!(servers[0].online && servers[0].in_sync);
        assert_eq!(servers[0].last_seen, Some(1000));
        let t = cp
            .add_server(&NewServer {
                id: "ams-1".into(),
                name: "Amsterdam".into(),
                host: "198.51.100.7".into(),
                country: Some("NL".into()),
            })
            .await
            .unwrap();
        assert_eq!(t.len(), 64);
        cp.update_server(
            "fra-1",
            &ServerPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            cp.rotate_server_token("fra-1").await.unwrap(),
            "r".repeat(64)
        );
        cp.remove_server("fra-1").await.unwrap();
        assert!(cp.remove_server("zzz").await.unwrap_err().is_not_found());

        let s = cp.list_sessions().await.unwrap();
        assert_eq!(s[0].tx_bytes, 20);
        let st = cp.status().await.unwrap();
        assert_eq!(
            (st.revision, st.devices_active, st.devices_suspended),
            (7, 1, 1)
        );
        assert_eq!(cp.audit(5).await.unwrap()[0].actor, "portal");

        // Wrong token → 401 with the API's message; the token never shows.
        let bad = HttpControlPlane::new(&base, SecretString::new("wrong"), HttpClient::new());
        let e = bad.list_devices(None).await.unwrap_err();
        assert_eq!(e.status(), Some(401));
        assert!(!e.to_string().contains("wrong"));

        // Unreachable control plane.
        let down = HttpControlPlane::new(
            "http://127.0.0.1:9",
            SecretString::new(TOKEN),
            HttpClient::new(),
        );
        assert!(matches!(
            down.status().await.unwrap_err(),
            ControlError::Unreachable(_)
        ));
    }

    #[tokio::test]
    async fn owner_filter_is_enforced_client_side() {
        // A control plane that ignores ?owner= (older version).
        let app = Router::new().route(
            "/admin/v1/devices",
            get(|| async {
                Json(json!([
                    {"id": "a", "name": "1:x", "owner": "tg:1", "created_at": 1},
                    {"id": "b", "name": "2:y", "owner": "tg:2", "created_at": 1},
                    {"id": "c", "name": "z", "created_at": 1}
                ]))
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let cp = HttpControlPlane::new(
            &format!("http://{addr}"),
            SecretString::new(TOKEN),
            HttpClient::new(),
        );
        let v = cp.list_devices(Some("tg:1")).await.unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, "a");
        assert!(!v[0].suspended, "missing fields default");
        assert_eq!(cp.list_devices(None).await.unwrap().len(), 3);
    }
}
