//! Users: registration from Telegram, referrer assignment, blocking,
//! administrators, account overview.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;

use super::billing::{load_sub, SUSPEND_REASON_BLOCKED};
use super::devices::{load_devices, DeviceView};
use super::{admin_actor, Page, Portal, PortalError, PortalResult};
use crate::db::DbResult;
use crate::money::Money;
use crate::util::{days_left, random_code, truncate_chars};

/// Length of referral codes (`[a-z0-9]`).
pub const REF_CODE_LEN: usize = 8;

/// Telegram identity as received from an update or the login widget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TgUser {
    pub id: i64,
    pub username: Option<String>,
    pub first_name: String,
    pub last_name: Option<String>,
}

impl From<&crate::telegram::User> for TgUser {
    fn from(u: &crate::telegram::User) -> Self {
        Self {
            id: u.id,
            username: u.username.clone(),
            first_name: u.first_name.clone(),
            last_name: u.last_name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct User {
    pub id: i64,
    pub tg_id: i64,
    pub username: Option<String>,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub referrer_id: Option<i64>,
    pub ref_code: String,
    pub balance: Money,
    pub blocked: bool,
    pub blocked_reason: Option<String>,
    /// Admin appointed by an owner (owners come from the config).
    pub is_admin: bool,
    pub bot_blocked: bool,
    pub trial_used: bool,
    pub welcome_bonus_paid: bool,
}

impl User {
    /// «Имя Фамилия», `@username` or the Telegram id.
    pub fn display_name(&self) -> String {
        let full = [self.first_name.as_deref(), self.last_name.as_deref()]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !full.trim().is_empty() {
            full.trim().to_string()
        } else if let Some(u) = &self.username {
            format!("@{u}")
        } else {
            self.tg_id.to_string()
        }
    }

    /// Owner label of this user's devices in the control plane.
    pub fn owner_label(&self) -> String {
        crate::control::owner_label(self.tg_id)
    }
}

/// Subscription as shown to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubscriptionView {
    pub plan: String,
    pub plan_name: String,
    pub devices_limit: u32,
    pub expires_at: i64,
    /// Whole days left, rounded up; 0 when expired.
    pub days_left: i64,
    pub active: bool,
    pub auto_renew: bool,
    /// The current period is the free trial.
    pub is_trial: bool,
    /// Devices are suspended (expired, or a resume is pending).
    pub devices_suspended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountOverview {
    pub user: User,
    pub balance: Money,
    pub subscription: Option<SubscriptionView>,
    pub devices: Vec<DeviceView>,
    pub trial_available: bool,
}

pub(crate) const USER_COLS: &str = "id, tg_id, username, first_name, last_name, created_at, \
    last_seen_at, referrer_id, ref_code, balance_minor, blocked, blocked_reason, is_admin, \
    bot_blocked, trial_used, welcome_bonus_paid";

pub(crate) fn row_to_user(r: &Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: r.get(0)?,
        tg_id: r.get(1)?,
        username: r.get(2)?,
        first_name: r.get(3)?,
        last_name: r.get(4)?,
        created_at: r.get(5)?,
        last_seen_at: r.get(6)?,
        referrer_id: r.get(7)?,
        ref_code: r.get(8)?,
        balance: Money::from_minor(r.get(9)?),
        blocked: r.get::<_, i64>(10)? != 0,
        blocked_reason: r.get(11)?,
        is_admin: r.get::<_, i64>(12)? != 0,
        bot_blocked: r.get::<_, i64>(13)? != 0,
        trial_used: r.get::<_, i64>(14)? != 0,
        welcome_bonus_paid: r.get::<_, i64>(15)? != 0,
    })
}

pub(crate) fn load_user(c: &Connection, id: i64) -> DbResult<Option<User>> {
    c.query_row(
        &format!("SELECT {USER_COLS} FROM users WHERE id = ?1"),
        params![id],
        row_to_user,
    )
    .optional()
}

pub(crate) fn load_user_by_tg(c: &Connection, tg_id: i64) -> DbResult<Option<User>> {
    c.query_row(
        &format!("SELECT {USER_COLS} FROM users WHERE tg_id = ?1"),
        params![tg_id],
        row_to_user,
    )
    .optional()
}

pub(crate) fn require_user(c: &Connection, id: i64) -> PortalResult<User> {
    load_user(c, id)?.ok_or(PortalError::NotFound)
}

/// Names from Telegram: no control characters, at most 64 characters.
fn clean_name(s: Option<&str>) -> Option<String> {
    let s = s?;
    let t: String = s.chars().filter(|c| !c.is_control()).collect();
    let t = truncate_chars(t.trim(), 64);
    (!t.is_empty()).then_some(t)
}

/// `ref_<code>` (bot start parameter) or a bare code (site cookie).
pub fn parse_ref_param(p: &str) -> Option<&str> {
    let code = p.strip_prefix("ref_").unwrap_or(p);
    (code.len() == REF_CODE_LEN
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
    .then_some(code)
}

impl Portal {
    /// Creates the user on first contact or refreshes the profile fields.
    /// The referrer is assigned only when the user is created (never self,
    /// never a blocked user). Returns `(user, created)`.
    pub async fn upsert_tg_user(
        &self,
        tg: &TgUser,
        start_param: Option<&str>,
    ) -> PortalResult<(User, bool)> {
        if tg.id <= 0 {
            return Err(PortalError::invalid("Некорректный пользователь Telegram"));
        }
        let now = self.now();
        let username = clean_name(tg.username.as_deref());
        let first = clean_name(Some(&tg.first_name));
        let last = clean_name(tg.last_name.as_deref());
        let registration_open = self.settings().await?.registration_open;
        let is_owner = self.config().is_owner(tg.id);
        self.db().tx(|tx| {
            if let Some(u) = load_user_by_tg(tx, tg.id)? {
                tx.execute(
                    "UPDATE users SET username = ?2, first_name = ?3, last_name = ?4,
                     last_seen_at = ?5, bot_blocked = 0 WHERE id = ?1",
                    params![u.id, username, first, last, now],
                )?;
                let u = load_user(tx, u.id)?.ok_or(PortalError::NotFound)?;
                return Ok((u, false));
            }
            if !registration_open && !is_owner {
                return Err(PortalError::RegistrationClosed);
            }
            let referrer: Option<i64> = match start_param.and_then(parse_ref_param) {
                Some(code) => tx
                    .query_row(
                        "SELECT id FROM users WHERE ref_code = ?1 AND blocked = 0 AND tg_id != ?2",
                        params![code, tg.id],
                        |r| r.get(0),
                    )
                    .optional()?,
                None => None,
            };
            let mut code = random_code(REF_CODE_LEN);
            for _ in 0..16 {
                let taken: bool = tx
                    .query_row(
                        "SELECT 1 FROM users WHERE ref_code = ?1",
                        params![code],
                        |_| Ok(true),
                    )
                    .optional()?
                    .unwrap_or(false);
                if !taken {
                    break;
                }
                code = random_code(REF_CODE_LEN);
            }
            tx.execute(
                "INSERT INTO users (tg_id, username, first_name, last_name, created_at, last_seen_at,
                   referrer_id, ref_code) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7)",
                params![tg.id, username, first, last, now, referrer, code],
            )?;
            let id = tx.last_insert_rowid();
            let u = load_user(tx, id)?.ok_or(PortalError::NotFound)?;
            Ok((u, true))
        })
    }

