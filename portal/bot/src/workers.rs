//! Background senders: notifications (outbox), broadcasts, deletion of
//! messages with keys. Each has a «one pass» function (used by tests and
//! callable from anywhere) and a loop that runs until shutdown.

use std::time::Duration;

use nyqorix_portal_core::domain::{BroadcastStatus, Notification, PortalError};
use nyqorix_portal_core::telegram::{InlineKeyboardMarkup, SendOptions, TelegramError};
use tokio::sync::watch;

use crate::callback::{Callback, Section};
use crate::runtime::Bot;
use crate::screens::btn;
use crate::texts::{esc, notification_text};

/// Broadcast pace: at most 25 messages per second (design §8).
pub const BROADCAST_INTERVAL: Duration = Duration::from_millis(40);
/// How often the outbox is polled when nobody wakes the sender.
pub const OUTBOX_POLL: Duration = Duration::from_secs(3);
/// How often queued broadcasts are looked for.
pub const BROADCAST_POLL: Duration = Duration::from_secs(5);
/// How often due deletions are looked for.
pub const DELETE_POLL: Duration = Duration::from_secs(20);
/// Pause between outbox messages (keeps well under Telegram's limits).
const OUTBOX_GAP: Duration = Duration::from_millis(35);
/// Retries of one broadcast recipient after `429` with a long `retry_after`.
const BROADCAST_RETRIES: u32 = 3;

/// Result of one outbox pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutboxPass {
    pub sent: u32,
    pub failed: u32,
    /// Telegram asked to slow down: stop and come back later.
    pub throttled: bool,
}

/// What a broadcast run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BroadcastReport {
    pub id: i64,
    pub sent: i64,
    pub failed: i64,
    /// Stopped early: cancelled by an administrator or shutdown.
    pub interrupted: bool,
}

fn notification_markup(n: &Notification) -> Option<InlineKeyboardMarkup> {
    let row = match n {
        Notification::PaymentPaid { .. } => vec![
            btn("⭐ Подписка", Callback::Menu(Section::Sub)),
            btn("« Меню", Callback::Menu(Section::Main)),
        ],
        Notification::SubExpiring { .. } | Notification::SubExpired {} => {
            vec![btn("🔄 Продлить подписку", Callback::Menu(Section::Sub))]
        }
        Notification::DevicesResumed {} | Notification::SubRenewed { .. } => {
            vec![btn("📱 Устройства", Callback::Menu(Section::Devices))]
        }
        _ => return None,
    };
    Some(InlineKeyboardMarkup::new(vec![row]))
}

fn shutting_down(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow()
}

/// Sleeps `d`; `true` when shutdown was requested meanwhile.
async fn sleep_or_stop(d: Duration, stop: &mut watch::Receiver<bool>) -> bool {
    if shutting_down(stop) {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(d) => shutting_down(stop),
        r = stop.changed() => r.is_err() || shutting_down(stop),
    }
}

