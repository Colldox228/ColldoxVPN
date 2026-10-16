//! The domain facade [`Portal`] (design §7): every rule of §6 lives here,
//! the bot and the site only render results.
//!
//! All methods are `async fn …(&self, …) -> Result<T, PortalError>`.
//! Database work is synchronous inside [`Db::tx`]/[`Db::with`] closures (the
//! lock is never held across an `.await`); control plane and payment API
//! calls happen outside transactions. Operations that combine both for one
//! user (buying, adding devices) are serialised per user with
//! [`UserLocks`], so two quick clicks cannot pass the same limit check.

pub mod audit;
pub mod billing;
pub mod devices;
pub mod login;
pub mod metrics;
pub mod outbox;
pub mod payments;
pub mod plans;
pub mod referrals;
pub mod settings;
pub mod users;

#[cfg(test)]
mod tests_accounts;
#[cfg(test)]
mod tests_billing;

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::Serialize;

use crate::config::PortalConfig;
use crate::control::{ControlError, ControlPlane};
use crate::db::Db;
use crate::money::Money;
use crate::payments::cryptobot::CryptoBot;
use crate::telegram::BotApi;

pub use audit::AuditEntry;
pub use billing::{
    LedgerEntry, LedgerKind, LedgerMismatch, PurchaseKind, PurchaseOutcome, PurchaseRow,
    Subscription,
};
pub use devices::{DeviceView, IssuedDevice, Platform};
pub use login::{LoginPurpose, SessionInfo};
pub use metrics::{DashboardStats, MetricPoint, ServerView};
pub use outbox::{Broadcast, BroadcastStatus, Notification, OutboxItem};
pub use payments::{AmountCheck, PaidOutcome, Payment, PaymentFilter, PaymentStatus, Provider};
pub use plans::{PlanEdit, PlanView, Quote, QuoteKind};
pub use referrals::ReferralStats;
pub use settings::Settings;
pub use users::{AccountOverview, SubscriptionView, TgUser, User};

/// Errors of the domain facade. [`PortalError::user_message`] is the
/// Russian text shown to users; `Display` is for logs (no secrets).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PortalError {
    #[error("not found")]
    NotFound,
    /// The acting user lacks the right (not an admin / not an owner).
    #[error("forbidden")]
    Forbidden,
    #[error("user is blocked")]
    Blocked,
    #[error("registration is closed")]
    RegistrationClosed,
    #[error("insufficient funds: missing {}", missing.to_plain_string())]
    InsufficientFunds { missing: Money },
    #[error("no active subscription")]
    NoActiveSubscription,
    #[error("device limit {limit} reached")]
    DeviceLimit { limit: u32 },
    #[error("{have} devices, plan allows {limit}")]
    TooManyDevices { have: u32, limit: u32 },
    #[error("downgrade while the subscription is active")]
    DowngradeWhileActive,
    #[error("trial already used")]
    TrialUsed,
    #[error("trial disabled")]
    TrialDisabled,
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("payment provider unavailable")]
    PaymentProviderUnavailable,
    #[error("control plane: {0}")]
    Control(String),
    #[error("internal: {0}")]
    Internal(String),
}

impl PortalError {
    /// Text for the user (Russian, no internals).
    pub fn user_message(&self) -> String {
        match self {
            PortalError::NotFound => "Не найдено. Возможно, это уже удалено.".into(),
            PortalError::Forbidden => "Недостаточно прав для этого действия.".into(),
            PortalError::Blocked => {
                "Ваш аккаунт заблокирован. Если это ошибка — напишите в поддержку.".into()
            }
            PortalError::RegistrationClosed => {
                "Регистрация новых пользователей временно закрыта.".into()
            }
            PortalError::InsufficientFunds { missing } => {
                format!("Недостаточно средств на балансе: не хватает {missing}. Пополните баланс и повторите.")
            }
            PortalError::NoActiveSubscription => {
                "Нет активной подписки. Оформите или продлите подписку, чтобы продолжить.".into()
            }
            PortalError::DeviceLimit { limit } => format!(
                "Достигнут лимит устройств по тарифу ({limit}). Удалите ненужное устройство или перейдите на тариф с большим числом устройств."
            ),
            PortalError::TooManyDevices { have, limit } => format!(
                "На этом тарифе можно не больше {limit} устройств, а у вас {have}. Удалите лишние устройства или выберите тариф побольше."
            ),
            PortalError::DowngradeWhileActive => {
                "Сменить на более дешёвый тариф можно после окончания текущей подписки.".into()
            }
            PortalError::TrialUsed => {
                "Пробный период уже использован или у вас уже есть подписка.".into()
            }
            PortalError::TrialDisabled => "Пробный период сейчас недоступен.".into(),
            PortalError::InvalidInput(msg) => msg.clone(),
            PortalError::PaymentProviderUnavailable => {
                "Этот способ оплаты сейчас недоступен. Попробуйте другой способ или повторите позже."
                    .into()
            }
            PortalError::Control(_) => {
                "Сервис управления устройствами временно недоступен. Попробуйте через минуту.".into()
            }
            PortalError::Internal(_) => "Что-то пошло не так. Попробуйте ещё раз чуть позже.".into(),
        }
    }

