//! Public pages: the landing page, the download page and the APK, health.

use std::path::PathBuf;

use askama::Template;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, LOCATION,
};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use nyqorix_portal_core::domain::users::parse_ref_param;
use nyqorix_portal_core::AppState;
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use crate::cookies;
use crate::ctx::Ctx;
use crate::render::{error_page, page};
use crate::views::{self, PlanVm};

#[derive(Template)]
#[template(path = "public/index.html")]
struct IndexTpl<'a> {
    ctx: &'a Ctx,
    plans: Vec<PlanVm>,
    trial_days: u32,
    trial_label: String,
    max_devices: u32,
    cryptobot: bool,
    app_available: bool,
}

#[derive(Deserialize)]
pub(crate) struct IndexQuery {
    #[serde(rename = "ref")]
    referral: Option<String>,
}

/// `GET /` — `?ref=<code>` is remembered in the `nq_ref` cookie (30 days)
/// and applied when a new user signs in through the widget.
pub(crate) async fn index(
    State(app): State<AppState>,
    ctx: Ctx,
    Query(q): Query<IndexQuery>,
) -> Response {
    let plans = app.portal.active_plans().await.unwrap_or_else(|e| {
        tracing::warn!(code = e.code(), error = %e, "plans unavailable");
        vec![]
    });
    let s = &ctx.settings;
    let tpl = IndexTpl {
        ctx: &ctx,
        max_devices: plans.iter().map(|p| p.devices).max().unwrap_or(0),
        plans: views::plan_cards(&plans),
        trial_days: s.trial_days,
        trial_label: views::days(s.trial_days as i64),
        cryptobot: app.cryptobot.is_some(),
        app_available: !s.app_file.is_empty() || !s.app_external_url.is_empty(),
    };
    let mut resp = page(&ctx, &tpl);
    if let Some(code) = q.referral.as_deref().and_then(parse_ref_param) {
        cookies::add(
            &mut resp,
            cookies::build(cookies::REF, code, cookies::REF_MAX_AGE_S, ctx.secure),
        );
    }
    resp
}

/// Official WireGuard apps (links, not resources: CSP is not involved).
pub(crate) struct WgApp {
    pub platform: &'static str,
    pub store: &'static str,
    pub url: &'static str,
}

pub(crate) const WIREGUARD_APPS: [WgApp; 5] = [
    WgApp {
        platform: "iPhone и iPad",
        store: "App Store",
        url: "https://apps.apple.com/app/wireguard/id1441195209",
    },
    WgApp {
        platform: "macOS",
        store: "Mac App Store",
        url: "https://apps.apple.com/app/wireguard/id1451685025",
    },
    WgApp {
        platform: "Windows",
        store: "wireguard.com",
        url: "https://download.wireguard.com/windows-client/wireguard-installer.exe",
    },
    WgApp {
        platform: "Android",
        store: "Google Play",
        url: "https://play.google.com/store/apps/details?id=com.wireguard.android",
    },
    WgApp {
        platform: "Linux",
        store: "wireguard.com/install",
        url: "https://www.wireguard.com/install/",
    },
];

#[derive(Template)]
#[template(path = "public/download.html")]
struct DownloadTpl<'a> {
    ctx: &'a Ctx,
    available: bool,
    external: bool,
    version: String,
    size: String,
    sha256: String,
    changelog: Vec<String>,
    wg_apps: &'a [WgApp],
}

fn apk_path(app: &AppState, file: &str) -> Option<PathBuf> {
    let ok = !file.is_empty()
        && !file.starts_with('.')
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    ok.then(|| app.config.data_dir.join("downloads").join(file))
}

async fn apk_file(app: &AppState, file: &str) -> Option<(PathBuf, u64)> {
    let path = apk_path(app, file)?;
    let meta = tokio::fs::metadata(&path).await.ok()?;
    meta.is_file().then_some((path, meta.len()))
}

/// `GET /download`
pub(crate) async fn download(State(app): State<AppState>, ctx: Ctx) -> Response {
    let s = &ctx.settings;
    let local = apk_file(&app, &s.app_file).await;
    let external = local.is_none() && !s.app_external_url.is_empty();
    let size = match (&local, s.app_size) {
        (_, n) if n > 0 => views::file_size(n),
        (Some((_, n)), _) => views::file_size(*n as i64),
        _ => String::new(),
    };
    let tpl = DownloadTpl {
        ctx: &ctx,
        available: local.is_some() || external,
        external,
        version: s.app_version.clone(),
        size,
        sha256: s.app_sha256.clone(),
        changelog: s
            .app_changelog
            .lines()
            .map(|l| {
                l.trim()
                    .trim_start_matches(['-', '*', '•'])
                    .trim()
                    .to_string()
            })
            .filter(|l| !l.is_empty())
            .take(20)
            .collect(),
        wg_apps: &WIREGUARD_APPS,
    };
    page(&ctx, &tpl)
}

/// `GET /download/nyqorix.apk` — the uploaded APK as an attachment, or a
/// redirect to `app_external_url`.
pub(crate) async fn apk(State(app): State<AppState>, ctx: Ctx) -> Response {
    let s = &ctx.settings;
    if let Some((path, len)) = apk_file(&app, &s.app_file).await {
        let file = match tokio::fs::File::open(&path).await {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(error = %e, "APK unreadable");
                return error_page(
                    &ctx,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Файл недоступен",
                    "Не удалось открыть файл приложения. Попробуйте позже.",
                );
            }
        };
        let stream = futures::stream::unfold(file, |mut f| async move {
            let mut buf = vec![0u8; 64 * 1024];
            match f.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<_, std::io::Error>(buf), f))
                }
                Err(e) => Some((Err(e), f)),
            }
        });
        let version: String = s
            .app_version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect();
        let name = if version.is_empty() {
            "nyqorix-vpn.apk".to_string()
        } else {
            format!("nyqorix-vpn-{version}.apk")
        };
        let mut resp = Body::from_stream(stream).into_response();
        let h = resp.headers_mut();
        h.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/vnd.android.package-archive"),
        );
        if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
            h.insert(CONTENT_DISPOSITION, v);
        }
        if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
            h.insert(CONTENT_LENGTH, v);
        }
        h.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        return resp;
    }
    if !s.app_external_url.is_empty() {
        if let Ok(v) = HeaderValue::from_str(&s.app_external_url) {
            let mut resp = StatusCode::FOUND.into_response();
            resp.headers_mut().insert(LOCATION, v);
            return resp;
        }
    }
    error_page(
        &ctx,
        StatusCode::NOT_FOUND,
        "Приложение пока недоступно",
        "Файл приложения ещё не загружен. Загляните позже или напишите в поддержку.",
    )
}

/// `GET /healthz` — `{"status":"ok"}` when the database answers.
pub(crate) async fn healthz(State(app): State<AppState>) -> Response {
    match app.portal.kv_get("healthz").await {
        Ok(_) => Json(serde_json::json!({"status": "ok"})).into_response(),
        Err(e) => {
            tracing::error!(code = e.code(), error = %e, "health check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"status": "error"})),
            )
                .into_response()
        }
    }
}
