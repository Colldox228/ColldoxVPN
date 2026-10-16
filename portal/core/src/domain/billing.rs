//! Subscriptions, purchases and the balance ledger (design §6 «Подписка»).
//!
//! Every balance change is a `ledger` row written in the same transaction
//! as `users.balance_minor` (`ledger_append`); [`Portal::check_ledger_invariant`]
//! verifies that the cache equals the sum of the ledger.
//!
//! Device suspension follows the subscription: when it expires (after
//! `grace_hours`) the user's devices are suspended in the control plane
//! with reason [`SUSPEND_REASON_EXPIRED`] and `devices_suspended = 1`; any
//! successful purchase, upgrade or grant resumes them. Control plane
//! failures never undo a purchase: the flag stays set and the scheduler
//! retries.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;

use super::outbox::{self, Notification};
use super::plans::{load_plan, plan_buy, plan_upgrade, Quote, QuoteKind, MONTH_S};
use super::users::{load_user, require_user, User};
use super::{admin_actor, Portal, PortalError, PortalResult};
use crate::db::DbResult;
use crate::money::Money;
use crate::util::{clean_text, DAY};

/// Reason used when a subscription ends (design §6).
pub const SUSPEND_REASON_EXPIRED: &str = "subscription expired";
/// Reason used when an administrator blocks the user.
pub const SUSPEND_REASON_BLOCKED: &str = "account blocked";
/// Reason used when an administrator suspends one device.
pub const SUSPEND_REASON_ADMIN: &str = "suspended by administrator";
/// Suspensions the portal lifts by itself (an administrator's suspension
/// of a single device stays until the administrator resumes it).
pub const SYSTEM_SUSPEND_REASONS: [&str; 2] = [SUSPEND_REASON_EXPIRED, SUSPEND_REASON_BLOCKED];
/// Plan of the free trial.
pub const TRIAL_PLAN: &str = "standard";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Subscription {
    pub user_id: i64,
    pub plan_id: String,
    pub expires_at: i64,
    pub auto_renew: bool,
    pub devices_suspended: bool,
    pub notified_3d: bool,
    pub notified_1d: bool,
    pub updated_at: i64,
}

pub(crate) fn load_sub(c: &Connection, user_id: i64) -> DbResult<Option<Subscription>> {
    c.query_row(
        "SELECT user_id, plan_id, expires_at, auto_renew, devices_suspended, notified_3d,
                notified_1d, updated_at FROM subscriptions WHERE user_id = ?1",
        params![user_id],
        |r| {
            Ok(Subscription {
                user_id: r.get(0)?,
                plan_id: r.get(1)?,
                expires_at: r.get(2)?,
                auto_renew: r.get::<_, i64>(3)? != 0,
                devices_suspended: r.get::<_, i64>(4)? != 0,
                notified_3d: r.get::<_, i64>(5)? != 0,
                notified_1d: r.get::<_, i64>(6)? != 0,
                updated_at: r.get(7)?,
            })
        },
    )
    .optional()
}