    /// Stable code for logs and metrics.
    pub fn code(&self) -> &'static str {
        match self {
            PortalError::NotFound => "not_found",
            PortalError::Forbidden => "forbidden",
            PortalError::Blocked => "blocked",
            PortalError::RegistrationClosed => "registration_closed",
            PortalError::InsufficientFunds { .. } => "insufficient_funds",
            PortalError::NoActiveSubscription => "no_active_subscription",
            PortalError::DeviceLimit { .. } => "device_limit",
            PortalError::TooManyDevices { .. } => "too_many_devices",
            PortalError::DowngradeWhileActive => "downgrade_while_active",
            PortalError::TrialUsed => "trial_used",
            PortalError::TrialDisabled => "trial_disabled",
            PortalError::InvalidInput(_) => "invalid_input",
            PortalError::PaymentProviderUnavailable => "payment_provider_unavailable",
            PortalError::Control(_) => "control_plane",
            PortalError::Internal(_) => "internal",
        }
    }

    pub(crate) fn invalid(msg: impl Into<String>) -> Self {
        PortalError::InvalidInput(msg.into())
    }
}

impl From<rusqlite::Error> for PortalError {
    fn from(e: rusqlite::Error) -> Self {
        tracing::error!(error = %e, code = "internal", "database error");
        PortalError::Internal(format!("database: {e}"))
    }
}

impl From<ControlError> for PortalError {
    fn from(e: ControlError) -> Self {
        tracing::warn!(error = %e, code = "control_plane", "control plane call failed");
        PortalError::Control(e.to_string())
    }
}

pub type PortalResult<T> = Result<T, PortalError>;

/// Source of «now» (Unix seconds). Tests use a manual clock.
#[derive(Clone, Debug)]
pub enum Clock {
    System,
    Manual(Arc<AtomicI64>),
}

impl Clock {
    pub fn manual(start: i64) -> Self {
        Clock::Manual(Arc::new(AtomicI64::new(start)))
    }

    pub fn now(&self) -> i64 {
        match self {
            Clock::System => crate::util::unix_now(),
            Clock::Manual(t) => t.load(Ordering::SeqCst),
        }
    }

    /// Manual clocks only; no effect on the system clock.
    pub fn set(&self, t: i64) {
        if let Clock::Manual(a) = self {
            a.store(t, Ordering::SeqCst);
        }
    }

    pub fn advance(&self, secs: i64) {
        if let Clock::Manual(a) = self {
            a.fetch_add(secs, Ordering::SeqCst);
        }
    }
}

/// Per-user async locks.
#[derive(Default)]
pub struct UserLocks {
    map: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
}

impl UserLocks {
    pub async fn lock(&self, user_id: i64) -> tokio::sync::OwnedMutexGuard<()> {
        let m = {
            let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
            if map.len() > 4096 {
                map.retain(|_, v| Arc::strong_count(v) > 1);
            }
            map.entry(user_id).or_default().clone()
        };
        m.lock_owned().await
    }
}

/// A page of results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// 1-based.
    pub page: u32,
    pub per_page: u32,
    pub total: i64,
}

impl<T> Page<T> {
    pub fn pages(&self) -> u32 {
        if self.per_page == 0 {
            return 1;
        }
        (self.total.max(0) as u64)
            .div_ceil(self.per_page as u64)
            .max(1) as u32
    }

    pub(crate) fn offset(page: u32, per_page: u32) -> i64 {
        (page.max(1) as i64 - 1) * per_page as i64
    }
}

/// Everything [`Portal`] needs.
pub struct PortalDeps {
    pub db: Db,
    pub config: PortalConfig,
    pub control: Arc<dyn ControlPlane>,
    pub telegram: BotApi,
    pub cryptobot: Option<CryptoBot>,
    pub clock: Clock,
}

