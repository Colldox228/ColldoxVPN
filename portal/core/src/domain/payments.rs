//! Top-ups: payment state machine, crediting, referral and welcome
//! bonuses, refunds (design §6 «Пополнение», «Рефералы»).
//!
//! ```text
//! pending ──mark_paid──► paid ──admin_refund──► refunded
//!    │                    ▲
//!    ├─(provider error)─► failed ─┐   money that really arrived is
//!    └─(timeout)────────► expired ┴── always credited (late webhook)
//! ```
//!
//! [`Portal::mark_paid`] is idempotent: the status check, the ledger row
//! (unique `(user_id, 'topup', payment_id)`), the bonuses and the
//! notifications are one transaction, so a repeated webhook or
//! `successful_payment` never credits twice.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use super::billing::{ledger_append, LedgerKind};
use super::outbox::{self, Notification};
use super::users::{load_user, require_user, User};
use super::{admin_actor, Page, Portal, PortalError, PortalResult};
use crate::db::DbResult;
use crate::money::Money;
use crate::payments::cryptobot::{CreateInvoice, CryptoBot, Invoice, INVOICE_TTL_S};
use crate::payments::stars;
use crate::telegram::InvoiceParams;
use crate::util::DAY;

/// Unfinished payments a user may open per hour.
pub const MAX_PENDING_PER_HOUR: i64 = 20;
/// CryptoBot payments are polled while younger than this (2 h).
pub const CRYPTOBOT_POLL_WINDOW_S: i64 = 2 * 3600;
/// Unpaid Stars invoices expire after a day (pre-checkout refuses them).
pub const STARS_PENDING_TTL_S: i64 = DAY;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Stars,
    Cryptobot,
    Manual,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Stars => "stars",
            Provider::Cryptobot => "cryptobot",
            Provider::Manual => "manual",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "stars" => Some(Provider::Stars),
            "cryptobot" | "cb" => Some(Provider::Cryptobot),
            "manual" => Some(Provider::Manual),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Provider::Stars => "Telegram Stars",
            Provider::Cryptobot => "CryptoBot",
            Provider::Manual => "Вручную",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaymentStatus {
    Pending,
    Paid,
    Failed,
    Expired,
    Refunded,
}

impl PaymentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PaymentStatus::Pending => "pending",
            PaymentStatus::Paid => "paid",
            PaymentStatus::Failed => "failed",
            PaymentStatus::Expired => "expired",
            PaymentStatus::Refunded => "refunded",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => PaymentStatus::Pending,
            "paid" => PaymentStatus::Paid,
            "failed" => PaymentStatus::Failed,
            "expired" => PaymentStatus::Expired,
            "refunded" => PaymentStatus::Refunded,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            PaymentStatus::Pending => "Ожидает оплаты",
            PaymentStatus::Paid => "Оплачен",
            PaymentStatus::Failed => "Ошибка",
            PaymentStatus::Expired => "Истёк",
            PaymentStatus::Refunded => "Возвращён",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Payment {
    /// UUID; also the invoice payload.
    pub id: String,
    pub user_id: i64,
    pub provider: Provider,
    /// Credited to the balance when paid.
    pub amount: Money,
    /// «120 XTR», «2.10 USDT», «300.00 RUB».
    pub provider_amount: String,
    pub status: PaymentStatus,
    /// `telegram_payment_charge_id` or the CryptoBot invoice id.
    pub provider_ref: Option<String>,
    /// CryptoBot payment link.
    pub pay_url: Option<String>,
    pub created_at: i64,
    pub paid_at: Option<i64>,
    pub refunded_at: Option<i64>,
    /// Stars to pay (Stars payments).
    pub stars: Option<i64>,
}