/// The latest purchase is the trial.
pub(crate) fn current_is_trial(c: &Connection, user_id: i64) -> DbResult<bool> {
    Ok(c.query_row(
        "SELECT kind FROM purchases WHERE user_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1",
        params![user_id],
        |r| r.get::<_, String>(0),
    )
    .optional()?
    .as_deref()
        == Some("trial"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PurchaseKind {
    New,
    Renew,
    Upgrade,
    Trial,
    AdminGrant,
    AutoRenew,
}

impl PurchaseKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PurchaseKind::New => "new",
            PurchaseKind::Renew => "renew",
            PurchaseKind::Upgrade => "upgrade",
            PurchaseKind::Trial => "trial",
            PurchaseKind::AdminGrant => "admin_grant",
            PurchaseKind::AutoRenew => "auto_renew",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "new" => PurchaseKind::New,
            "renew" => PurchaseKind::Renew,
            "upgrade" => PurchaseKind::Upgrade,
            "trial" => PurchaseKind::Trial,
            "admin_grant" => PurchaseKind::AdminGrant,
            "auto_renew" => PurchaseKind::AutoRenew,
            _ => return None,
        })
    }

    /// Russian label for histories.
    pub fn label(self) -> &'static str {
        match self {
            PurchaseKind::New => "Покупка",
            PurchaseKind::Renew => "Продление",
            PurchaseKind::Upgrade => "Улучшение тарифа",
            PurchaseKind::Trial => "Пробный период",
            PurchaseKind::AdminGrant => "Выдано администратором",
            PurchaseKind::AutoRenew => "Автопродление",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PurchaseRow {
    pub id: String,
    pub user_id: i64,
    pub plan_id: String,
    pub months: u32,
    pub price: Money,
    pub kind: PurchaseKind,
    pub starts_at: i64,
    pub ends_at: i64,
    pub created_at: i64,
}

/// Result of a purchase, trial, upgrade or renewal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PurchaseOutcome {
    pub purchase_id: String,
    pub kind: PurchaseKind,
    pub plan: String,
    pub plan_name: String,
    pub months: u32,
    pub price: Money,
    pub expires_at: i64,
    /// Balance after the purchase.
    pub balance: Money,
    /// Suspended devices were resumed.
    pub devices_resumed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerKind {
    Topup,
    Purchase,
    Upgrade,
    Refund,
    ReferralBonus,
    WelcomeBonus,
    AdminAdjust,
}

impl LedgerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LedgerKind::Topup => "topup",
            LedgerKind::Purchase => "purchase",
            LedgerKind::Upgrade => "upgrade",
            LedgerKind::Refund => "refund",
            LedgerKind::ReferralBonus => "referral_bonus",
            LedgerKind::WelcomeBonus => "welcome_bonus",
            LedgerKind::AdminAdjust => "admin_adjust",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "topup" => LedgerKind::Topup,
            "purchase" => LedgerKind::Purchase,
            "upgrade" => LedgerKind::Upgrade,
            "refund" => LedgerKind::Refund,
            "referral_bonus" => LedgerKind::ReferralBonus,
            "welcome_bonus" => LedgerKind::WelcomeBonus,
            "admin_adjust" => LedgerKind::AdminAdjust,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            LedgerKind::Topup => "Пополнение",
            LedgerKind::Purchase => "Оплата подписки",
            LedgerKind::Upgrade => "Улучшение тарифа",
            LedgerKind::Refund => "Возврат",
            LedgerKind::ReferralBonus => "Бонус за приглашение",
            LedgerKind::WelcomeBonus => "Приветственный бонус",
            LedgerKind::AdminAdjust => "Корректировка",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LedgerEntry {
    pub id: i64,
    pub user_id: i64,
    pub delta: Money,
    pub kind: LedgerKind,
    /// Payment or purchase id.
    pub reference: Option<String>,
    pub note: Option<String>,
    /// `system`, `user` or `admin:<tg_id>`.
    pub actor: String,
    pub created_at: i64,
}

/// A user whose cached balance differs from the sum of the ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LedgerMismatch {
    pub user_id: i64,
    pub cached: Money,
    pub ledger_sum: Money,
}

/// Appends a ledger row and updates the cached balance in the same
/// transaction (`c` must be a transaction). Returns the new balance.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ledger_append(
    c: &Connection,
    user_id: i64,
    delta: Money,
    kind: LedgerKind,
    reference: Option<&str>,
    note: Option<&str>,
    actor: &str,
    now: i64,
) -> DbResult<Money> {
    c.execute(
        "INSERT INTO ledger (user_id, delta_minor, kind, ref, note, actor, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            user_id,
            delta.minor(),
            kind.as_str(),
            reference,
            note,
            actor,
            now
        ],
    )?;
    c.execute(
        "UPDATE users SET balance_minor = balance_minor + ?2 WHERE id = ?1",
        params![user_id, delta.minor()],
    )?;
    c.query_row(
        "SELECT balance_minor FROM users WHERE id = ?1",
        params![user_id],
        |r| Ok(Money::from_minor(r.get(0)?)),
    )
}

