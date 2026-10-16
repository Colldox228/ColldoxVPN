//! Periodic work (design §6, §10): [`tick`] is called about once a minute.
//!
//! One pass: auto-renewals → expiries (suspend devices) → resume retries →
//! reminders (outbox) → metrics sample → CryptoBot polling → expiring stale
//! payments → cleanup of sessions, login tokens and old outbox rows.
//! A failing step is logged and reported; the other steps still run.
//! Deleting messages with keys (`scheduled_deletes`) is done by the bot,
//! which has the Telegram client loop ([`Portal::due_deletes`]).

use std::time::Duration;

use rusqlite::params;
use serde::Serialize;

use crate::domain::billing::SubscriptionTick;
use crate::domain::Portal;
use crate::util::DAY;

/// Metrics are sampled at most this often.
pub const METRICS_INTERVAL_S: i64 = 60;
/// Sent outbox rows are kept this long.
pub const OUTBOX_RETENTION_S: i64 = 30 * DAY;
const KV_METRICS_LAST: &str = "metrics_last_sample";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TickReport {
    pub subscriptions: SubscriptionTick,
    /// Rows written, when a sample was due and succeeded.
    pub metrics_sampled: Option<usize>,
    pub cryptobot_paid: u32,
    pub payments_expired: usize,
    pub cleaned: usize,
    /// Error codes of failed steps (`step: code`).
    pub errors: Vec<String>,
}

/// One scheduler pass at time `now`.
pub async fn tick(portal: &Portal, now: i64) -> TickReport {
    let mut r = TickReport::default();

    match portal.process_subscriptions(now).await {
        Ok(t) => r.subscriptions = t,
        Err(e) => {
            tracing::warn!(code = e.code(), error = %e, "scheduler: subscriptions step failed");
            r.errors.push(format!("subscriptions: {}", e.code()));
        }
    }

    let last: i64 = portal
        .kv_get(KV_METRICS_LAST)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if now - last >= METRICS_INTERVAL_S - 5 || now < last {
        match portal.sample(now).await {
            Ok(n) => {
                r.metrics_sampled = Some(n);
                if let Err(e) = portal.kv_set(KV_METRICS_LAST, &now.to_string()).await {
                    r.errors.push(format!("metrics: {}", e.code()));
                }
            }
            Err(e) => {
                tracing::warn!(code = e.code(), error = %e, "scheduler: metrics sample failed");
                r.errors.push(format!("metrics: {}", e.code()));
            }
        }
    }

    if portal.cryptobot().is_some() {
        match portal.poll_cryptobot(now).await {
            Ok(n) => r.cryptobot_paid = n,
            Err(e) => r.errors.push(format!("cryptobot: {}", e.code())),
        }
    }

    match portal.expire_stale_payments(now) {
        Ok(n) => r.payments_expired = n,
        Err(e) => r.errors.push(format!("payments: {}", e.code())),
    }

    match cleanup(portal, now) {
        Ok(n) => r.cleaned = n,
        Err(e) => r.errors.push(format!("cleanup: {}", e.code())),
    }
    r
}

fn cleanup(portal: &Portal, now: i64) -> Result<usize, crate::domain::PortalError> {
    let mut n = portal.cleanup_login(now)?;
    n += portal.db().with(|c| {
        let a = c.execute(
            "DELETE FROM outbox WHERE (sent_at IS NOT NULL AND sent_at < ?1)
             OR (sent_at IS NULL AND attempts >= ?2 AND created_at < ?1)",
            params![
                now - OUTBOX_RETENTION_S,
                crate::domain::outbox::MAX_ATTEMPTS
            ],
        )?;
        let b = c.execute(
            "DELETE FROM metrics_samples WHERE ts < ?1",
            params![now - crate::domain::metrics::METRICS_RETENTION_S],
        )?;
        // Messages that could not be deleted for a week will never be
        // (Telegram allows deleting for 48 hours).
        let d = c.execute(
            "DELETE FROM scheduled_deletes WHERE delete_at < ?1",
            params![now - 7 * DAY],
        )?;
        Ok(a + b + d)
    })?;
    Ok(n)
}

/// Runs [`tick`] every `every` until `stop` turns `true`.
pub async fn run(portal: &Portal, every: Duration, mut stop: tokio::sync::watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(every);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let r = tick(portal, portal.now()).await;
                let s = &r.subscriptions;
                if s.renewed + s.expired + s.resumed + s.reminders > 0 || r.cryptobot_paid > 0 || !r.errors.is_empty() {
                    tracing::info!(
                        renewed = s.renewed, expired = s.expired, resumed = s.resumed,
                        reminders = s.reminders, cryptobot_paid = r.cryptobot_paid,
                        errors = ?r.errors, "scheduler tick"
                    );
                }
            }
            res = stop.changed() => {
                if res.is_err() || *stop.borrow() {
                    break;
                }
            }
        }
    }
}