/// What the provider reported, checked against the payment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmountCheck {
    /// `successful_payment`: currency must be `XTR`, total = stars.
    Stars { currency: String, total_amount: i64 },
    /// CryptoBot fiat invoice: fiat currency and amount.
    Fiat { currency: String, amount: Money },
    /// Nothing to compare (trusted internal source).
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PaidOutcome {
    /// `false` for a repeated delivery (nothing was credited this time).
    pub newly_paid: bool,
    pub payment: Payment,
    /// Credited by this call.
    pub credited: Money,
    /// Payer's balance after this call.
    pub balance: Money,
    /// `(referrer user id, bonus)`.
    pub referrer_bonus: Option<(i64, Money)>,
    pub welcome_bonus: Option<Money>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaymentFilter {
    pub user_id: Option<i64>,
    pub status: Option<PaymentStatus>,
    pub provider: Option<Provider>,
    /// 1-based; 0 is treated as 1.
    pub page: u32,
    /// 0 → 50.
    pub per_page: u32,
}

const PAYMENT_COLS: &str = "id, user_id, provider, amount_minor, provider_amount, status, \
    provider_ref, pay_url, created_at, paid_at, refunded_at";

fn row_to_payment(r: &Row<'_>) -> rusqlite::Result<Payment> {
    let provider: String = r.get(2)?;
    let status: String = r.get(5)?;
    let provider = Provider::parse(&provider).unwrap_or(Provider::Manual);
    let provider_amount: String = r.get(4)?;
    Ok(Payment {
        id: r.get(0)?,
        user_id: r.get(1)?,
        provider,
        amount: Money::from_minor(r.get(3)?),
        stars: (provider == Provider::Stars)
            .then(|| stars::parse_provider_amount(&provider_amount))
            .flatten(),
        provider_amount,
        status: PaymentStatus::parse(&status).unwrap_or(PaymentStatus::Failed),
        provider_ref: r.get(6)?,
        pay_url: r.get(7)?,
        created_at: r.get(8)?,
        paid_at: r.get(9)?,
        refunded_at: r.get(10)?,
    })
}

pub(crate) fn load_payment(c: &Connection, id: &str) -> DbResult<Option<Payment>> {
    c.query_row(
        &format!("SELECT {PAYMENT_COLS} FROM payments WHERE id = ?1"),
        params![id],
        row_to_payment,
    )
    .optional()
}

/// Payment ids are UUIDs: anything else is refused before touching the DB.
fn valid_payment_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok()
}

impl Portal {
    /// Opens a top-up: a pending payment (Stars: with the number of stars;
    /// CryptoBot: with the invoice link).
    pub async fn create_topup(
        &self,
        user_id: i64,
        amount: Money,
        provider: Provider,
    ) -> PortalResult<Payment> {
        let s = self.settings().await?;
        let (min, max) = (s.topup_min(), s.topup_max());
        if amount < min || amount > max {
            return Err(PortalError::invalid(format!(
                "Сумма пополнения — от {min} до {max}"
            )));
        }
        let cfg = &self.config().payments;
        match provider {
            Provider::Stars if !cfg.stars.enabled => {
                return Err(PortalError::PaymentProviderUnavailable)
            }
            Provider::Cryptobot if !cfg.cryptobot.enabled || self.cryptobot().is_none() => {
                return Err(PortalError::PaymentProviderUnavailable)
            }
            Provider::Manual => {
                return Err(PortalError::invalid(
                    "Ручное пополнение выполняет администратор",
                ))
            }
            _ => {}
        }
        let now = self.now();
        let id = uuid::Uuid::new_v4().to_string();
        let stars_n = stars::stars_for(amount, s.stars_rate_minor);
        let provider_amount = match provider {
            Provider::Stars => stars::provider_amount(stars_n),
            _ => format!("{} {}", amount.to_decimal_string(), self.config().currency),
        };
        self.db().tx(|tx| {
            let user = require_user(tx, user_id)?;
            if user.blocked {
                return Err(PortalError::Blocked);
            }
            let recent: i64 = tx.query_row(
                "SELECT COUNT(*) FROM payments WHERE user_id = ?1 AND status = 'pending' AND created_at > ?2",
                params![user_id, now - 3600],
                |r| r.get(0),
            )?;
            if recent >= MAX_PENDING_PER_HOUR {
                return Err(PortalError::invalid(
                    "Слишком много неоплаченных счетов. Оплатите один из них или попробуйте через час.",
                ));
            }
            tx.execute(
                "INSERT INTO payments (id, user_id, provider, amount_minor, provider_amount, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
                params![id, user_id, provider.as_str(), amount.minor(), provider_amount, now],
            )?;
            Ok(())
        })?;
        if provider == Provider::Cryptobot {
            let cb = self.cryptobot().expect("checked above");
            let req = CreateInvoice {
                amount,
                fiat: self.config().currency.clone(),
                accepted_assets: cfg.cryptobot.assets.clone(),
                payload: id.clone(),
                description: format!("{}: +{} на баланс", s.brand_name, amount),
                expires_in: INVOICE_TTL_S,
            };
            match cb.create_invoice(&req).await {
                Ok(inv) => {
                    let url = inv.url().map(str::to_string);
                    self.db().with(|c| {
                        c.execute(
                            "UPDATE payments SET provider_ref = ?2, pay_url = ?3 WHERE id = ?1",
                            params![id, inv.invoice_id.to_string(), url],
                        )
                    })?;
                }
                Err(e) => {
                    tracing::warn!(payment = %id, error = %e, code = "payment_provider_unavailable", "CryptoBot createInvoice failed");
                    self.db().with(|c| {
                        c.execute(
                            "UPDATE payments SET status = 'failed' WHERE id = ?1",
                            params![id],
                        )
                    })?;
                    return Err(PortalError::PaymentProviderUnavailable);
                }
            }
        }
        self.payment(&id).await
    }

