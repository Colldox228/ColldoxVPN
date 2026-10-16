//! Devices (design §6 «Устройства»).
//!
//! The control plane owns the keys: the portal keeps only id, name and
//! platform. A profile (private keys) exists only in the [`IssuedDevice`]
//! returned by [`Portal::add_device`] / [`Portal::reissue_device`]; it is
//! shown once and never stored or logged.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::billing::{load_sub, SUSPEND_REASON_ADMIN};
use super::plans::load_plan;
use super::users::{require_user, User};
use super::{admin_actor, Portal, PortalError, PortalResult};
use crate::control::{ControlError, CpDevice, CpIssued};
use crate::db::DbResult;
use crate::util::{clean_text, truncate_bytes, truncate_chars};

/// Longest device name (characters).
pub const MAX_DEVICE_NAME: usize = 32;
/// Longest device name the control plane accepts (bytes).
pub const CP_NAME_MAX_BYTES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    /// The Nyqorix VPN app (Android).
    Nyqorix,
    /// The official WireGuard app (iPhone, iPad, Windows, macOS, Linux,
    /// Android).
    Wireguard,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Nyqorix => "nyqorix",
            Platform::Wireguard => "wireguard",
        }
    }

    /// Accepts `nyqorix`, `wireguard` and the callback short form `wg`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "nyqorix" => Some(Platform::Nyqorix),
            "wireguard" | "wg" => Some(Platform::Wireguard),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Platform::Nyqorix => "Приложение Nyqorix VPN",
            Platform::Wireguard => "WireGuard",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub platform: Platform,
    pub created_at: i64,
    pub last_profile_at: i64,
    /// No access now (subscription expired or account blocked).
    pub suspended: bool,
}

/// A freshly issued profile. Contains private keys: show once, never
/// store; `Debug` hides it.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct IssuedDevice {
    pub device: DeviceView,
    /// `nyqorix://import/…`
    pub link: String,
    /// The profile file (`.nyqorix`), pretty JSON.
    pub profile_json: String,
    /// wg-quick configuration (`.conf`) for the WireGuard platform.
    pub wireguard_conf: Option<String>,
}

impl std::fmt::Debug for IssuedDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedDevice")
            .field("device", &self.device)
            .field("link", &"<redacted>")
            .field("profile_json", &"<redacted>")
            .field(
                "wireguard_conf",
                &self.wireguard_conf.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl IssuedDevice {
    /// `nyqorix-<имя>.nyqorix`
    pub fn profile_filename(&self) -> String {
        profile_filename(&self.device.name)
    }

    /// `nyqorix-<name>.conf` (Latin, ≤ 15 characters before `.conf`, as
    /// WireGuard apps use the file name as the tunnel name).
    pub fn wireguard_filename(&self) -> String {
        wireguard_filename(&self.device.name)
    }
}

/// `nyqorix-<имя>.nyqorix` with path separators and control characters
/// replaced.
pub fn profile_filename(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    format!(
        "nyqorix-{}.nyqorix",
        truncate_chars(safe.trim(), MAX_DEVICE_NAME)
    )
}

fn translit(c: char) -> &'static str {
    match c.to_lowercase().next().unwrap_or(c) {
        'а' => "a",
        'б' => "b",
        'в' => "v",
        'г' => "g",
        'д' => "d",
        'е' | 'ё' | 'э' => "e",
        'ж' => "zh",
        'з' => "z",
        'и' | 'й' => "i",
        'к' => "k",
        'л' => "l",
        'м' => "m",
        'н' => "n",
        'о' => "o",
        'п' => "p",
        'р' => "r",
        'с' => "s",
        'т' => "t",
        'у' => "u",
        'ф' => "f",
        'х' => "h",
        'ц' => "c",
        'ч' => "ch",
        'ш' => "sh",
        'щ' => "sch",
        'ы' => "y",
        'ю' => "yu",
        'я' => "ya",
        'ъ' | 'ь' => "",
        _ => "_",
    }
}

