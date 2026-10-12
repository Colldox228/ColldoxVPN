//! HTTP APIs (docs/CONTROL_PLANE_API.md).
//!
//! * Admin API — separate listener (default 127.0.0.1:7800), bearer token
//!   compared in constant time, throttled after repeated failures.
//! * Node API — separate listener (default 127.0.0.1:7801), per-node tokens.
//!
//! Neither listener carries VPN traffic, and neither should be exposed to
//! the internet.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use nyqorix_common::api::NodeReport;
use serde::{Deserialize, Serialize};
use serde_json::json;
use subtle::ConstantTimeEq;
use tracing::{info, warn};

use crate::service::{IssuedProfile, Service, Settings};
use crate::store::{now, sha256_hex};

pub struct App {
    pub svc: Service,
    pub admin_token_hash: [u8; 32],
    failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
}

impl App {
    pub fn new(svc: Service, admin_token: &str) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, admin_token.trim().as_bytes());
        Self {
            svc,
            admin_token_hash: digest.as_ref().try_into().unwrap(),
            failures: Mutex::new(HashMap::new()),
        }
    }
}

const MAX_FAILURES: u32 = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);

pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        let msg = format!("{e:#}");
        let status = if msg.contains("not found") {
            StatusCode::NOT_FOUND
        } else if msg.contains("no server is ready")
            || msg.contains("limit")
            || msg.contains("UNIQUE")
            || msg.contains("could not be added")
        {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        ApiError(status, msg)
    }
}

type ApiResult<T> = Result<T, ApiError>;

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn admin_auth(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    let ip = peer.ip();
    {
        let mut f = app.failures.lock().unwrap();
        if let Some((n, since)) = f.get(&ip).copied() {
            if since.elapsed() > FAILURE_WINDOW {
                f.remove(&ip);
            } else if n >= MAX_FAILURES {
                return ApiError(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many failed attempts; wait a minute".into(),
                )
                .into_response();
            }
        }
    }
    let ok = bearer(req.headers())
        .map(|t| {
            let d = ring::digest::digest(&ring::digest::SHA256, t.trim().as_bytes());
            bool::from(d.as_ref().ct_eq(&app.admin_token_hash))
        })
        .unwrap_or(false);
    if !ok {
        let mut f = app.failures.lock().unwrap();
        let e = f.entry(ip).or_insert((0, Instant::now()));
        e.0 += 1;
        warn!(%ip, failures = e.0, "admin API authentication failed");
        return ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid or missing admin token".into(),
        )
        .into_response();
    }
    let mut resp = next.run(req).await;
    // Responses may contain profiles with private keys.
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    resp
}

// ---- admin handlers ---------------------------------------------------------

#[derive(Serialize)]
struct Status {
    product: String,
    version: &'static str,
    revision: u64,
    servers: usize,
    servers_online: usize,
    devices: usize,
    devices_active: usize,
    sessions: usize,
}

const ONLINE_WINDOW_S: i64 = 60;

async fn status(State(app): State<Arc<App>>) -> ApiResult<Json<Status>> {
    let s = &app.svc.store;
    let servers = s.servers()?;
    let devices = s.devices(false)?;
    let t = now();
    Ok(Json(Status {
        product: app.svc.cfg.product_name.clone(),
        version: env!("CARGO_PKG_VERSION"),
        revision: s.revision()?,
        servers: servers.len(),
        servers_online: servers
            .iter()
            .filter(|x| x.last_seen.is_some_and(|l| t - l <= ONLINE_WINDOW_S))
            .count(),
        devices: devices.len(),
        devices_active: devices.iter().filter(|d| d.revoked_at.is_none()).count(),
        sessions: s.sessions(t - ONLINE_WINDOW_S)?.len(),
    }))
}

async fn list_servers(State(app): State<Arc<App>>) -> ApiResult<impl IntoResponse> {
    let rev = app.svc.store.revision()?;
    let t = now();
    let v: Vec<_> = app
        .svc
        .store
        .servers()?
        .into_iter()
        .map(|s| {
            let online = s.last_seen.is_some_and(|l| t - l <= ONLINE_WINDOW_S);
            let in_sync = s.applied_revision >= rev;
            json!({ "server": s, "online": online, "in_sync": in_sync })
        })
        .collect();
    Ok(Json(v))
}

#[derive(Deserialize)]
struct NewServer {
    id: String,
    name: String,
    host: String,
    country: Option<String>,
}

async fn add_server(
    State(app): State<Arc<App>>,
    Json(b): Json<NewServer>,
) -> ApiResult<impl IntoResponse> {
    let token = app
        .svc
        .add_server(&b.id, &b.name, &b.host, b.country.as_deref())?;
    info!(server = %b.id, "server added");
    Ok((
        StatusCode::CREATED,
        Json(json!({ "server_id": b.id, "node_token": token })),
    ))
}

#[derive(Deserialize)]
struct PatchServer {
    name: Option<String>,
    host: Option<String>,
    country: Option<Option<String>>,
    enabled: Option<bool>,
}