    /// `sendInvoice` / `createInvoiceLink` parameters of a pending Stars
    /// payment (title «Пополнение баланса», payload = payment id, `XTR`,
    /// empty `provider_token`).
    pub async fn stars_invoice(&self, payment: &Payment) -> PortalResult<InvoiceParams> {
        if payment.provider != Provider::Stars {
            return Err(PortalError::invalid(
                "Этот счёт оплачивается другим способом.",
            ));
        }
        if payment.status != PaymentStatus::Pending {
            return Err(PortalError::invalid(
                "Счёт уже оплачен или устарел. Создайте новый.",
            ));
        }
        let stars_n = payment
            .stars
            .ok_or_else(|| PortalError::Internal("Stars payment without a star amount".into()))?;
        let brand = self.settings().await?.brand_name;
        Ok(stars::invoice_params(
            &payment.id,
            payment.amount,
            stars_n,
            &brand,
        ))
    }

    pub async fn payment(&self, id: &str) -> PortalResult<Payment> {
        if !valid_payment_id(id) {
            return Err(PortalError::NotFound);
        }
        self.db()
            .with(|c| load_payment(c, id))?
            .ok_or(PortalError::NotFound)
    }

    /// `pre_checkout_query` for Stars: the payment exists, is pending,
    /// belongs to this Telegram user, the amount and currency match and the
    /// user is not blocked. The error's `user_message()` is the reason for
    /// `answerPreCheckoutQuery(ok = false)`.
    pub async fn stars_precheck(
        &self,
        payment_id: &str,
        total_amount: i64,
        currency: &str,
        tg_id: i64,
    ) -> PortalResult<()> {
        let p = if valid_payment_id(payment_id) {
            self.db().with(|c| load_payment(c, payment_id))?
        } else {
            None
        };
        let p = p.ok_or_else(|| PortalError::invalid("Счёт не найден. Создайте новый в боте."))?;
        if p.provider != Provider::Stars {
            return Err(PortalError::invalid(
                "Этот счёт оплачивается другим способом.",
            ));
        }
        if p.status != PaymentStatus::Pending {
            return Err(PortalError::invalid(
                "Счёт уже оплачен или устарел. Создайте новый.",
            ));
        }
        let user = self.user_by_id(p.user_id).await?;
        if user.tg_id != tg_id {
            return Err(PortalError::invalid(
                "Этот счёт выставлен другому пользователю.",
            ));
        }
        if user.blocked {
            return Err(PortalError::Blocked);
        }
        if !p
            .stars
            .is_some_and(|s| stars::amount_matches(s, currency, total_amount))
        {
            return Err(PortalError::invalid(
                "Сумма счёта не совпадает. Создайте новый счёт.",
            ));
        }
        Ok(())
    }