/// `nyqorix-<name>.conf`: transliterated, `[A-Za-z0-9_=+.-]`, at most 15
/// characters before `.conf` (Linux interface name limit).
pub fn wireguard_filename(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '=' | '+' | '.' | '-') {
            s.push(c);
        } else {
            let t = translit(c);
            let t = if c.is_uppercase() && !t.is_empty() && t != "_" {
                let mut u = t.to_string();
                u[..1].make_ascii_uppercase();
                u
            } else {
                t.to_string()
            };
            s.push_str(&t);
        }
    }
    let s = s.trim_matches('_').to_string();
    let base = if s.is_empty() {
        "nyqorix".to_string()
    } else {
        truncate_chars(&format!("nyqorix-{s}"), 15)
    };
    format!("{}.conf", base.trim_end_matches(['-', '_', '.']))
}

pub(crate) fn load_devices(
    c: &Connection,
    user_id: i64,
    suspended: bool,
) -> DbResult<Vec<DeviceView>> {
    let mut st = c.prepare(
        "SELECT id, name, platform, created_at, last_profile_at FROM devices
         WHERE user_id = ?1 ORDER BY created_at, id",
    )?;
    let v = st
        .query_map(params![user_id], |r| {
            let p: String = r.get(2)?;
            Ok(DeviceView {
                id: r.get(0)?,
                name: r.get(1)?,
                platform: Platform::parse(&p).unwrap_or(Platform::Nyqorix),
                created_at: r.get(3)?,
                last_profile_at: r.get(4)?,
                suspended,
            })
        })?
        .collect::<DbResult<Vec<_>>>()?;
    Ok(v)
}

/// `(device, owner user id)` by id.
fn load_device(c: &Connection, device_id: &str) -> DbResult<Option<(DeviceView, i64)>> {
    c.query_row(
        "SELECT id, name, platform, created_at, last_profile_at, user_id FROM devices WHERE id = ?1",
        params![device_id],
        |r| {
            let p: String = r.get(2)?;
            Ok((
                DeviceView {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    platform: Platform::parse(&p).unwrap_or(Platform::Nyqorix),
                    created_at: r.get(3)?,
                    last_profile_at: r.get(4)?,
                    suspended: false,
                },
                r.get(5)?,
            ))
        },
    )
    .optional()
}

/// A device owned by `user_id`, or `NotFound` (also for other users'
/// devices, so ids cannot be probed).
fn owned_device(c: &Connection, user_id: i64, device_id: &str) -> PortalResult<DeviceView> {
    match load_device(c, device_id)? {
        Some((d, owner)) if owner == user_id => Ok(d),
        _ => Err(PortalError::NotFound),
    }
}

/// Builds the one-time response from the control plane's answer.
fn issue(issued: CpIssued, device: DeviceView, platform: Platform) -> PortalResult<IssuedDevice> {
    let wireguard_conf = match platform {
        Platform::Nyqorix => None,
        Platform::Wireguard => {
            let server = issued
                .profile
                .servers
                .iter()
                .find(|s| s.wg.is_some())
                .ok_or_else(|| {
                    PortalError::Control("no server offers WireGuard for this profile".into())
                })?;
            Some(
                nyqorix_common::profile::wireguard_config(&issued.profile, &server.id)
                    .map_err(|e| PortalError::Internal(format!("wireguard config: {e}")))?,
            )
        }
    };
    Ok(IssuedDevice {
        device,
        link: issued.link,
        profile_json: issued.profile.to_json_pretty(),
        wireguard_conf,
    })
}

fn map_device_error(e: ControlError) -> PortalError {
    if e.is_not_found() {
        PortalError::NotFound
    } else if e.is_conflict() {
        PortalError::invalid("Устройство отозвано — действие недоступно")
    } else {
        e.into()
    }
}

impl Portal {
    pub async fn list_devices(&self, user_id: i64) -> PortalResult<Vec<DeviceView>> {
        self.db().with(|c| {
            let Some(user) = super::users::load_user(c, user_id)? else {
                return Ok(Err(PortalError::NotFound));
            };
            let suspended =
                user.blocked || load_sub(c, user_id)?.is_some_and(|s| s.devices_suspended);
            Ok(Ok(load_devices(c, user_id, suspended)?))
        })?
    }

    pub async fn device(&self, user_id: i64, device_id: &str) -> PortalResult<DeviceView> {
        self.db()
            .with(|c| Ok(owned_device(c, user_id, device_id)))?
    }

