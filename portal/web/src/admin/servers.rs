//! Servers (proxy to the control plane) and monitoring (design §10):
//!
//! * `GET /admin/servers` — list with health; `POST /admin/servers` adds a
//!   server and shows its node token **once** (never stored or logged by
//!   the portal) with the exact commands for the new node;
//! * `POST /admin/servers/{id}/enable|disable|rotate-token|remove`
//!   (disable, rotate and remove need a confirmation step);
//! * `GET /admin/servers/{id}?range=24h|7d` — monitoring: status, version,
//!   uptime and availability from `metrics_samples`, sessions, traffic,
//!   warnings, charts;
//! * `GET /admin/sessions` — live sessions of all servers.

use std::collections::HashMap;

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use nyqorix_portal_core::control::{CpDevice, CpSession, NewServer};
use nyqorix_portal_core::domain::{MetricPoint, ServerView};
use nyqorix_portal_core::util::DAY;
use nyqorix_portal_core::{AppState, PortalError};
use serde::Deserialize;

use super::{confirm_page, confirmed, Admin, AdminCtx, AdminForm, Confirm, UserRef};
use crate::charts::{buckets, positive_deltas, Agg, Chart, Kind, Series, Unit};
use crate::ctx::{Ctx, FlashKind};
use crate::render::{
    error_page, no_store, page, portal_error_page, redirect_error, redirect_flash,
};
use crate::views;

/// A server older than this without a sample is "no data" for uptime.
const SAMPLE_FRESH_S: i64 = 420;
/// Samples further apart than this break a continuous run (one sample a
/// minute; a few missed scheduler passes are tolerated).
const SAMPLE_GAP_S: i64 = 330;

/// A server row (list and dashboard).
pub(crate) struct ServerRow {
    pub id: String,
    pub name: String,
    pub host: String,
    pub country: String,
    pub enabled: bool,
    /// `online` | `offline` | `disabled` | `never` (CSS modifier).
    pub state: &'static str,
    pub state_label: &'static str,
    pub seen: String,
    pub sessions: usize,
    pub traffic: String,
    pub version: String,
    pub in_sync: bool,
    pub warnings: usize,
}

impl ServerRow {
    pub(crate) fn new(v: &ServerView, now: i64, _tz: i32) -> Self {
        let s = &v.server;
        let (state, state_label) = if !s.enabled {
            ("disabled", "Выключен")
        } else if s.last_seen.is_none() {
            ("never", "Ещё не подключался")
        } else if v.online {
            ("online", "В сети")
        } else {
            ("offline", "Не в сети")
        };
        Self {
            id: s.id.clone(),
            name: s.name.clone(),
            host: s.host.clone(),
            country: s.country.clone().unwrap_or_default(),
            enabled: s.enabled,
            state,
            state_label,
            seen: match s.last_seen {
                Some(t) => format!("отчёт {}", views::ago(now, t)),
                None => "отчётов не было".into(),
            },
            sessions: v.sessions,
            traffic: views::file_size(
                v.rx_bytes.saturating_add(v.tx_bytes).min(i64::MAX as u64) as i64
            ),
            version: s
                .info
                .as_ref()
                .map(|i| i.node_version.clone())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "—".into()),
            in_sync: s.in_sync,
            warnings: warnings(v, now).len(),
        }
    }
}

/// Problems worth the administrator's attention.
fn warnings(v: &ServerView, now: i64) -> Vec<String> {
    let s = &v.server;
    let mut w = Vec::new();
    if !s.enabled {
        w.push("Сервер выключен: узел получает пустой список устройств, в новые профили он не попадает.".to_string());
    } else if s.last_seen.is_none() {
        w.push("Узел ещё ни разу не отправил отчёт: проверьте токен узла и адрес control plane в /etc/nyqorix/node.toml.".to_string());
    } else if !v.online {
        let since = s.last_seen.map(|t| views::ago(now, t)).unwrap_or_default();
        w.push(format!(
            "Нет отчётов от узла ({since}): сервер выключен, недоступен по сети или служба nyqorix-node остановлена."
        ));
    }
    if s.enabled && s.last_seen.is_some() && !s.in_sync {
        w.push(format!(
            "Узел применил ревизию {} — не последнюю: изменения устройств ещё не дошли до сервера.",
            s.applied_revision
        ));
    }
    if let Some(h) = &s.health {
        w.extend(h.warnings.iter().cloned());
    }
    w
}