    /// Marks a payment paid and credits it (once). Bonuses: the referrer
    /// gets `floor(amount · referral_percent / 100)` for every paid top-up of
    /// the invited user (Stars, CryptoBot); the invited user gets the welcome
    /// bonus with the first paid top-up. Notifications go to the outbox in
    /// the same transaction — callers do not send their own.
    pub async fn mark_paid(
        &self,
        provider: Provider,
        payment_id: &str,
        provider_ref: &str,
        check: AmountCheck,
    ) -> PortalResult<PaidOutcome> {
        if !valid_payment_id(payment_id) {
            return Err(PortalError::NotFound);
        }
        let provider_ref = provider_ref.trim();
        if provider_ref.is_empty() || provider_ref.len() > 255 {
            return Err(PortalError::invalid("provider reference is missing"));
        }
        let s = self.settings().await?;
        let now = self.now();
        let currency = self.config().currency.clone();
        let out = self.db().tx(|tx| -> PortalResult<PaidOutcome> {
            let p = load_payment(tx, payment_id)?.ok_or(PortalError::NotFound)?;
            if p.provider != provider {
                return Err(PortalError::invalid("payment provider mismatch"));
            }
            if matches!(p.status, PaymentStatus::Paid | PaymentStatus::Refunded) {
                let balance = require_user(tx, p.user_id)?.balance;
                return Ok(PaidOutcome {
                    newly_paid: false,
                    payment: p,
                    credited: Money::ZERO,
                    balance,
                    referrer_bonus: None,
                    welcome_bonus: None,
                });
            }
            let amount_ok = match &check {
                AmountCheck::Stars {
                    currency,
                    total_amount,
                } => p
                    .stars
                    .is_some_and(|st| stars::amount_matches(st, currency, *total_amount)),
                AmountCheck::Fiat {
                    currency: cur,
                    amount,
                } => *cur == currency && *amount == p.amount,
                AmountCheck::Skip => true,
            };
            if !amount_ok {
                tracing::error!(payment = %payment_id, code = "amount_mismatch", "paid amount does not match the payment; not credited");
                return Err(PortalError::invalid("paid amount does not match the invoice"));
            }
            if provider == Provider::Cryptobot {
                if let Some(r) = &p.provider_ref {
                    if r != provider_ref {
                        return Err(PortalError::invalid("invoice id does not match the payment"));
                    }
                }
            }
            tx.execute(
                "UPDATE payments SET status = 'paid', provider_ref = ?2, paid_at = ?3 WHERE id = ?1",
                params![payment_id, provider_ref, now],
            )?;
            let mut balance = ledger_append(
                tx,
                p.user_id,
                p.amount,
                LedgerKind::Topup,
                Some(payment_id),
                Some(&format!("{}: {}", provider.label(), p.provider_amount)),
                "system",
                now,
            )?;
            let user = require_user(tx, p.user_id)?;
            let mut referrer_bonus = None;
            let mut welcome_bonus = None;
            if matches!(provider, Provider::Stars | Provider::Cryptobot) {
                if let Some(rid) = user.referrer_id {
                    let referrer = load_user(tx, rid)?;
                    let bonus = Money::from_minor(
                        (p.amount.minor() as i128 * s.referral_percent as i128 / 100) as i64,
                    );
                    if let Some(r) = referrer.filter(|r| !r.blocked) {
                        if bonus.is_positive() {
                            ledger_append(
                                tx,
                                r.id,
                                bonus,
                                LedgerKind::ReferralBonus,
                                Some(payment_id),
                                Some(&format!("{}% от пополнения {}", s.referral_percent, user.display_name())),
                                "system",
                                now,
                            )?;
                            outbox::insert(
                                tx,
                                r.id,
                                &Notification::ReferralBonus {
                                    amount: bonus,
                                    from_name: user.display_name(),
                                },
                                now,
                            )?;
                            referrer_bonus = Some((r.id, bonus));
                        }
                    }
                    if !user.welcome_bonus_paid {
                        tx.execute(
                            "UPDATE users SET welcome_bonus_paid = 1 WHERE id = ?1",
                            params![user.id],
                        )?;
                        let wb = s.welcome_bonus();
                        if wb.is_positive() {
                            balance = ledger_append(
                                tx,
                                user.id,
                                wb,
                                LedgerKind::WelcomeBonus,
                                Some(payment_id),
                                Some("Приветственный бонус"),
                                "system",
                                now,
                            )?;
                            welcome_bonus = Some(wb);
                        }
                    }
                }
            }
            outbox::insert(
                tx,
                user.id,
                &Notification::PaymentPaid {
                    amount: p.amount,
                    balance,
                },
                now,
            )?;
            let payment = load_payment(tx, payment_id)?.ok_or(PortalError::NotFound)?;
            Ok(PaidOutcome {
                newly_paid: true,
                credited: payment.amount,
                payment,
                balance,
                referrer_bonus,
                welcome_bonus,
            })
        })?;
        if out.newly_paid {
            tracing::info!(payment = %payment_id, provider = provider.as_str(), "payment credited");
        }
        Ok(out)
    }