/// Reminder windows already entered at `now` are marked as sent, so a
/// fresh 3-day trial does not get a «3 days left» message at once.
pub(crate) fn reminder_flags(expires_at: i64, now: i64) -> (bool, bool) {
    let left = expires_at - now;
    (left <= 3 * DAY, left <= DAY)
}

/// Sets the plan and the expiry (keeps `auto_renew` and
/// `devices_suspended`), resetting the reminder flags.
pub(crate) fn set_period(
    c: &Connection,
    user_id: i64,
    plan_id: &str,
    expires_at: i64,
    now: i64,
) -> DbResult<()> {
    let (n3, n1) = reminder_flags(expires_at, now);
    c.execute(
        "INSERT INTO subscriptions (user_id, plan_id, expires_at, notified_3d, notified_1d, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(user_id) DO UPDATE SET plan_id = excluded.plan_id,
           expires_at = excluded.expires_at, notified_3d = excluded.notified_3d,
           notified_1d = excluded.notified_1d, updated_at = excluded.updated_at",
        params![user_id, plan_id, expires_at, n3 as i64, n1 as i64, now],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_purchase(
    c: &Connection,
    id: &str,
    user_id: i64,
    plan_id: &str,
    months: u32,
    price: Money,
    kind: PurchaseKind,
    starts_at: i64,
    ends_at: i64,
    now: i64,
) -> DbResult<()> {
    c.execute(
        "INSERT INTO purchases (id, user_id, plan_id, months, price_minor, kind, starts_at, ends_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, user_id, plan_id, months, price.minor(), kind.as_str(), starts_at, ends_at, now],
    )?;
    Ok(())
}

fn row_to_purchase(r: &Row<'_>) -> rusqlite::Result<PurchaseRow> {
    let kind: String = r.get(5)?;
    Ok(PurchaseRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        plan_id: r.get(2)?,
        months: r.get::<_, i64>(3)? as u32,
        price: Money::from_minor(r.get(4)?),
        kind: PurchaseKind::parse(&kind).unwrap_or(PurchaseKind::New),
        starts_at: r.get(6)?,
        ends_at: r.get(7)?,
        created_at: r.get(8)?,
    })
}

/// Charges and records a quote (`c` is a transaction).
fn apply_quote(
    c: &Connection,
    user: &User,
    q: &Quote,
    actor: &str,
    now: i64,
) -> PortalResult<(PurchaseOutcome, bool)> {
    if !q.affordable() {
        return Err(PortalError::InsufficientFunds {
            missing: q.missing(),
        });
    }
    let id = uuid::Uuid::new_v4().to_string();
    let (pkind, lkind) = match q.kind {
        QuoteKind::New => (PurchaseKind::New, LedgerKind::Purchase),
        QuoteKind::Renew => (PurchaseKind::Renew, LedgerKind::Purchase),
        QuoteKind::Upgrade => (PurchaseKind::Upgrade, LedgerKind::Upgrade),
    };
    let mut balance = user.balance;
    if q.price.is_positive() {
        let note = match q.kind {
            QuoteKind::Upgrade => format!("{}: улучшение", q.plan_name),
            _ => format!("{}: {} мес.", q.plan_name, q.months),
        };
        balance = ledger_append(
            c,
            user.id,
            -q.price,
            lkind,
            Some(&id),
            Some(&note),
            actor,
            now,
        )?;
    }
    insert_purchase(
        c,
        &id,
        user.id,
        &q.plan,
        q.months,
        q.price,
        pkind,
        q.starts_at,
        q.expires_at,
        now,
    )?;
    match q.kind {
        QuoteKind::Upgrade => {
            c.execute(
                "UPDATE subscriptions SET plan_id = ?2, updated_at = ?3 WHERE user_id = ?1",
                params![user.id, q.plan, now],
            )?;
        }
        _ => set_period(c, user.id, &q.plan, q.expires_at, now)?,
    }
    let suspended = load_sub(c, user.id)?.is_some_and(|s| s.devices_suspended);
    Ok((
        PurchaseOutcome {
            purchase_id: id,
            kind: pkind,
            plan: q.plan.clone(),
            plan_name: q.plan_name.clone(),
            months: q.months,
            price: q.price,
            expires_at: q.expires_at,
            balance,
            devices_resumed: false,
        },
        suspended,
    ))
}

/// What one scheduler pass over subscriptions did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SubscriptionTick {
    pub renewed: u32,
    pub expired: u32,
    pub resumed: u32,
    pub reminders: u32,
    pub errors: u32,
}