/// The domain facade.
pub struct Portal {
    db: Db,
    config: PortalConfig,
    control: Arc<dyn ControlPlane>,
    telegram: BotApi,
    cryptobot: Option<CryptoBot>,
    clock: Clock,
    settings_cache: RwLock<Option<Settings>>,
    locks: UserLocks,
}

impl std::fmt::Debug for Portal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Portal").finish_non_exhaustive()
    }
}

impl Portal {
    pub fn new(deps: PortalDeps) -> Self {
        Self {
            db: deps.db,
            config: deps.config,
            control: deps.control,
            telegram: deps.telegram,
            cryptobot: deps.cryptobot,
            clock: deps.clock,
            settings_cache: RwLock::new(None),
            locks: UserLocks::default(),
        }
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    pub fn config(&self) -> &PortalConfig {
        &self.config
    }

    pub fn control(&self) -> &Arc<dyn ControlPlane> {
        &self.control
    }

    pub fn telegram(&self) -> &BotApi {
        &self.telegram
    }

    pub fn cryptobot(&self) -> Option<&CryptoBot> {
        self.cryptobot.as_ref()
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn now(&self) -> i64 {
        self.clock.now()
    }

    /// Value from the `kv` table (bot offset, cached APK `file_id`, …).
    pub async fn kv_get(&self, key: &str) -> PortalResult<Option<String>> {
        Ok(self.db.kv_get(key)?)
    }

    pub async fn kv_set(&self, key: &str, value: &str) -> PortalResult<()> {
        Ok(self.db.kv_set(key, value)?)
    }

    pub async fn kv_delete(&self, key: &str) -> PortalResult<()> {
        Ok(self.db.kv_delete(key)?)
    }
}

/// Audit actor for an administrator.
pub fn admin_actor(admin: &User) -> String {
    format!("admin:{}", admin.tg_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_has_a_russian_message_and_code() {
        let all = [
            PortalError::NotFound,
            PortalError::Forbidden,
            PortalError::Blocked,
            PortalError::RegistrationClosed,
            PortalError::InsufficientFunds {
                missing: Money::rubles(49),
            },
            PortalError::NoActiveSubscription,
            PortalError::DeviceLimit { limit: 3 },
            PortalError::TooManyDevices { have: 5, limit: 3 },
            PortalError::DowngradeWhileActive,
            PortalError::TrialUsed,
            PortalError::TrialDisabled,
            PortalError::InvalidInput("Имя слишком длинное".into()),
            PortalError::PaymentProviderUnavailable,
            PortalError::Control("connection refused 127.0.0.1:7800".into()),
            PortalError::Internal("database: disk I/O error".into()),
        ];
        let mut codes = std::collections::HashSet::new();
        for e in &all {
            let m = e.user_message();
            assert!(
                m.chars()
                    .any(|c| ('а'..='я').contains(&c.to_lowercase().next().unwrap())),
                "{m}"
            );
            assert!(codes.insert(e.code()));
        }
        assert_eq!(
            all[4].user_message(),
            "Недостаточно средств на балансе: не хватает 49\u{a0}₽. Пополните баланс и повторите."
        );
        // Internals never reach the user.
        assert!(!all[13].user_message().contains("7800"));
        assert!(!all[14].user_message().contains("disk"));
        assert_eq!(all[11].user_message(), "Имя слишком длинное");
        assert!(all[7].user_message().contains('5') && all[7].user_message().contains('3'));
    }

    #[test]
    fn manual_clock_and_pages() {
        let c = Clock::manual(100);
        c.advance(5);
        assert_eq!(c.now(), 105);
        c.set(7);
        assert_eq!(c.now(), 7);
        let p: Page<u8> = Page {
            items: vec![],
            page: 1,
            per_page: 50,
            total: 101,
        };
        assert_eq!(p.pages(), 3);
        assert_eq!(Page::<u8>::offset(3, 50), 100);
        assert_eq!(Page::<u8>::offset(0, 50), 0);
    }

    #[tokio::test]
    async fn user_locks_serialise() {
        let locks = Arc::new(UserLocks::default());
        let g = locks.lock(1).await;
        let l2 = locks.clone();
        let other = tokio::spawn(async move {
            let _g = l2.lock(2).await; // another user is not blocked
        });
        other.await.unwrap();
        let l3 = locks.clone();
        let same = tokio::spawn(async move {
            let _g = l3.lock(1).await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!same.is_finished());
        drop(g);
        same.await.unwrap();
    }
}