    /// Refunds a Stars payment (`refundStarPayment`) and debits the amount;
    /// the balance may go negative (visible in the admin panel). Bonuses
    /// already paid are not taken back automatically.
    pub async fn admin_refund(&self, admin: &User, payment_id: &str) -> PortalResult<Payment> {
        self.require_admin(admin)?;
        let p = self.payment(payment_id).await?;
        if p.status != PaymentStatus::Paid {
            return Err(PortalError::invalid(
                "Вернуть можно только оплаченный платёж",
            ));
        }
        if p.provider != Provider::Stars {
            return Err(PortalError::invalid(
                "Автоматический возврат есть только для Telegram Stars; CryptoBot возвращается вручную",
            ));
        }
        let charge = p
            .provider_ref
            .clone()
            .ok_or_else(|| PortalError::Internal("paid Stars payment without charge id".into()))?;
        let _g = self.locks.lock(p.user_id).await;
        let user = self.user_by_id(p.user_id).await?;
        // Re-check under the lock.
        if self.payment(payment_id).await?.status != PaymentStatus::Paid {
            return Err(PortalError::invalid("Платёж уже возвращён"));
        }
        self.telegram()
            .refund_star_payment(user.tg_id, &charge)
            .await
            .map_err(|e| {
                tracing::warn!(payment = %payment_id, error = %e, "refundStarPayment failed");
                match e {
                    crate::telegram::TelegramError::Api { description, .. } => {
                        PortalError::invalid(format!("Telegram отказал в возврате: {description}"))
                    }
                    _ => PortalError::PaymentProviderUnavailable,
                }
            })?;
        let now = self.now();
        let actor = admin_actor(admin);
        self.db().tx(|tx| -> PortalResult<()> {
            tx.execute(
                "UPDATE payments SET status = 'refunded', refunded_at = ?2 WHERE id = ?1 AND status = 'paid'",
                params![payment_id, now],
            )?;
            ledger_append(
                tx,
                p.user_id,
                -p.amount,
                LedgerKind::Refund,
                Some(payment_id),
                Some(&format!("Возврат {}", p.provider_amount)),
                &actor,
                now,
            )?;
            outbox::insert(tx, p.user_id, &Notification::Refund { amount: p.amount }, now)?;
            super::audit::insert(
                tx,
                &actor,
                "payment.refund",
                Some(payment_id),
                Some(&p.provider_amount),
                now,
            )?;
            Ok(())
        })?;
        self.payment(payment_id).await
    }

    pub async fn list_payments(&self, f: &PaymentFilter) -> PortalResult<Page<Payment>> {
        let per_page = if f.per_page == 0 {
            50
        } else {
            f.per_page.min(500)
        };
        let page = f.page.max(1);
        let mut conds = vec!["1 = 1".to_string()];
        let mut args: Vec<rusqlite::types::Value> = vec![];
        if let Some(u) = f.user_id {
            args.push(u.into());
            conds.push(format!("user_id = ?{}", args.len()));
        }
        if let Some(st) = f.status {
            args.push(st.as_str().to_string().into());
            conds.push(format!("status = ?{}", args.len()));
        }
        if let Some(p) = f.provider {
            args.push(p.as_str().to_string().into());
            conds.push(format!("provider = ?{}", args.len()));
        }
        let filter = conds.join(" AND ");
        let offset = Page::<Payment>::offset(page, per_page);
        Ok(self.db().with(|c| {
            let total: i64 = c.query_row(
                &format!("SELECT COUNT(*) FROM payments WHERE {filter}"),
                rusqlite::params_from_iter(args.iter()),
                |r| r.get(0),
            )?;
            let mut st = c.prepare(&format!(
                "SELECT {PAYMENT_COLS} FROM payments WHERE {filter}
                 ORDER BY created_at DESC, id LIMIT {per_page} OFFSET {offset}"
            ))?;
            let items = st
                .query_map(rusqlite::params_from_iter(args.iter()), row_to_payment)?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(Page {
                items,
                page,
                per_page,
                total,
            })
        })?)
    }