impl Portal {
    /// Free trial: once per user, plan `standard`, `trial_days` days.
    pub async fn start_trial(&self, user_id: i64) -> PortalResult<PurchaseOutcome> {
        let trial_days = self.settings().await?.trial_days;
        let _g = self.locks.lock(user_id).await;
        let now = self.now();
        self.db().tx(|tx| {
            let user = require_user(tx, user_id)?;
            if user.blocked {
                return Err(PortalError::Blocked);
            }
            if trial_days == 0 {
                return Err(PortalError::TrialDisabled);
            }
            if user.trial_used || load_sub(tx, user_id)?.is_some() {
                return Err(PortalError::TrialUsed);
            }
            let plan = load_plan(tx, TRIAL_PLAN)?.ok_or_else(|| {
                PortalError::Internal(format!("trial plan '{TRIAL_PLAN}' is missing"))
            })?;
            let expires = now + trial_days as i64 * DAY;
            let id = uuid::Uuid::new_v4().to_string();
            insert_purchase(
                tx,
                &id,
                user_id,
                &plan.id,
                0,
                Money::ZERO,
                PurchaseKind::Trial,
                now,
                expires,
                now,
            )?;
            set_period(tx, user_id, &plan.id, expires, now)?;
            tx.execute(
                "UPDATE users SET trial_used = 1 WHERE id = ?1",
                params![user_id],
            )?;
            Ok(PurchaseOutcome {
                purchase_id: id,
                kind: PurchaseKind::Trial,
                plan: plan.id,
                plan_name: plan.name,
                months: 0,
                price: Money::ZERO,
                expires_at: expires,
                balance: user.balance,
                devices_resumed: false,
            })
        })
    }

    /// Buys or renews `plan` for `months` (a higher plan while active is
    /// an upgrade; a lower one is refused). Resumes suspended devices.
    pub async fn buy(
        &self,
        user_id: i64,
        plan: &str,
        months: u32,
    ) -> PortalResult<PurchaseOutcome> {
        let _g = self.locks.lock(user_id).await;
        let now = self.now();
        let (outcome, suspended) = self.db().tx(|tx| {
            let user = require_user(tx, user_id)?;
            if user.blocked {
                return Err(PortalError::Blocked);
            }
            let q = plan_buy(tx, &user, plan, months, now)?;
            apply_quote(tx, &user, &q, "user", now)
        })?;
        self.after_purchase(user_id, outcome, suspended, false)
            .await
    }

    /// Moves to a plan with more devices for the rest of the term.
    pub async fn upgrade(&self, user_id: i64, to_plan: &str) -> PortalResult<PurchaseOutcome> {
        let _g = self.locks.lock(user_id).await;
        let now = self.now();
        let (outcome, suspended) = self.db().tx(|tx| {
            let user = require_user(tx, user_id)?;
            if user.blocked {
                return Err(PortalError::Blocked);
            }
            let q = plan_upgrade(tx, &user, to_plan, now)?;
            apply_quote(tx, &user, &q, "user", now)
        })?;
        self.after_purchase(user_id, outcome, suspended, false)
            .await
    }

    /// Resumes devices after a successful purchase when they were suspended.
    /// A control plane failure is logged, not returned: the purchase stands
    /// and the scheduler retries.
    async fn after_purchase(
        &self,
        user_id: i64,
        mut outcome: PurchaseOutcome,
        suspended: bool,
        notify: bool,
    ) -> PortalResult<PurchaseOutcome> {
        if !suspended {
            return Ok(outcome);
        }
        let user = self.user_by_id(user_id).await?;
        if user.blocked {
            return Ok(outcome);
        }
        match self.resume_user_devices(&user).await {
            Ok(_) => {
                outcome.devices_resumed = true;
                if notify {
                    self.enqueue(user_id, &Notification::DevicesResumed {})
                        .await?;
                }
            }
            Err(e) => {
                tracing::warn!(user_id, code = e.code(), error = %e, "devices not resumed yet; the scheduler will retry");
            }
        }
        Ok(outcome)
    }

