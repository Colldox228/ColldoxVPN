//! `/cabinet/devices`: list, add, reissue, rename, delete.
//!
//! The profile (private keys) exists only in the response to add / reissue:
//! a page with the QR code (inline SVG), the import link and the files as
//! `data:` links, sent with `Cache-Control: no-store`. It is never stored,
//! logged or shown again — a lost profile is replaced by reissuing.

use askama::Template;
use axum::extract::{Path, State};
use axum::response::Response;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use nyqorix_portal_core::domain::{DeviceView, IssuedDevice, Platform};
use nyqorix_portal_core::{qr, AppState};
use serde::Deserialize;

use crate::ctx::{Ctx, FlashKind, Lk, LkForm};
use crate::render::{no_store, page, portal_error_page, redirect_error, redirect_flash};
use crate::views;

/// A device row.
#[derive(Debug, Clone)]
pub(crate) struct DeviceVm {
    pub id: String,
    pub name: String,
    pub platform: &'static str,
    pub platform_label: &'static str,
    pub created: String,
    pub last_profile: String,
    pub suspended: bool,
}

impl DeviceVm {
    pub(crate) fn new(d: &DeviceView, tz: i32) -> Self {
        Self {
            id: d.id.clone(),
            name: d.name.clone(),
            platform: d.platform.as_str(),
            platform_label: d.platform.label(),
            created: views::date(d.created_at, tz),
            last_profile: views::date(d.last_profile_at, tz),
            suspended: d.suspended,
        }
    }

    pub(crate) fn is_wireguard(&self) -> bool {
        self.platform == Platform::Wireguard.as_str()
    }
}

#[derive(Template)]
#[template(path = "lk/devices.html")]
struct DevicesTpl<'a> {
    ctx: &'a Ctx,
    devices: Vec<DeviceVm>,
    count: usize,
    limit: u32,
    has_sub: bool,
    suspended: bool,
    can_add: bool,
    default_name: String,
}

/// `GET /cabinet/devices`
pub(crate) async fn show(State(app): State<AppState>, Lk(ctx): Lk) -> Response {
    let ov = match app.portal.account_overview(ctx.user().id).await {
        Ok(o) => o,
        Err(e) => return portal_error_page(&ctx, &e),
    };
    let tz = ctx.tz();
    let active = ov.subscription.as_ref().filter(|s| s.active);
    let limit = active.map(|s| s.devices_limit).unwrap_or(0);
    let count = ov.devices.len();
    let tpl = DevicesTpl {
        ctx: &ctx,
        devices: ov.devices.iter().map(|d| DeviceVm::new(d, tz)).collect(),
        count,
        limit,
        has_sub: active.is_some(),
        suspended: ov
            .subscription
            .as_ref()
            .is_some_and(|s| s.devices_suspended),
        can_add: active.is_some() && (count as u32) < limit,
        default_name: format!("Устройство {}", count + 1),
    };
    page(&ctx, &tpl)
}

#[derive(Template)]
#[template(path = "lk/profile.html")]
struct ProfileTpl<'a> {
    ctx: &'a Ctx,
    name: String,
    wireguard: bool,
    platform_label: &'static str,
    reissued: bool,
    /// `nyqorix://import/…`
    link: String,
    /// Inline SVG from the core (no user text inside except the escaped
    /// title); empty when the profile is too long for a QR code.
    qr_svg: String,
    file_name: String,
    file_href: String,
    conf_name: String,
    conf_href: String,
    conf_text: String,
}

fn data_url(mime: &str, content: &str) -> String {
    format!("data:{mime};base64,{}", STANDARD.encode(content.as_bytes()))
}