/// Node health values in Russian (unknown values as reported).
fn health_label(v: &str) -> String {
    match v {
        "ok" => "работает".into(),
        "managed" => "правила ставит узел".into(),
        "unmanaged" => "настраивается вручную".into(),
        "interface missing" => "интерфейс не найден".into(),
        other => other.to_string(),
    }
}

#[derive(Template)]
#[template(path = "admin/servers.html")]
struct ServersTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    rows: Vec<ServerRow>,
    error: String,
    form: AddForm,
    form_error: String,
}

#[derive(Deserialize, Default, Clone)]
pub(super) struct AddForm {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    host: String,
    #[serde(default)]
    country: String,
    /// Address of the control plane's node API as the new node sees it.
    #[serde(default)]
    control_url: String,
}

/// `GET /admin/servers`
pub(super) async fn list(State(app): State<AppState>, Admin(a): Admin) -> Response {
    render_list(&app, &a, AddForm::default(), StatusCode::OK, String::new()).await
}

async fn render_list(
    app: &AppState,
    a: &AdminCtx,
    form: AddForm,
    status: StatusCode,
    form_error: String,
) -> Response {
    let ctx = &a.ctx;
    let (rows, error) = match app.portal.list_servers().await {
        Ok(v) => (
            v.iter()
                .map(|s| ServerRow::new(s, ctx.now, ctx.tz()))
                .collect(),
            String::new(),
        ),
        Err(e) => (Vec::new(), e.user_message()),
    };
    let tpl = ServersTpl {
        ctx,
        a,
        rows,
        error,
        form,
        form_error,
    };
    crate::render::page_status(ctx, status, &tpl)
}

#[derive(Template)]
#[template(path = "admin/server_token.html")]
struct TokenTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    server_id: String,
    server_name: String,
    token: String,
    /// New server (install) or a rotated token (replace on the node).
    rotated: bool,
    commands: String,
}

/// Single-quoted for a POSIX shell.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The control plane address the node should use.
fn node_api_url(input: &str) -> String {
    let u = input.trim();
    if (u.starts_with("http://") || u.starts_with("https://"))
        && u.len() <= 200
        && !u.contains(['\'', '"', ' ', '#', '\\', '<', '>'])
    {
        u.trim_end_matches('/').to_string()
    } else {
        "http://АДРЕС_ГЛАВНОГО_СЕРВЕРА:7801".to_string()
    }
}

/// Commands for a new node (OPERATIONS.md §9): install without starting,
/// the token, the control plane address, start only the node.
pub(crate) fn install_commands(s: &NewServer, token: &str, control_url: &str) -> String {
    let mut install = format!(
        "sudo ./deploy/install.sh --no-start --server-id {} --server-name {} --public-host {}",
        sh_quote(&s.id),
        sh_quote(&s.name),
        sh_quote(&s.host)
    );
    if let Some(c) = &s.country {
        install.push_str(&format!(" --country {c}"));
    }
    format!(
        "# 1. На новом сервере, в каталоге распакованного релиза Nyqorix VPN:\n\
{install}\n\
\n\
# 2. Токен узла (строка начинается с пробела — так она не попадёт в историю bash):\n \
printf '%s\\n' {tok} | sudo tee /etc/nyqorix/node.token >/dev/null\n\
sudo chown nyqorix:nyqorix /etc/nyqorix/node.token && sudo chmod 600 /etc/nyqorix/node.token\n\
\n\
# 3. Узел подключается к главному control plane (API узлов доступен только по частной сети или туннелю):\n\
sudo sed -i 's#^url = \"http://127.0.0.1:7801\"#url = \"{url}\"#' /etc/nyqorix/node.toml\n\
sudo systemctl disable --now nyqorix-control\n\
sudo systemctl enable --now nyqorix-node\n\
\n\
# 4. Проверка: через минуту сервер появится «В сети» на этой странице.\n\
sudo journalctl -u nyqorix-node -n 30 --no-pager\n",
        tok = sh_quote(token),
        url = control_url,
    )
}

/// Commands after rotating a node token.
pub(crate) fn rotate_commands(token: &str) -> String {
    format!(
        "# На сервере узла (строка начинается с пробела — так она не попадёт в историю bash):\n \
printf '%s\\n' {} | sudo tee /etc/nyqorix/node.token >/dev/null\n\
sudo systemctl restart nyqorix-node\n",
        sh_quote(token)
    )
}