    pub async fn set_auto_renew(&self, user_id: i64, on: bool) -> PortalResult<()> {
        let now = self.now();
        self.db().tx(|tx| {
            let user = require_user(tx, user_id)?;
            if user.blocked {
                return Err(PortalError::Blocked);
            }
            if load_sub(tx, user_id)?.is_none() {
                return Err(PortalError::NoActiveSubscription);
            }
            tx.execute(
                "UPDATE subscriptions SET auto_renew = ?2, updated_at = ?3 WHERE user_id = ?1",
                params![user_id, on as i64, now],
            )?;
            Ok(())
        })
    }

    /// Manual balance change (± with a mandatory reason); no referral
    /// bonuses. Returns the new balance (may go negative).
    pub async fn admin_adjust_balance(
        &self,
        admin: &User,
        user_id: i64,
        delta: Money,
        reason: &str,
    ) -> PortalResult<Money> {
        self.require_admin(admin)?;
        if delta.is_zero() {
            return Err(PortalError::invalid("Сумма не может быть нулевой"));
        }
        if delta.abs().minor() > crate::money::MAX_INPUT_MINOR {
            return Err(PortalError::invalid("Слишком большая сумма"));
        }
        let reason = clean_text(reason, 200)
            .ok_or_else(|| PortalError::invalid("Укажите причину (до 200 символов)"))?;
        let now = self.now();
        let actor = admin_actor(admin);
        self.db().tx(|tx| {
            require_user(tx, user_id)?;
            let bal = ledger_append(
                tx,
                user_id,
                delta,
                LedgerKind::AdminAdjust,
                None,
                Some(&reason),
                &actor,
                now,
            )?;
            super::audit::insert(
                tx,
                &actor,
                "balance.adjust",
                Some(&user_id.to_string()),
                Some(&format!("{}: {reason}", delta.to_plain_string())),
                now,
            )?;
            Ok(bal)
        })
    }

    /// Grants or changes a subscription (plan and expiry). An expiry in the
    /// past ends it (the scheduler suspends the devices).
    pub async fn admin_set_subscription(
        &self,
        admin: &User,
        user_id: i64,
        plan: &str,
        expires_at: i64,
    ) -> PortalResult<()> {
        self.require_admin(admin)?;
        let now = self.now();
        if expires_at <= 0 || expires_at > now + 3660 * DAY {
            return Err(PortalError::invalid("Дата окончания: не дальше 10 лет"));
        }
        let _g = self.locks.lock(user_id).await;
        let actor = admin_actor(admin);
        let (suspended, plan_name) = self.db().tx(|tx| {
            require_user(tx, user_id)?;
            let p =
                load_plan(tx, plan)?.ok_or_else(|| PortalError::invalid("Такого тарифа нет"))?;
            set_period(tx, user_id, &p.id, expires_at, now)?;
            let id = uuid::Uuid::new_v4().to_string();
            insert_purchase(
                tx,
                &id,
                user_id,
                &p.id,
                0,
                Money::ZERO,
                PurchaseKind::AdminGrant,
                now,
                expires_at,
                now,
            )?;
            super::audit::insert(
                tx,
                &actor,
                "subscription.set",
                Some(&user_id.to_string()),
                Some(&format!("{} до {expires_at}", p.id)),
                now,
            )?;
            if expires_at > now {
                outbox::insert(
                    tx,
                    user_id,
                    &Notification::SubRenewed {
                        plan: p.name.clone(),
                        expires_at,
                        auto: false,
                    },
                    now,
                )?;
            }
            let s = load_sub(tx, user_id)?.is_some_and(|s| s.devices_suspended);
            Ok::<_, PortalError>((s, p.name))
        })?;
        if expires_at > now {
            let outcome = PurchaseOutcome {
                purchase_id: String::new(),
                kind: PurchaseKind::AdminGrant,
                plan: plan.to_string(),
                plan_name,
                months: 0,
                price: Money::ZERO,
                expires_at,
                balance: Money::ZERO,
                devices_resumed: false,
            };
            self.after_purchase(user_id, outcome, suspended, true)
                .await?;
        }
        Ok(())
    }