async fn patch_server(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(b): Json<PatchServer>,
) -> ApiResult<impl IntoResponse> {
    if let Some(h) = &b.host {
        if !nyqorix_common::profile::valid_host(h) {
            return Err(ApiError(StatusCode::BAD_REQUEST, "invalid host".into()));
        }
    }
    let country = b.country.as_ref().map(|c| c.as_deref());
    app.svc.store.update_server(
        &id,
        b.name.as_deref(),
        b.host.as_deref(),
        country,
        b.enabled,
    )?;
    app.svc
        .store
        .audit("admin", "server.update", Some(&id), None)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rotate_token(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let token = app.svc.rotate_server_token(&id)?;
    Ok(Json(json!({ "server_id": id, "node_token": token })))
}

async fn delete_server(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    app.svc.store.remove_server(&id)?;
    app.svc
        .store
        .audit("admin", "server.remove", Some(&id), None)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_devices(State(app): State<Arc<App>>) -> ApiResult<impl IntoResponse> {
    Ok(Json(app.svc.store.devices(false)?))
}

#[derive(Deserialize)]
struct NewDeviceReq {
    name: String,
}

async fn add_device(
    State(app): State<Arc<App>>,
    Json(b): Json<NewDeviceReq>,
) -> ApiResult<(StatusCode, Json<IssuedProfile>)> {
    let issued = app.svc.add_device(&b.name)?;
    info!(device = %issued.device.id, "device added");
    Ok((StatusCode::CREATED, Json(issued)))
}

#[derive(Deserialize, Default)]
struct RevokeReq {
    reason: Option<String>,
}

async fn revoke_device(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    body: Option<Json<RevokeReq>>,
) -> ApiResult<impl IntoResponse> {
    let reason = body
        .and_then(|b| b.0.reason)
        .filter(|r| crate::service::valid_name(r));
    let changed = app.svc.revoke_device(&id, reason.as_deref())?;
    info!(device = %id, changed, "device revoked");
    Ok(Json(
        json!({ "device_id": id, "revoked": true, "changed": changed }),
    ))
}

async fn reissue_device(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
) -> ApiResult<Json<IssuedProfile>> {
    Ok(Json(app.svc.reissue_device(&id)?))
}

async fn purge_device(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    if !app.svc.store.purge_device(&id)? {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "device not found or not revoked (revoke it first)".into(),
        ));
    }
    app.svc
        .store
        .audit("admin", "device.purge", Some(&id), None)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sessions(State(app): State<Arc<App>>) -> ApiResult<impl IntoResponse> {
    Ok(Json(app.svc.store.sessions(now() - ONLINE_WINDOW_S)?))
}

#[derive(Deserialize)]
struct AuditQuery {
    limit: Option<u32>,
}

async fn audit(
    State(app): State<Arc<App>>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(app.svc.store.audit_log(q.limit.unwrap_or(100))?))
}

async fn get_settings(State(app): State<Arc<App>>) -> ApiResult<Json<Settings>> {
    Ok(Json(app.svc.settings()?))
}

async fn put_settings(
    State(app): State<Arc<App>>,
    Json(s): Json<Settings>,
) -> ApiResult<impl IntoResponse> {
    app.svc.set_settings(&s)?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn admin_router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/admin/v1/status", get(status))
        .route("/admin/v1/servers", get(list_servers).post(add_server))
        .route(
            "/admin/v1/servers/{id}",
            axum::routing::patch(patch_server).delete(delete_server),
        )
        .route("/admin/v1/servers/{id}/rotate-token", post(rotate_token))
        .route("/admin/v1/devices", get(list_devices).post(add_device))
        .route(
            "/admin/v1/devices/{id}",
            axum::routing::delete(purge_device),
        )
        .route("/admin/v1/devices/{id}/revoke", post(revoke_device))
        .route("/admin/v1/devices/{id}/reissue", post(reissue_device))
        .route("/admin/v1/sessions", get(sessions))
        .route("/admin/v1/audit", get(audit))
        .route("/admin/v1/settings", get(get_settings).put(put_settings))
        .layer(middleware::from_fn_with_state(app.clone(), admin_auth));
    Router::new()
        .route(
            "/healthz",
            get(|| async { Json(json!({ "status": "ok" })) }),
        )
        .merge(api)
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(app)
}

// ---- node API -----------------------------------------------------------------

#[derive(Deserialize)]
struct StateQuery {
    known_revision: Option<u64>,
}

fn node_from_token(app: &App, headers: &HeaderMap) -> ApiResult<crate::store::ServerRow> {
    let token = bearer(headers).ok_or(ApiError(
        StatusCode::UNAUTHORIZED,
        "missing node token".into(),
    ))?;
    app.svc
        .store
        .server_by_token(&sha256_hex(token.trim()))?
        .ok_or(ApiError(
            StatusCode::UNAUTHORIZED,
            "unknown node token".into(),
        ))
}

async fn node_state(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(q): Query<StateQuery>,
) -> ApiResult<Response> {
    let server = node_from_token(&app, &headers)?;
    let rev = app.svc.store.revision()?;
    if q.known_revision == Some(rev) {
        return Ok(StatusCode::NOT_MODIFIED.into_response());
    }
    let mut resp = Json(app.svc.node_state(&server)?).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    Ok(resp)
}

async fn node_report(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(r): Json<NodeReport>,
) -> ApiResult<impl IntoResponse> {
    let server = node_from_token(&app, &headers)?;
    if r.server_id != server.id {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "token belongs to another server".into(),
        ));
    }
    let first_report = server.info.is_none();
    app.svc.store.record_report(
        &server.id,
        &r.info,
        &r.health,
        r.applied_revision,
        &r.sessions,
    )?;
    if first_report {
        info!(server = %server.id, "node reported for the first time");
        app.svc.store.audit(
            "node",
            "server.first_report",
            Some(&server.id),
            Some(&r.info.node_version),
        )?;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub fn node_router(app: Arc<App>) -> Router {
    Router::new()
        .route("/node/v1/state", get(node_state))
        .route("/node/v1/report", post(node_report))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .with_state(app)
}