/// The software update of a node (same release archive as the others).
pub(crate) const UPDATE_COMMAND: &str =
    "sudo /opt/nyqorix/current/deploy/update.sh nyqorix-<версия>-x86_64.tar.gz";

/// `POST /admin/servers` — add a server; the response shows the token once.
pub(super) async fn add(
    State(app): State<AppState>,
    AdminForm(a, f): AdminForm<AddForm>,
) -> Response {
    let ctx = &a.ctx;
    let country = f.country.trim().to_uppercase();
    let server = NewServer {
        id: f.id.trim().to_string(),
        name: f.name.trim().to_string(),
        host: f.host.trim().to_string(),
        country: (!country.is_empty()).then_some(country),
    };
    match app.portal.add_server(a.user(), server.clone()).await {
        Ok(token) => {
            let commands = install_commands(&server, &token, &node_api_url(&f.control_url));
            let tpl = TokenTpl {
                ctx,
                a: &a,
                server_id: server.id.clone(),
                server_name: server.name.clone(),
                token,
                rotated: false,
                commands,
            };
            no_store(page(ctx, &tpl))
        }
        Err(e @ PortalError::InvalidInput(_)) => {
            // The form keeps the values; the error is shown above it.
            render_list(&app, &a, f, StatusCode::BAD_REQUEST, e.user_message()).await
        }
        Err(e) => redirect_error(ctx, "/admin/servers", &e),
    }
}

#[derive(Deserialize)]
pub(super) struct ActionForm {
    #[serde(default)]
    confirm: String,
}

async fn server_or_back(app: &AppState, a: &AdminCtx, id: &str) -> Result<ServerView, Response> {
    app.portal
        .server(id)
        .await
        .map_err(|e| redirect_error(&a.ctx, "/admin/servers", &e))
}

/// `POST /admin/servers/{id}/enable`
pub(super) async fn enable(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, _f): AdminForm<ActionForm>,
) -> Response {
    match app.portal.set_server_enabled(a.user(), &id, true).await {
        Ok(()) => redirect_flash(
            &a.ctx,
            &format!("/admin/servers/{id}"),
            FlashKind::Ok,
            "Сервер включён: узел получит список устройств, сервер снова попадёт в новые профили.",
        ),
        Err(e) => redirect_error(&a.ctx, "/admin/servers", &e),
    }
}