    pub async fn subscription(&self, user_id: i64) -> PortalResult<Option<Subscription>> {
        Ok(self.db().with(|c| load_sub(c, user_id))?)
    }

    /// Purchase history, newest first.
    pub async fn list_purchases(&self, user_id: i64, limit: u32) -> PortalResult<Vec<PurchaseRow>> {
        Ok(self.db().with(|c| {
            let mut st = c.prepare(
                "SELECT id, user_id, plan_id, months, price_minor, kind, starts_at, ends_at, created_at
                 FROM purchases WHERE user_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT ?2",
            )?;
            let v = st
                .query_map(params![user_id, limit.min(1000)], row_to_purchase)?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(v)
        })?)
    }

    /// Balance history, newest first.
    pub async fn ledger(&self, user_id: i64, limit: u32) -> PortalResult<Vec<LedgerEntry>> {
        Ok(self.db().with(|c| {
            let mut st = c.prepare(
                "SELECT id, user_id, delta_minor, kind, ref, note, actor, created_at
                 FROM ledger WHERE user_id = ?1 ORDER BY id DESC LIMIT ?2",
            )?;
            let v = st
                .query_map(params![user_id, limit.min(1000)], |r| {
                    let kind: String = r.get(3)?;
                    Ok(LedgerEntry {
                        id: r.get(0)?,
                        user_id: r.get(1)?,
                        delta: Money::from_minor(r.get(2)?),
                        kind: LedgerKind::parse(&kind).unwrap_or(LedgerKind::AdminAdjust),
                        reference: r.get(4)?,
                        note: r.get(5)?,
                        actor: r.get(6)?,
                        created_at: r.get(7)?,
                    })
                })?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(v)
        })?)
    }

    /// Users whose cached balance differs from the ledger (empty = OK).
    pub async fn check_ledger_invariant(&self) -> PortalResult<Vec<LedgerMismatch>> {
        Ok(self.db().with(|c| {
            let mut st = c.prepare(
                "SELECT u.id, u.balance_minor, COALESCE(SUM(l.delta_minor), 0) AS s
                 FROM users u LEFT JOIN ledger l ON l.user_id = u.id
                 GROUP BY u.id HAVING u.balance_minor != s",
            )?;
            let v = st
                .query_map([], |r| {
                    Ok(LedgerMismatch {
                        user_id: r.get(0)?,
                        cached: Money::from_minor(r.get(1)?),
                        ledger_sum: Money::from_minor(r.get(2)?),
                    })
                })?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(v)
        })?)
    }