impl Bot {
    /// Sends up to `limit` pending notifications.
    pub async fn send_outbox_once(&self, limit: u32) -> Result<OutboxPass, PortalError> {
        let portal = &self.app().portal;
        let tg = &self.app().telegram;
        let items = portal.next_batch(limit).await?;
        if items.is_empty() {
            return Ok(OutboxPass::default());
        }
        let s = portal.settings().await?;
        let mut pass = OutboxPass::default();
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(OUTBOX_GAP).await;
            }
            let text = notification_text(&item.notification, &s);
            let opts = match notification_markup(&item.notification) {
                Some(m) => SendOptions::markup(m),
                None => SendOptions::default(),
            };
            match tg.send_message(item.tg_id, &text, &opts).await {
                Ok(_) => {
                    portal.mark_sent(item.id).await?;
                    pass.sent += 1;
                }
                Err(TelegramError::BotBlocked) => {
                    portal.set_bot_blocked(item.user_id, true).await?;
                    portal
                        .mark_failed(item.id, "the user blocked the bot", true)
                        .await?;
                    pass.failed += 1;
                }
                Err(TelegramError::RetryAfter(_)) => {
                    // Not this item's fault: keep it as is and slow down.
                    pass.throttled = true;
                    break;
                }
                Err(e) => {
                    tracing::warn!(outbox_id = item.id, error = %e, "notification not sent");
                    portal.mark_failed(item.id, &e.to_string(), false).await?;
                    pass.failed += 1;
                }
            }
        }
        Ok(pass)
    }

    /// Outbox loop: sends whenever woken ([`Bot::wake_outbox`]) or every
    /// few seconds.
    pub async fn run_outbox(&self, mut stop: watch::Receiver<bool>) {
        loop {
            if shutting_down(&stop) {
                break;
            }
            let wait = match self.send_outbox_once(50).await {
                Ok(p) if p.throttled => Duration::from_secs(10),
                // A full batch without errors: more may be waiting.
                Ok(p) if p.sent == 50 => Duration::ZERO,
                Ok(_) => OUTBOX_POLL,
                Err(e) => {
                    tracing::warn!(code = e.code(), error = %e, "outbox pass failed");
                    OUTBOX_POLL
                }
            };
            if wait.is_zero() {
                continue;
            }
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.inner.outbox_wake.notified() => {}
                r = stop.changed() => if r.is_err() { break },
            }
        }
    }

    /// Works on the oldest queued or running broadcast until it is done,
    /// cancelled, or shutdown is requested. Progress (the last recipient
    /// and the counters) is saved after every message, so a restart
    /// resumes exactly where it stopped. `None` when there is nothing to do.
    pub async fn run_active_broadcast(
        &self,
        stop: &mut watch::Receiver<bool>,
    ) -> Result<Option<BroadcastReport>, PortalError> {
        let portal = &self.app().portal;
        let Some(b) = portal.active_broadcast().await? else {
            return Ok(None);
        };
        let text = broadcast_text(&b.text);
        let mut report = BroadcastReport {
            id: b.id,
            ..Default::default()
        };
        let mut cursor = b.cursor_user_id;
        let mut pace = tokio::time::interval(BROADCAST_INTERVAL);
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut since_check = 0u32;
        tracing::info!(broadcast = b.id, cursor, "broadcast: sending");
        loop {
            let batch = portal.broadcast_recipients(cursor, 100).await?;
            if batch.is_empty() {
                portal.finish_broadcast(b.id).await?;
                tracing::info!(
                    broadcast = b.id,
                    sent = report.sent,
                    failed = report.failed,
                    "broadcast: done"
                );
                return Ok(Some(report));
            }
            for (user_id, tg_id) in batch {
                if shutting_down(stop) {
                    report.interrupted = true;
                    return Ok(Some(report));
                }
                since_check += 1;
                if since_check >= 25 {
                    since_check = 0;
                    if portal.broadcast(b.id).await?.status == BroadcastStatus::Cancelled {
                        report.interrupted = true;
                        return Ok(Some(report));
                    }
                }
                pace.tick().await;
                let mut attempt = 0;
                let ok = loop {
                    match self
                        .app()
                        .telegram
                        .send_message(tg_id, &text, &SendOptions::default())
                        .await
                    {
                        Ok(_) => break true,
                        Err(TelegramError::BotBlocked) => {
                            portal.set_bot_blocked(user_id, true).await?;
                            break false;
                        }
                        Err(TelegramError::RetryAfter(wait)) if attempt < BROADCAST_RETRIES => {
                            attempt += 1;
                            tracing::warn!(wait_s = wait, "broadcast: rate limited, waiting");
                            if sleep_or_stop(Duration::from_secs(wait.min(600)), stop).await {
                                report.interrupted = true;
                                return Ok(Some(report));
                            }
                        }
                        Err(e) => {
                            tracing::debug!(error = %e, "broadcast: message not delivered");
                            break false;
                        }
                    }
                };
                let (ds, df) = if ok { (1, 0) } else { (0, 1) };
                report.sent += ds;
                report.failed += df;
                cursor = user_id;
                portal.broadcast_progress(b.id, cursor, ds, df).await?;
            }
        }
    }

    /// Broadcast loop.
    pub async fn run_broadcasts(&self, mut stop: watch::Receiver<bool>) {
        loop {
            if shutting_down(&stop) {
                break;
            }
            let wait = match self.run_active_broadcast(&mut stop).await {
                // Finished or cancelled: look for the next one right away.
                Ok(Some(_)) => Duration::from_millis(200),
                Ok(None) => BROADCAST_POLL,
                Err(e) => {
                    tracing::warn!(code = e.code(), error = %e, "broadcast pass failed");
                    BROADCAST_POLL
                }
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.inner.broadcast_wake.notified() => {}
                r = stop.changed() => if r.is_err() { break },
            }
        }
    }

    /// Deletes messages with keys whose time has come. Returns how many
    /// entries were handled.
    pub async fn delete_due_once(&self, limit: u32) -> Result<usize, PortalError> {
        let portal = &self.app().portal;
        let due = portal.due_deletes(portal.now(), limit).await?;
        let mut done = 0;
        for (chat, mid) in due {
            match self.app().telegram.delete_message(chat, mid).await {
                // Deleted, or already gone / too old: forget it either way.
                Ok(_) | Err(TelegramError::BotBlocked) | Err(TelegramError::Api { .. }) => {
                    portal.remove_scheduled_delete(chat, mid).await?;
                    done += 1;
                }
                Err(TelegramError::RetryAfter(_)) => break,
                // Network trouble: try again on the next pass.
                Err(e) => {
                    tracing::warn!(error = %e, "could not delete a message with keys; will retry");
                }
            }
        }
        Ok(done)
    }

    /// Deleter loop.
    pub async fn run_deleter(&self, mut stop: watch::Receiver<bool>) {
        loop {
            if shutting_down(&stop) {
                break;
            }
            if let Err(e) = self.delete_due_once(200).await {
                tracing::warn!(code = e.code(), error = %e, "deleting key messages failed");
            }
            if sleep_or_stop(DELETE_POLL, &mut stop).await {
                break;
            }
        }
    }
}

/// A broadcast as the users see it (plain text from the admin, escaped).
pub fn broadcast_text(text: &str) -> String {
    esc(text)
}