/// `POST /admin/servers/{id}/disable` (confirmation step first).
pub(super) async fn disable(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, f): AdminForm<ActionForm>,
) -> Response {
    let v = match server_or_back(&app, &a, &id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !confirmed(&f.confirm) {
        return confirm_page(
            &a,
            Confirm {
                title: format!("Выключить сервер «{}»?", v.server.name),
                lead: "Узел получит пустой список устройств — все клиенты этого сервера отключатся. Новые профили не будут включать этот сервер. Включить его можно в любой момент.".into(),
                facts: vec![
                    ("Сервер".into(), format!("{} ({})", v.server.name, v.server.id)),
                    ("Активных сессий".into(), v.sessions.to_string()),
                ],
                action: format!("/admin/servers/{}/disable", v.server.id),
                button: "Выключить сервер".into(),
                danger: true,
                back: format!("/admin/servers/{}", v.server.id),
                ..Default::default()
            },
        );
    }
    match app.portal.set_server_enabled(a.user(), &id, false).await {
        Ok(()) => redirect_flash(
            &a.ctx,
            &format!("/admin/servers/{id}"),
            FlashKind::Ok,
            "Сервер выключен.",
        ),
        Err(e) => redirect_error(&a.ctx, "/admin/servers", &e),
    }
}

/// `POST /admin/servers/{id}/rotate-token` (confirmation step first);
/// the new token is shown once.
pub(super) async fn rotate(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, f): AdminForm<ActionForm>,
) -> Response {
    let v = match server_or_back(&app, &a, &id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !confirmed(&f.confirm) {
        return confirm_page(
            &a,
            Confirm {
                title: format!("Выпустить новый токен для «{}»?", v.server.name),
                lead: "Старый токен узла сразу перестанет работать: узел не сможет получать устройства, пока вы не запишете новый токен на сервере. Новый токен будет показан один раз.".into(),
                facts: vec![("Сервер".into(), format!("{} ({})", v.server.name, v.server.id))],
                action: format!("/admin/servers/{}/rotate-token", v.server.id),
                button: "Выпустить новый токен".into(),
                danger: true,
                back: format!("/admin/servers/{}", v.server.id),
                ..Default::default()
            },
        );
    }
    match app.portal.rotate_server_token(a.user(), &id).await {
        Ok(token) => {
            let tpl = TokenTpl {
                ctx: &a.ctx,
                a: &a,
                server_id: v.server.id.clone(),
                server_name: v.server.name.clone(),
                commands: rotate_commands(&token),
                token,
                rotated: true,
            };
            no_store(page(&a.ctx, &tpl))
        }
        Err(e) => redirect_error(&a.ctx, "/admin/servers", &e),
    }
}

/// `POST /admin/servers/{id}/remove` (confirmation step first).
pub(super) async fn remove(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, f): AdminForm<ActionForm>,
) -> Response {
    let v = match server_or_back(&app, &a, &id).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !confirmed(&f.confirm) {
        return confirm_page(
            &a,
            Confirm {
                title: format!("Удалить сервер «{}»?", v.server.name),
                lead: "Сервер исчезнет из control plane и из новых профилей, его токен перестанет работать, история мониторинга будет удалена. Уже выданные профили продолжат содержать этот сервер, пока устройство не перевыпустят.".into(),
                facts: vec![
                    ("Сервер".into(), format!("{} ({})", v.server.name, v.server.id)),
                    ("Адрес".into(), v.server.host.clone()),
                    ("Активных сессий".into(), v.sessions.to_string()),
                ],
                action: format!("/admin/servers/{}/remove", v.server.id),
                button: "Удалить сервер".into(),
                danger: true,
                back: format!("/admin/servers/{}", v.server.id),
                ..Default::default()
            },
        );
    }
    match app.portal.remove_server(a.user(), &id).await {
        Ok(()) => redirect_flash(
            &a.ctx,
            "/admin/servers",
            FlashKind::Ok,
            &format!("Сервер «{}» удалён.", v.server.name),
        ),
        Err(e) => redirect_error(&a.ctx, "/admin/servers", &e),
    }
}

// ---------------------------------------------------------------- monitor --

#[derive(Deserialize)]
pub(super) struct RangeQuery {
    #[serde(default)]
    range: String,
}

/// How long the server has been continuously online (or offline), from
/// the samples of the portal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Uptime {
    /// Online since this sample time.
    Up(i64),
    /// Offline since this sample time.
    Down(i64),
    /// No fresh samples.
    Unknown,
}

pub(crate) fn uptime(samples: &[MetricPoint], now: i64) -> Uptime {
    let Some(last) = samples.last() else {
        return Uptime::Unknown;
    };
    if now - last.ts > SAMPLE_FRESH_S {
        return Uptime::Unknown;
    }
    let up = last.online > 0;
    let mut since = last.ts;
    for w in samples.windows(2).rev() {
        let (prev, cur) = (&w[0], &w[1]);
        if (prev.online > 0) != up || cur.ts - prev.ts > SAMPLE_GAP_S {
            break;
        }
        since = prev.ts;
    }
    if up {
        Uptime::Up(since)
    } else {
        Uptime::Down(since)
    }
}

/// Share of online samples, per mille.
pub(crate) fn availability_permille(samples: &[MetricPoint]) -> Option<i64> {
    if samples.is_empty() {
        return None;
    }
    let up = samples.iter().filter(|m| m.online > 0).count() as i64;
    Some(up * 1000 / samples.len() as i64)
}

struct SessionRow {
    server: String,
    server_id: String,
    device: String,
    device_id: String,
    user: Option<UserRef>,
    transport: &'static str,
    rx: String,
    tx: String,
    age: String,
    rtt: String,
    reported: String,
}

fn transport_label(t: &str) -> &'static str {
    match t {
        "wireguard" => "WireGuard",
        "nqx-quic" => "NQX · QUIC",
        "nqx-tls" => "NQX · TLS",
        _ => "другой",
    }
}