    /// Adds a device: needs an active subscription (trial included) and a
    /// free slot of the plan. Empty `name` → «Устройство N».
    pub async fn add_device(
        &self,
        user_id: i64,
        name: &str,
        platform: Platform,
    ) -> PortalResult<IssuedDevice> {
        let _g = self.locks.lock(user_id).await;
        let now = self.now();
        let (user, name) = self.db().with(|c| {
            Ok((|| -> PortalResult<(User, String)> {
                let user = require_user(c, user_id)?;
                if user.blocked {
                    return Err(PortalError::Blocked);
                }
                let sub = load_sub(c, user_id)?
                    .filter(|s| s.expires_at > now)
                    .ok_or(PortalError::NoActiveSubscription)?;
                let limit = load_plan(c, &sub.plan_id)?.map(|p| p.devices).unwrap_or(0);
                let existing = load_devices(c, user_id, false)?;
                if existing.len() as u32 >= limit {
                    return Err(PortalError::DeviceLimit { limit });
                }
                let name = if name.trim().is_empty() {
                    let mut n = existing.len() + 1;
                    loop {
                        let candidate = format!("Устройство {n}");
                        if !existing.iter().any(|d| d.name == candidate) {
                            break candidate;
                        }
                        n += 1;
                    }
                } else {
                    clean_text(name, MAX_DEVICE_NAME).ok_or_else(|| {
                        PortalError::invalid("Имя устройства: от 1 до 32 символов, в одну строку")
                    })?
                };
                Ok((user, name))
            })())
        })??;
        let cp_name = truncate_bytes(&format!("{}:{}", user.tg_id, name), CP_NAME_MAX_BYTES)
            .trim()
            .to_string();
        let issued = self
            .control()
            .create_device(&cp_name, Some(&user.owner_label()))
            .await?;
        let device_id = issued.device.id.clone();
        let device = DeviceView {
            id: device_id.clone(),
            name: name.clone(),
            platform,
            created_at: now,
            last_profile_at: now,
            suspended: false,
        };
        let result = issue(issued, device, platform).and_then(|out| {
            self.db().with(|c| {
                c.execute(
                    "INSERT INTO devices (id, user_id, name, platform, created_at, last_profile_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                    params![device_id, user_id, name, platform.as_str(), now],
                )
            })?;
            Ok(out)
        });
        if result.is_err() {
            // Do not leave a usable device behind that the portal does not know.
            if let Err(e) = self
                .control()
                .revoke_device(&device_id, Some("portal: issue failed"))
                .await
            {
                tracing::error!(device = %device_id, error = %e, "could not revoke a half-created device");
            }
        }
        result
    }

    /// New keys for a device; the old profile stops working.
    pub async fn reissue_device(
        &self,
        user_id: i64,
        device_id: &str,
    ) -> PortalResult<IssuedDevice> {
        let _g = self.locks.lock(user_id).await;
        let now = self.now();
        let device = self.db().with(|c| {
            Ok((|| -> PortalResult<DeviceView> {
                let user = require_user(c, user_id)?;
                if user.blocked {
                    return Err(PortalError::Blocked);
                }
                let d = owned_device(c, user_id, device_id)?;
                load_sub(c, user_id)?
                    .filter(|s| s.expires_at > now)
                    .ok_or(PortalError::NoActiveSubscription)?;
                Ok(d)
            })())
        })??;
        let issued = self
            .control()
            .reissue_device(device_id)
            .await
            .map_err(map_device_error)?;
        self.db().with(|c| {
            c.execute(
                "UPDATE devices SET last_profile_at = ?2 WHERE id = ?1",
                params![device_id, now],
            )
        })?;
        let platform = device.platform;
        issue(
            issued,
            DeviceView {
                last_profile_at: now,
                ..device
            },
            platform,
        )
    }

    pub async fn rename_device(
        &self,
        user_id: i64,
        device_id: &str,
        name: &str,
    ) -> PortalResult<()> {
        let name = clean_text(name, MAX_DEVICE_NAME).ok_or_else(|| {
            PortalError::invalid("Имя устройства: от 1 до 32 символов, в одну строку")
        })?;
        self.db().tx(|tx| {
            let user = require_user(tx, user_id)?;
            if user.blocked {
                return Err(PortalError::Blocked);
            }
            owned_device(tx, user_id, device_id)?;
            tx.execute(
                "UPDATE devices SET name = ?2 WHERE id = ?1",
                params![device_id, name],
            )?;
            Ok(())
        })
    }