    /// Applies a CryptoBot invoice (webhook or polling): paid → credited
    /// once; expired → the pending payment expires.
    pub async fn apply_cryptobot_invoice(
        &self,
        inv: &Invoice,
    ) -> PortalResult<Option<PaidOutcome>> {
        let Some(payment_id) = inv.payload.as_deref() else {
            return Ok(None);
        };
        if !valid_payment_id(payment_id) {
            return Ok(None);
        }
        if inv.is_paid() {
            let amount = Money::parse_decimal(&inv.amount)
                .ok_or_else(|| PortalError::invalid("CryptoBot amount is not a number"))?;
            let currency = inv.fiat.clone().unwrap_or_default();
            let out = self
                .mark_paid(
                    Provider::Cryptobot,
                    payment_id,
                    &inv.invoice_id.to_string(),
                    AmountCheck::Fiat { currency, amount },
                )
                .await?;
            if out.newly_paid {
                let pa = inv.provider_amount();
                self.db().with(|c| {
                    c.execute(
                        "UPDATE payments SET provider_amount = ?2 WHERE id = ?1",
                        params![payment_id, pa],
                    )
                })?;
            }
            return Ok(Some(out));
        }
        if inv.is_expired() {
            self.db().with(|c| {
                c.execute(
                    "UPDATE payments SET status = 'expired' WHERE id = ?1 AND status = 'pending' AND provider = 'cryptobot'",
                    params![payment_id],
                )
            })?;
        }
        Ok(None)
    }

    /// `POST /pay/cryptobot`: verifies the signature over the raw body and
    /// applies `invoice_paid`. A bad signature is `Forbidden`.
    pub async fn cryptobot_webhook(
        &self,
        body: &[u8],
        signature: &str,
    ) -> PortalResult<Option<PaidOutcome>> {
        let cb = self
            .cryptobot()
            .ok_or(PortalError::PaymentProviderUnavailable)?;
        if !cb.verify_webhook(body, signature) {
            tracing::warn!(
                code = "bad_signature",
                "CryptoBot webhook with a wrong signature"
            );
            return Err(PortalError::Forbidden);
        }
        let upd = CryptoBot::parse_webhook(body)
            .map_err(|e| PortalError::invalid(format!("webhook body: {e}")))?;
        if upd.update_type != "invoice_paid" {
            return Ok(None);
        }
        self.apply_cryptobot_invoice(&upd.payload).await
    }

    /// Polls `getInvoices` for pending CryptoBot payments younger than 2 h;
    /// returns how many were newly paid.
    pub async fn poll_cryptobot(&self, now: i64) -> PortalResult<u32> {
        let Some(cb) = self.cryptobot() else {
            return Ok(0);
        };
        let ids: Vec<i64> = self.db().with(|c| {
            let mut st = c.prepare(
                "SELECT provider_ref FROM payments WHERE provider = 'cryptobot' AND status = 'pending'
                 AND provider_ref IS NOT NULL AND created_at > ?1 ORDER BY created_at LIMIT 1000",
            )?;
            let v = st
                .query_map(params![now - CRYPTOBOT_POLL_WINDOW_S], |r| r.get::<_, String>(0))?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(v.into_iter().filter_map(|s| s.parse().ok()).collect())
        })?;
        let mut paid = 0;
        if !ids.is_empty() {
            let invoices = cb.get_invoices(&ids).await.map_err(|e| {
                tracing::warn!(error = %e, "CryptoBot getInvoices failed");
                PortalError::PaymentProviderUnavailable
            })?;
            for inv in &invoices {
                match self.apply_cryptobot_invoice(inv).await {
                    Ok(Some(o)) if o.newly_paid => paid += 1,
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(invoice = inv.invoice_id, code = e.code(), error = %e, "CryptoBot invoice not applied")
                    }
                }
            }
        }
        Ok(paid)
    }

    /// Expires stale pending payments (Stars after a day, CryptoBot after
    /// the polling window). Returns the number changed.
    pub(crate) fn expire_stale_payments(&self, now: i64) -> PortalResult<usize> {
        Ok(self.db().with(|c| {
            c.execute(
                "UPDATE payments SET status = 'expired' WHERE status = 'pending' AND
                 ((provider = 'stars' AND created_at <= ?1) OR (provider = 'cryptobot' AND created_at <= ?2))",
                params![now - STARS_PENDING_TTL_S, now - CRYPTOBOT_POLL_WINDOW_S],
            )
        })?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enums_roundtrip() {
        for p in [Provider::Stars, Provider::Cryptobot, Provider::Manual] {
            assert_eq!(Provider::parse(p.as_str()), Some(p));
        }
        assert_eq!(Provider::parse("cb"), Some(Provider::Cryptobot));
        for s in [
            PaymentStatus::Pending,
            PaymentStatus::Paid,
            PaymentStatus::Failed,
            PaymentStatus::Expired,
            PaymentStatus::Refunded,
        ] {
            assert_eq!(PaymentStatus::parse(s.as_str()), Some(s));
        }
        assert!(valid_payment_id(&uuid::Uuid::new_v4().to_string()));
        assert!(!valid_payment_id("1; DROP TABLE"));
    }
}