/// Session rows with device names and owners (one control plane call for
/// the devices, users looked up once each).
async fn session_rows(
    app: &AppState,
    sessions: &[CpSession],
    servers: &HashMap<String, String>,
    now: i64,
) -> Vec<SessionRow> {
    let devices: HashMap<String, CpDevice> = match app.portal.control().list_devices(None).await {
        Ok(v) => v.into_iter().map(|d| (d.id.clone(), d)).collect(),
        Err(e) => {
            tracing::warn!(error = %e, "sessions: device names unavailable");
            HashMap::new()
        }
    };
    let mut users: HashMap<i64, Option<UserRef>> = HashMap::new();
    let mut out = Vec::with_capacity(sessions.len());
    for s in sessions {
        let dev = devices.get(&s.device_id);
        let tg = dev
            .and_then(|d| d.owner.as_deref())
            .and_then(|o| o.strip_prefix("tg:"))
            .and_then(|t| t.parse::<i64>().ok());
        let user = match tg {
            Some(tg) => match users.get(&tg) {
                Some(u) => u.clone(),
                None => {
                    let u = app
                        .portal
                        .user_by_tg(tg)
                        .await
                        .ok()
                        .map(|u| UserRef::new(&u));
                    users.insert(tg, u.clone());
                    u
                }
            },
            None => None,
        };
        let device = dev
            .map(|d| match (tg, d.name.split_once(':')) {
                (Some(t), Some((p, rest))) if p == t.to_string() => rest.to_string(),
                _ => d.name.clone(),
            })
            .unwrap_or_else(|| "неизвестное устройство".into());
        out.push(SessionRow {
            server: servers
                .get(&s.server_id)
                .cloned()
                .unwrap_or_else(|| s.server_id.clone()),
            server_id: s.server_id.clone(),
            device,
            device_id: s.device_id.clone(),
            user,
            transport: transport_label(&s.transport),
            rx: views::file_size(s.rx_bytes.min(i64::MAX as u64) as i64),
            tx: views::file_size(s.tx_bytes.min(i64::MAX as u64) as i64),
            age: views::duration(s.age_s.min(i64::MAX as u64) as i64),
            rtt: s
                .rtt_ms
                .map(|r| format!("{r}\u{a0}мс"))
                .unwrap_or_else(|| "—".into()),
            reported: if s.reported_at > 0 {
                views::ago(now, s.reported_at)
            } else {
                "—".into()
            },
        });
    }
    out.sort_by(|a, b| (&a.server, &a.device).cmp(&(&b.server, &b.device)));
    out
}