    /// Revokes the device in the control plane and forgets it.
    pub async fn delete_device(&self, user_id: i64, device_id: &str) -> PortalResult<()> {
        let _g = self.locks.lock(user_id).await;
        self.db().with(|c| {
            Ok((|| -> PortalResult<()> {
                let user = require_user(c, user_id)?;
                if user.blocked {
                    return Err(PortalError::Blocked);
                }
                owned_device(c, user_id, device_id)?;
                Ok(())
            })())
        })??;
        self.revoke_and_forget(device_id, "deleted by user").await
    }

    async fn revoke_and_forget(&self, device_id: &str, reason: &str) -> PortalResult<()> {
        match self.control().revoke_device(device_id, Some(reason)).await {
            Ok(()) => {}
            Err(e) if e.is_not_found() => {}
            Err(e) => return Err(e.into()),
        }
        self.db()
            .with(|c| c.execute("DELETE FROM devices WHERE id = ?1", params![device_id]))?;
        Ok(())
    }

    /// Devices of a user as the control plane sees them (admin card:
    /// exact suspension state and reason, traffic).
    pub async fn admin_user_devices(
        &self,
        admin: &User,
        user_id: i64,
    ) -> PortalResult<Vec<CpDevice>> {
        self.require_admin(admin)?;
        let user = self.user_by_id(user_id).await?;
        Ok(self
            .control()
            .list_devices(Some(&user.owner_label()))
            .await?)
    }

    pub async fn admin_delete_device(&self, admin: &User, device_id: &str) -> PortalResult<()> {
        self.require_admin(admin)?;
        let known = self.db().with(|c| load_device(c, device_id))?;
        if known.is_none() {
            // Not a portal device: still allow revoking it if the control
            // plane knows it.
            self.control()
                .revoke_device(device_id, Some("deleted by administrator"))
                .await
                .map_err(map_device_error)?;
        } else {
            self.revoke_and_forget(device_id, "deleted by administrator")
                .await?;
        }
        self.audit(&admin_actor(admin), "device.delete", Some(device_id), None)
            .await
    }

    pub async fn admin_suspend_device(&self, admin: &User, device_id: &str) -> PortalResult<()> {
        self.require_admin(admin)?;
        self.control()
            .suspend_device(device_id, SUSPEND_REASON_ADMIN)
            .await
            .map_err(map_device_error)?;
        self.audit(&admin_actor(admin), "device.suspend", Some(device_id), None)
            .await
    }

    pub async fn admin_resume_device(&self, admin: &User, device_id: &str) -> PortalResult<()> {
        self.require_admin(admin)?;
        self.control()
            .resume_device(device_id)
            .await
            .map_err(map_device_error)?;
        self.audit(&admin_actor(admin), "device.resume", Some(device_id), None)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames() {
        assert_eq!(profile_filename("Телефон"), "nyqorix-Телефон.nyqorix");
        assert_eq!(profile_filename("a/b:c"), "nyqorix-a_b_c.nyqorix");
        assert_eq!(wireguard_filename("Телефон"), "nyqorix-Telefon.conf");
        assert_eq!(wireguard_filename("ноутбук"), "nyqorix-noutbuk.conf");
        assert_eq!(wireguard_filename("iPad"), "nyqorix-iPad.conf");
        assert_eq!(wireguard_filename("Мой ПК"), "nyqorix-Moi_PK.conf");
        assert_eq!(wireguard_filename("🙂"), "nyqorix.conf");
        for n in ["Устройство 12", "очень длинное имя устройства", "x"]
        {
            let f = wireguard_filename(n);
            let base = f.strip_suffix(".conf").unwrap();
            assert!(base.len() <= 15, "{f}");
            assert!(base
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_=+.-".contains(c)));
        }
    }

    #[test]
    fn platforms() {
        assert_eq!(Platform::parse("wg"), Some(Platform::Wireguard));
        assert_eq!(Platform::parse("nyqorix"), Some(Platform::Nyqorix));
        assert_eq!(Platform::parse("ios"), None);
        assert_eq!(
            serde_json::to_string(&Platform::Wireguard).unwrap(),
            "\"wireguard\""
        );
    }
}