    pub async fn user_by_tg(&self, tg_id: i64) -> PortalResult<User> {
        self.db()
            .with(|c| load_user_by_tg(c, tg_id))?
            .ok_or(PortalError::NotFound)
    }

    pub async fn user_by_id(&self, id: i64) -> PortalResult<User> {
        self.db()
            .with(|c| load_user(c, id))?
            .ok_or(PortalError::NotFound)
    }

    /// Owner from the config, or an admin appointed by an owner (and not
    /// blocked).
    pub fn is_admin(&self, u: &User) -> bool {
        self.is_owner(u) || (u.is_admin && !u.blocked)
    }

    pub fn is_owner(&self, u: &User) -> bool {
        self.config().is_owner(u.tg_id)
    }

    pub(crate) fn require_admin(&self, admin: &User) -> PortalResult<()> {
        if self.is_admin(admin) {
            Ok(())
        } else {
            Err(PortalError::Forbidden)
        }
    }

    /// Blocks or unblocks a user. Blocking suspends all their devices in
    /// the control plane and ends their web sessions; unblocking resumes the
    /// devices if the subscription is active.
    pub async fn set_blocked(
        &self,
        admin: &User,
        user_id: i64,
        blocked: bool,
        reason: Option<&str>,
    ) -> PortalResult<()> {
        self.require_admin(admin)?;
        let reason =
            match reason.map(str::trim).filter(|r| !r.is_empty()) {
                Some(r) => Some(crate::util::clean_text(r, 200).ok_or_else(|| {
                    PortalError::invalid("Причина: до 200 символов в одну строку")
                })?),
                None => None,
            };
        let _guard = self.locks.lock(user_id).await;
        let user = self.user_by_id(user_id).await?;
        if self.is_owner(&user) && blocked {
            return Err(PortalError::invalid("Владельца нельзя заблокировать"));
        }
        let now = self.now();
        self.db().tx(|tx| -> PortalResult<()> {
            tx.execute(
                "UPDATE users SET blocked = ?2, blocked_reason = ?3 WHERE id = ?1",
                params![
                    user_id,
                    blocked as i64,
                    if blocked { reason.clone() } else { None }
                ],
            )?;
            if blocked {
                tx.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?;
            }
            super::audit::insert(
                tx,
                &admin_actor(admin),
                if blocked {
                    "user.block"
                } else {
                    "user.unblock"
                },
                Some(&user_id.to_string()),
                reason.as_deref(),
                now,
            )?;
            Ok(())
        })?;
        let user = self.user_by_id(user_id).await?;
        if blocked {
            self.suspend_user_devices(&user, SUSPEND_REASON_BLOCKED)
                .await?;
        } else {
            let sub = self.db().with(|c| load_sub(c, user_id))?;
            match sub {
                Some(s) if s.expires_at > now => {
                    self.resume_user_devices(&user).await?;
                }
                // Expired meanwhile: the next purchase resumes the devices.
                Some(_) => {
                    self.db().with(|c| {
                        c.execute(
                            "UPDATE subscriptions SET devices_suspended = 1 WHERE user_id = ?1",
                            params![user_id],
                        )
                    })?;
                }
                None => {}
            }
        }
        Ok(())
    }