#[derive(Template)]
#[template(path = "admin/server.html")]
struct MonitorTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    s: ServerRow,
    week: bool,
    uptime_label: &'static str,
    uptime: String,
    availability: String,
    samples: usize,
    rx_now: String,
    tx_now: String,
    created: String,
    last_seen: String,
    revision: u64,
    facts: Vec<(&'static str, String)>,
    health: Vec<(&'static str, String)>,
    warnings: Vec<String>,
    sessions_chart: String,
    traffic_chart: String,
    online_chart: String,
    sessions: Vec<SessionRow>,
    update_command: &'static str,
}

/// `GET /admin/servers/{id}?range=24h|7d`
pub(super) async fn monitor(
    State(app): State<AppState>,
    Admin(a): Admin,
    Path(id): Path<String>,
    Query(q): Query<RangeQuery>,
) -> Response {
    let ctx = &a.ctx;
    let p = &app.portal;
    let v = match p.server(&id).await {
        Ok(v) => v,
        Err(PortalError::NotFound) => {
            return error_page(
                ctx,
                StatusCode::NOT_FOUND,
                "Сервер не найден",
                "Такого сервера нет в control plane. Возможно, его удалили.",
            )
        }
        Err(e) => return portal_error_page(ctx, &e),
    };
    let now = ctx.now;
    let tz = ctx.tz();
    let week = q.range == "7d";
    let (span, step) = if week { (7 * DAY, 3600) } else { (DAY, 600) };
    let end = now - now.rem_euclid(step) + step;
    let start = end - span;
    let samples = p.server_series(&id, start).await.unwrap_or_default();
    let week_samples = if week {
        samples.clone()
    } else {
        p.server_series(&id, now - 7 * DAY)
            .await
            .unwrap_or_default()
    };

    let pts = |f: fn(&MetricPoint) -> i64| -> Vec<(i64, i64)> {
        samples.iter().map(|m| (m.ts, f(m))).collect()
    };
    let chart = |cid: &str, title: &str, kind: Kind, unit: Unit, series: Vec<Series>| Chart {
        id: cid.into(),
        title: title.into(),
        kind,
        unit,
        start,
        end,
        tz,
        daily: false,
        series,
    };
    let period = if week { "7 дней" } else { "24 часа" };
    let sessions_chart = chart(
        "srv-ses",
        &format!("Сессии на сервере за {period}"),
        Kind::Line,
        Unit::Count,
        vec![Series {
            name: "Сессии".into(),
            points: buckets(
                &pts(|m| m.sessions),
                start,
                end,
                step,
                if week { Agg::Max } else { Agg::Avg },
            ),
        }],
    );
    let traffic_chart = chart(
        "srv-traffic",
        &format!("Трафик сессий за {period}"),
        Kind::Line,
        Unit::Bytes,
        vec![
            Series {
                name: "Приём (от клиентов)".into(),
                points: buckets(
                    &positive_deltas(&pts(|m| m.rx_bytes)),
                    start,
                    end,
                    step,
                    Agg::Sum,
                ),
            },
            Series {
                name: "Передача (клиентам)".into(),
                points: buckets(
                    &positive_deltas(&pts(|m| m.tx_bytes)),
                    start,
                    end,
                    step,
                    Agg::Sum,
                ),
            },
        ],
    );
    let online_chart = chart(
        "srv-online",
        &format!("Доступность узла за {period}"),
        Kind::Line,
        Unit::Percent,
        vec![Series {
            name: "Доступность".into(),
            points: buckets(&pts(|m| m.online.min(1) * 100), start, end, step, Agg::Avg),
        }],
    );

    let (uptime_label, uptime_text) = match uptime(&week_samples, now) {
        Uptime::Up(since) => ("В сети без перерыва", views::duration(now - since)),
        Uptime::Down(since) => ("Не в сети", views::duration(now - since)),
        Uptime::Unknown => ("Аптайм", "нет свежих замеров".to_string()),
    };
    let availability = availability_permille(&samples)
        .map(|pm| {
            if pm % 10 == 0 {
                format!("{}\u{a0}%", pm / 10)
            } else {
                format!("{},{}\u{a0}%", pm / 10, pm % 10)
            }
        })
        .unwrap_or_else(|| "—".into());

    let s = &v.server;
    let mut facts: Vec<(&'static str, String)> = vec![
        ("Код", s.id.clone()),
        ("Адрес", s.host.clone()),
        ("Страна", s.country.clone().unwrap_or_else(|| "—".into())),
    ];
    let mut health = Vec::new();
    if let Some(i) = &s.info {
        if let Some(p) = i.wg_port {
            let mut ports = p.to_string();
            for alt in &i.wg_alt_ports {
                ports.push_str(&format!(", {alt}"));
            }
            facts.push(("WireGuard, UDP", ports));
        }
        let nqx: Vec<String> = [
            i.nqx_quic_port.map(|p| format!("QUIC {p}")),
            i.nqx_tls_port.map(|p| format!("TLS {p}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !nqx.is_empty() {
            facts.push(("NQX", nqx.join(" · ")));
        }
        if !i.public_ips.is_empty() {
            facts.push((
                "Внешние IP",
                i.public_ips
                    .iter()
                    .map(|ip| ip.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
        facts.push((
            "Протокол NQX",
            format!("ревизии {}–{}", i.nqx_revision_min, i.nqx_revision_max),
        ));
    }
    if let Some(h) = &s.health {
        for (k, val) in [
            ("WireGuard", &h.wireguard),
            ("NQX", &h.nqx),
            ("Межсетевой экран", &h.firewall),
        ] {
            if let Some(val) = val {
                health.push((k, health_label(val)));
            }
        }
    }
    let all_sessions = p.list_sessions().await.unwrap_or_default();
    let mine: Vec<CpSession> = all_sessions
        .into_iter()
        .filter(|x| x.server_id == s.id)
        .collect();
    let names = HashMap::from([(s.id.clone(), s.name.clone())]);
    let sessions = session_rows(&app, &mine, &names, now).await;
    let tpl = MonitorTpl {
        ctx,
        a: &a,
        week,
        uptime_label,
        uptime: uptime_text,
        availability,
        samples: samples.len(),
        rx_now: views::file_size(v.rx_bytes.min(i64::MAX as u64) as i64),
        tx_now: views::file_size(v.tx_bytes.min(i64::MAX as u64) as i64),
        created: if s.created_at > 0 {
            views::date(s.created_at, tz)
        } else {
            "—".into()
        },
        last_seen: s
            .last_seen
            .map(|t| format!("{} ({})", views::datetime(t, tz), views::ago(now, t)))
            .unwrap_or_else(|| "отчётов не было".into()),
        revision: s.applied_revision,
        facts,
        health,
        warnings: warnings(&v, now),
        sessions_chart: sessions_chart.html(),
        traffic_chart: traffic_chart.html(),
        online_chart: online_chart.html(),
        sessions,
        update_command: UPDATE_COMMAND,
        s: ServerRow::new(&v, now, tz),
    };
    page(ctx, &tpl)
}

#[derive(Template)]
#[template(path = "admin/sessions.html")]
struct SessionsTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    rows: Vec<SessionRow>,
    error: String,
    servers: usize,
}

/// `GET /admin/sessions`
pub(super) async fn sessions(State(app): State<AppState>, Admin(a): Admin) -> Response {
    let ctx = &a.ctx;
    let p = &app.portal;
    let (sessions, error) = match p.list_sessions().await {
        Ok(s) => (s, String::new()),
        Err(e) => (Vec::new(), e.user_message()),
    };
    let names: HashMap<String, String> = p
        .list_servers()
        .await
        .map(|v| {
            v.into_iter()
                .map(|s| (s.server.id.clone(), s.server.name))
                .collect()
        })
        .unwrap_or_default();
    let rows = session_rows(&app, &sessions, &names, ctx.now).await;
    let servers = {
        let mut ids: Vec<&str> = sessions.iter().map(|s| s.server_id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.len()
    };
    let tpl = SessionsTpl {
        ctx,
        a: &a,
        rows,
        error,
        servers,
    };
    page(ctx, &tpl)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp(ts: i64, online: i64) -> MetricPoint {
        MetricPoint {
            ts,
            online,
            sessions: 0,
            rx_bytes: 0,
            tx_bytes: 0,
        }
    }

    #[test]
    fn uptime_from_samples() {
        let now = 10_000;
        assert_eq!(uptime(&[], now), Uptime::Unknown);
        assert_eq!(uptime(&[mp(1000, 1)], now), Uptime::Unknown, "stale");
        let s = vec![
            mp(9700, 1),
            mp(9760, 0),
            mp(9820, 1),
            mp(9880, 1),
            mp(9940, 1),
        ];
        assert_eq!(uptime(&s, now), Uptime::Up(9820));
        let s = vec![mp(9700, 1), mp(9760, 1), mp(9820, 0), mp(9880, 0)];
        assert_eq!(uptime(&s, now), Uptime::Down(9820));
        // A gap in the samples ends the run.
        let s = vec![mp(9000, 1), mp(9880, 1), mp(9940, 1)];
        assert_eq!(uptime(&s, now), Uptime::Up(9880));
        assert_eq!(
            availability_permille(&[mp(1, 1), mp(2, 0), mp(3, 1)]),
            Some(666)
        );
        assert_eq!(availability_permille(&[]), None);
    }

    #[test]
    fn node_commands() {
        let s = NewServer {
            id: "ams-1".into(),
            name: "Amsterdam 'A'".into(),
            host: "198.51.100.20".into(),
            country: Some("NL".into()),
        };
        let c = install_commands(&s, "tok123", &node_api_url("http://10.0.0.1:7801/"));
        assert!(c.contains("--server-id 'ams-1' --server-name 'Amsterdam '\\''A'\\''' --public-host '198.51.100.20' --country NL"));
        assert!(c.contains("\n printf '%s\\n' 'tok123' | sudo tee /etc/nyqorix/node.token"));
        assert!(c.contains("url = \"http://10.0.0.1:7801\"#"));
        assert!(c.contains("systemctl disable --now nyqorix-control"));
        assert_eq!(
            node_api_url("javascript:alert(1)"),
            "http://АДРЕС_ГЛАВНОГО_СЕРВЕРА:7801"
        );
        assert_eq!(
            node_api_url("http://x'y"),
            "http://АДРЕС_ГЛАВНОГО_СЕРВЕРА:7801"
        );
        assert!(rotate_commands("t0k").contains("'t0k' | sudo tee /etc/nyqorix/node.token"));
    }
}