    /// Suspends the user's active devices in the control plane. Devices that
    /// are already suspended keep their reason (an administrator's
    /// suspension is not turned into a system one).
    pub(crate) async fn suspend_user_devices(
        &self,
        user: &User,
        reason: &str,
    ) -> PortalResult<u32> {
        let devices = self
            .control()
            .list_devices(Some(&user.owner_label()))
            .await?;
        let mut n = 0;
        for d in devices.iter().filter(|d| !d.suspended && !d.is_revoked()) {
            match self.control().suspend_device(&d.id, reason).await {
                Ok(()) => n += 1,
                Err(e) if e.is_not_found() || e.is_conflict() => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(n)
    }

    /// Resumes devices suspended by the portal itself (expiry, blocking) and
    /// clears `devices_suspended`.
    pub(crate) async fn resume_user_devices(&self, user: &User) -> PortalResult<u32> {
        let devices = self
            .control()
            .list_devices(Some(&user.owner_label()))
            .await?;
        let mut n = 0;
        for d in devices.iter().filter(|d| {
            d.suspended
                && !d.is_revoked()
                && d.suspend_reason
                    .as_deref()
                    .is_some_and(|r| SYSTEM_SUSPEND_REASONS.contains(&r))
        }) {
            match self.control().resume_device(&d.id).await {
                Ok(()) => n += 1,
                Err(e) if e.is_not_found() || e.is_conflict() => {}
                Err(e) => return Err(e.into()),
            }
        }
        let now = self.now();
        self.db().with(|c| {
            c.execute(
                "UPDATE subscriptions SET devices_suspended = 0, updated_at = ?2 WHERE user_id = ?1",
                params![user.id, now],
            )
        })?;
        Ok(n)
    }

    fn user_ids(&self, sql: &str, args: &[i64]) -> PortalResult<Vec<i64>> {
        Ok(self.db().with(|c| {
            let mut st = c.prepare(sql)?;
            let v = st
                .query_map(rusqlite::params_from_iter(args.iter()), |r| r.get(0))?
                .collect::<DbResult<Vec<i64>>>()?;
            Ok(v)
        })?)
    }

    /// Auto-renewals, expiries, resume retries and reminders (scheduler).
    pub async fn process_subscriptions(&self, now: i64) -> PortalResult<SubscriptionTick> {
        let settings = self.settings().await?;
        let mut t = SubscriptionTick::default();

        // 1. Auto-renewal at expiry (before the grace period ends).
        for uid in self.user_ids(
            "SELECT s.user_id FROM subscriptions s JOIN users u ON u.id = s.user_id
             WHERE s.expires_at <= ?1 AND s.auto_renew = 1 AND s.devices_suspended = 0 AND u.blocked = 0",
            &[now],
        )? {
            let _g = self.locks.lock(uid).await;
            match self.db().tx(|tx| auto_renew(tx, uid, now)) {
                Ok(true) => t.renewed += 1,
                Ok(false) => {}
                Err(e) => {
                    t.errors += 1;
                    tracing::warn!(user_id = uid, code = e.code(), error = %e, "auto-renewal failed");
                }
            }
        }

        // 2. Expiry: suspend devices once the grace period is over.
        let grace = settings.grace_hours as i64 * 3600;
        for uid in self.user_ids(
            "SELECT user_id FROM subscriptions WHERE expires_at + ?1 <= ?2 AND devices_suspended = 0",
            &[grace, now],
        )? {
            let _g = self.locks.lock(uid).await;
            let Some(user) = self.db().with(|c| load_user(c, uid))? else {
                continue;
            };
            let still = self
                .db()
                .with(|c| load_sub(c, uid))?
                .is_some_and(|s| s.expires_at + grace <= now && !s.devices_suspended);
            if !still {
                continue;
            }
            match self.suspend_user_devices(&user, SUSPEND_REASON_EXPIRED).await {
                Ok(_) => {
                    self.db().tx(|tx| -> PortalResult<()> {
                        tx.execute(
                            "UPDATE subscriptions SET devices_suspended = 1, updated_at = ?2
                             WHERE user_id = ?1",
                            params![uid, now],
                        )?;
                        if !user.blocked {
                            outbox::insert(tx, uid, &Notification::SubExpired {}, now)?;
                        }
                        Ok(())
                    })?;
                    t.expired += 1;
                }
                Err(e) => {
                    t.errors += 1;
                    tracing::warn!(user_id = uid, code = e.code(), error = %e, "suspending devices failed; will retry");
                }
            }
        }

        // 3. Resume retries: active again but devices still suspended.
        for uid in self.user_ids(
            "SELECT s.user_id FROM subscriptions s JOIN users u ON u.id = s.user_id
             WHERE s.expires_at > ?1 AND s.devices_suspended = 1 AND u.blocked = 0",
            &[now],
        )? {
            let _g = self.locks.lock(uid).await;
            let Some(user) = self.db().with(|c| load_user(c, uid))? else {
                continue;
            };
            match self.resume_user_devices(&user).await {
                Ok(_) => {
                    t.resumed += 1;
                    self.enqueue(uid, &Notification::DevicesResumed {}).await?;
                }
                Err(e) => {
                    t.errors += 1;
                    tracing::warn!(user_id = uid, code = e.code(), error = %e, "resuming devices failed; will retry");
                }
            }
        }

        // 4. Reminders: ≤ 3 days and ≤ 1 day, once each per period.
        for uid in self.user_ids(
            "SELECT user_id FROM subscriptions WHERE expires_at > ?1 AND expires_at - ?1 <= ?2
             AND (notified_3d = 0 OR (notified_1d = 0 AND expires_at - ?1 <= ?3))",
            &[now, 3 * DAY, DAY],
        )? {
            let sent = self.db().tx(|tx| -> PortalResult<bool> {
                let Some(s) = load_sub(tx, uid)? else {
                    return Ok(false);
                };
                let left = s.expires_at - now;
                let (n3, n1) = if left <= DAY {
                    (true, true)
                } else {
                    (true, s.notified_1d)
                };
                let due = (left <= DAY && !s.notified_1d) || (left <= 3 * DAY && !s.notified_3d);
                tx.execute(
                    "UPDATE subscriptions SET notified_3d = ?2, notified_1d = ?3 WHERE user_id = ?1",
                    params![uid, n3 as i64, n1 as i64],
                )?;
                let blocked = load_user(tx, uid)?.is_none_or(|u| u.blocked);
                if due && !blocked {
                    outbox::insert(
                        tx,
                        uid,
                        &Notification::SubExpiring {
                            days_left: crate::util::days_left(s.expires_at, now),
                            expires_at: s.expires_at,
                        },
                        now,
                    )?;
                    return Ok(true);
                }
                Ok(false)
            })?;
            if sent {
                t.reminders += 1;
            }
        }
        Ok(t)
    }
}

/// One auto-renewal attempt inside a transaction. `Ok(false)`: not due or
/// not enough money (the subscription then expires normally).
fn auto_renew(tx: &Connection, uid: i64, now: i64) -> PortalResult<bool> {
    let Some(s) = load_sub(tx, uid)? else {
        return Ok(false);
    };
    if s.expires_at > now || !s.auto_renew || s.devices_suspended {
        return Ok(false);
    }
    let user = require_user(tx, uid)?;
    let Some(plan) = load_plan(tx, &s.plan_id)? else {
        return Ok(false);
    };
    let Some(price) = plan.monthly() else {
        return Ok(false);
    };
    if user.balance < price {
        return Ok(false);
    }
    // Continuous term; after a long outage start from now instead of
    // charging for time that has already passed.
    let (starts, ends) = if s.expires_at + MONTH_S > now {
        (s.expires_at, s.expires_at + MONTH_S)
    } else {
        (now, now + MONTH_S)
    };
    let id = uuid::Uuid::new_v4().to_string();
    ledger_append(
        tx,
        uid,
        -price,
        LedgerKind::Purchase,
        Some(&id),
        Some(&format!("{}: автопродление 1 мес.", plan.name)),
        "system",
        now,
    )?;
    insert_purchase(
        tx,
        &id,
        uid,
        &plan.id,
        1,
        price,
        PurchaseKind::AutoRenew,
        starts,
        ends,
        now,
    )?;
    set_period(tx, uid, &plan.id, ends, now)?;
    outbox::insert(
        tx,
        uid,
        &Notification::SubRenewed {
            plan: plan.name.clone(),
            expires_at: ends,
            auto: true,
        },
        now,
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_roundtrip() {
        for k in [
            PurchaseKind::New,
            PurchaseKind::Renew,
            PurchaseKind::Upgrade,
            PurchaseKind::Trial,
            PurchaseKind::AdminGrant,
            PurchaseKind::AutoRenew,
        ] {
            assert_eq!(PurchaseKind::parse(k.as_str()), Some(k));
            assert!(!k.label().is_empty());
        }
        for k in [
            LedgerKind::Topup,
            LedgerKind::Purchase,
            LedgerKind::Upgrade,
            LedgerKind::Refund,
            LedgerKind::ReferralBonus,
            LedgerKind::WelcomeBonus,
            LedgerKind::AdminAdjust,
        ] {
            assert_eq!(LedgerKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(PurchaseKind::parse("x"), None);
    }

    #[test]
    fn reminder_windows() {
        assert_eq!(reminder_flags(10 * DAY, 0), (false, false));
        assert_eq!(reminder_flags(3 * DAY, 0), (true, false));
        assert_eq!(reminder_flags(DAY, 0), (true, true));
    }
}