    /// Appoints or removes an administrator. Owners only.
    pub async fn set_admin(&self, owner: &User, user_id: i64, is_admin: bool) -> PortalResult<()> {
        if !self.is_owner(owner) {
            return Err(PortalError::Forbidden);
        }
        let now = self.now();
        self.db().tx(|tx| -> PortalResult<()> {
            require_user(tx, user_id)?;
            tx.execute(
                "UPDATE users SET is_admin = ?2 WHERE id = ?1",
                params![user_id, is_admin as i64],
            )?;
            if !is_admin {
                tx.execute(
                    "DELETE FROM sessions WHERE user_id = ?1 AND admin = 1",
                    params![user_id],
                )?;
            }
            super::audit::insert(
                tx,
                &admin_actor(owner),
                if is_admin {
                    "user.admin_grant"
                } else {
                    "user.admin_revoke"
                },
                Some(&user_id.to_string()),
                None,
                now,
            )?;
            Ok(())
        })
    }

    /// Records that the user blocked the bot (403) or talks to it again.
    pub async fn set_bot_blocked(&self, user_id: i64, bot_blocked: bool) -> PortalResult<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE users SET bot_blocked = ?2 WHERE id = ?1",
                params![user_id, bot_blocked as i64],
            )
        })?;
        Ok(())
    }

    /// Admin search by Telegram id, internal id, username or name.
    pub async fn search_users(&self, q: &str, page: u32) -> PortalResult<Page<User>> {
        const PER_PAGE: u32 = 50;
        let q = q.trim().trim_start_matches('@');
        let offset = Page::<User>::offset(page, PER_PAGE);
        let (filter, args): (&str, Vec<rusqlite::types::Value>) = if q.is_empty() {
            ("1 = 1", vec![])
        } else if let Ok(n) = q.parse::<i64>() {
            ("tg_id = ?1 OR id = ?1", vec![n.into()])
        } else {
            // Case-insensitive for any script (see `portal_lower` in db.rs).
            let esc = q
                .to_lowercase()
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            (
                "portal_lower(username) LIKE ?1 ESCAPE '\\' \
                 OR portal_lower(first_name) LIKE ?1 ESCAPE '\\' \
                 OR portal_lower(last_name) LIKE ?1 ESCAPE '\\' \
                 OR portal_lower(COALESCE(first_name, '') || ' ' || COALESCE(last_name, '')) \
                    LIKE ?1 ESCAPE '\\' \
                 OR ref_code = ?2",
                vec![format!("%{esc}%").into(), q.to_lowercase().into()],
            )
        };
        self.db()
            .with(|c| {
                let total: i64 = c.query_row(
                    &format!("SELECT COUNT(*) FROM users WHERE {filter}"),
                    rusqlite::params_from_iter(args.iter()),
                    |r| r.get(0),
                )?;
                let mut st = c.prepare(&format!(
                    "SELECT {USER_COLS} FROM users WHERE {filter} ORDER BY id DESC LIMIT {PER_PAGE} OFFSET {offset}"
                ))?;
                let items = st
                    .query_map(rusqlite::params_from_iter(args.iter()), row_to_user)?
                    .collect::<DbResult<Vec<_>>>()?;
                Ok(Page {
                    items,
                    page: page.max(1),
                    per_page: PER_PAGE,
                    total,
                })
            })
            .map_err(Into::into)
    }

    /// Balance, subscription and devices in one call (main menu, cabinet).
    pub async fn account_overview(&self, user_id: i64) -> PortalResult<AccountOverview> {
        let now = self.now();
        let trial_days = self.settings().await?.trial_days;
        self.db().with(|c| {
            let Some(user) = load_user(c, user_id)? else {
                return Ok(Err(PortalError::NotFound));
            };
            let sub = load_sub(c, user_id)?;
            let subscription = match &sub {
                Some(s) => {
                    let (name, devices): (String, i64) = c
                        .query_row(
                            "SELECT name, devices FROM plans WHERE id = ?1",
                            params![s.plan_id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?
                        .unwrap_or_else(|| (s.plan_id.clone(), 0));
                    Some(SubscriptionView {
                        plan: s.plan_id.clone(),
                        plan_name: name,
                        devices_limit: devices.max(0) as u32,
                        expires_at: s.expires_at,
                        days_left: days_left(s.expires_at, now),
                        active: s.expires_at > now,
                        auto_renew: s.auto_renew,
                        is_trial: super::billing::current_is_trial(c, user_id)?,
                        devices_suspended: s.devices_suspended,
                    })
                }
                None => None,
            };
            let suspended = user.blocked || sub.as_ref().is_some_and(|s| s.devices_suspended);
            let devices = load_devices(c, user_id, suspended)?;
            Ok(Ok(AccountOverview {
                balance: user.balance,
                trial_available: trial_days > 0 && !user.trial_used && sub.is_none(),
                user,
                subscription,
                devices,
            }))
        })?
    }
}