/// The one-time profile page (`no-store`).
fn profile_page(ctx: &Ctx, issued: &IssuedDevice, reissued: bool) -> Response {
    let wireguard = issued.device.platform == Platform::Wireguard;
    let conf = issued.wireguard_conf.clone().unwrap_or_default();
    let (qr_text, qr_title) = if wireguard && !conf.is_empty() {
        (conf.as_str(), "QR-код конфигурации WireGuard")
    } else {
        (issued.link.as_str(), "QR-код профиля Nyqorix VPN")
    };
    let qr_svg = qr::svg(qr_text, qr_title).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "profile QR code not generated");
        String::new()
    });
    let tpl = ProfileTpl {
        ctx,
        name: issued.device.name.clone(),
        wireguard,
        platform_label: issued.device.platform.label(),
        reissued,
        link: issued.link.clone(),
        qr_svg,
        file_name: issued.profile_filename(),
        file_href: data_url("application/octet-stream", &issued.profile_json),
        conf_name: if conf.is_empty() {
            String::new()
        } else {
            issued.wireguard_filename()
        },
        conf_href: if conf.is_empty() {
            String::new()
        } else {
            data_url("text/plain;charset=utf-8", &conf)
        },
        conf_text: conf,
    };
    no_store(page(ctx, &tpl))
}

#[derive(Deserialize)]
pub(crate) struct AddForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    platform: String,
}

/// `POST /cabinet/devices/add` (name, platform = nyqorix | wireguard)
pub(crate) async fn add(State(app): State<AppState>, LkForm(ctx, f): LkForm<AddForm>) -> Response {
    let back = "/cabinet/devices";
    let Some(platform) = Platform::parse(f.platform.trim()) else {
        return redirect_flash(
            &ctx,
            back,
            FlashKind::Err,
            "Выберите приложение для устройства.",
        );
    };
    let name = f.name.trim();
    if name.chars().count() > 32 || name.chars().any(char::is_control) {
        return redirect_flash(
            &ctx,
            back,
            FlashKind::Err,
            "Имя устройства: до 32 символов, в одну строку.",
        );
    }
    match app.portal.add_device(ctx.user().id, name, platform).await {
        Ok(issued) => {
            tracing::info!(user_id = ctx.user().id, device = %issued.device.id, "device added on the site");
            profile_page(&ctx, &issued, false)
        }
        Err(e) => redirect_error(&ctx, back, &e),
    }
}

#[derive(Deserialize)]
pub(crate) struct Empty {}

/// `POST /cabinet/devices/{id}/reissue`
pub(crate) async fn reissue(
    State(app): State<AppState>,
    Path(id): Path<String>,
    LkForm(ctx, _): LkForm<Empty>,
) -> Response {
    match app.portal.reissue_device(ctx.user().id, &id).await {
        Ok(issued) => {
            tracing::info!(user_id = ctx.user().id, device = %issued.device.id, "device reissued on the site");
            profile_page(&ctx, &issued, true)
        }
        Err(e) => redirect_error(&ctx, "/cabinet/devices", &e),
    }
}

#[derive(Deserialize)]
pub(crate) struct RenameForm {
    #[serde(default)]
    name: String,
}

/// `POST /cabinet/devices/{id}/rename` (name)
pub(crate) async fn rename(
    State(app): State<AppState>,
    Path(id): Path<String>,
    LkForm(ctx, f): LkForm<RenameForm>,
) -> Response {
    match app.portal.rename_device(ctx.user().id, &id, &f.name).await {
        Ok(()) => redirect_flash(
            &ctx,
            "/cabinet/devices",
            FlashKind::Ok,
            "Имя устройства изменено.",
        ),
        Err(e) => redirect_error(&ctx, "/cabinet/devices", &e),
    }
}

/// `POST /cabinet/devices/{id}/delete`
pub(crate) async fn delete(
    State(app): State<AppState>,
    Path(id): Path<String>,
    LkForm(ctx, _): LkForm<Empty>,
) -> Response {
    match app.portal.delete_device(ctx.user().id, &id).await {
        Ok(()) => redirect_flash(
            &ctx,
            "/cabinet/devices",
            FlashKind::Ok,
            "Устройство удалено, его профиль больше не работает.",
        ),
        Err(e) => redirect_error(&ctx, "/cabinet/devices", &e),
    }
}
