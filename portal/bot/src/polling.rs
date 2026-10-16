//! Long polling (`getUpdates`, design §8 «Режимы»): the offset is kept in
//! `kv` (`bot_offset`) and confirmed only after a batch was handled, so an
//! update is never lost on a restart (handling is idempotent where it
//! matters: payments).

use std::time::Duration;

use nyqorix_portal_core::telegram::{TelegramError, Update, POLL_TIMEOUT_S};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::runtime::Bot;

/// `kv` key of the next `getUpdates` offset.
pub const KV_OFFSET: &str = "bot_offset";
const MAX_BACKOFF: Duration = Duration::from_secs(30);

fn update_user(u: &Update) -> i64 {
    u.from_user()
        .map(|f| f.id)
        .or_else(|| u.chat_id())
        .unwrap_or(0)
}

impl Bot {
    /// Handles a batch of updates: the updates of one user in order, users
    /// in parallel. Returns when all are handled.
    pub async fn process_batch(&self, updates: Vec<Update>) {
        let mut groups: Vec<(i64, Vec<Update>)> = Vec::new();
        for u in updates {
            let key = update_user(&u);
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => v.push(u),
                None => groups.push((key, vec![u])),
            }
        }
        let mut set = JoinSet::new();
        for (_, ups) in groups {
            let bot = self.clone();
            set.spawn(async move {
                for u in ups {
                    bot.handle_update(u).await;
                }
            });
        }
        while let Some(r) = set.join_next().await {
            if let Err(e) = r {
                tracing::error!(error = %e, "an update handler panicked");
            }
        }
    }

    /// The saved offset (`None` on the first start).
    pub async fn saved_offset(&self) -> Option<i64> {
        self.app()
            .portal
            .kv_get(KV_OFFSET)
            .await
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
    }

    /// One `getUpdates` round: fetch, handle, confirm. Returns the number
    /// of updates handled.
    pub async fn poll_once(&self, timeout_s: u32) -> Result<usize, TelegramError> {
        let offset = self.saved_offset().await;
        let updates = self.app().telegram.get_updates(offset, timeout_s).await?;
        let Some(last) = updates.iter().map(|u| u.update_id).max() else {
            return Ok(0);
        };
        let n = updates.len();
        self.process_batch(updates).await;
        if let Err(e) = self
            .app()
            .portal
            .kv_set(KV_OFFSET, &(last + 1).to_string())
            .await
        {
            tracing::error!(code = e.code(), "could not save the bot offset");
        }
        Ok(n)
    }

    /// Polling loop until shutdown. Starts with `deleteWebhook` (a webhook
    /// left from webhook mode would make `getUpdates` fail).
    pub async fn run_polling(&self, mut stop: watch::Receiver<bool>) {
        if let Err(e) = self.app().telegram.delete_webhook(false).await {
            tracing::warn!(error = %e, "deleteWebhook failed");
        }
        tracing::info!(bot = %self.app().bot_username, "Telegram bot: long polling");
        let mut backoff = Duration::from_secs(1);
        loop {
            if *stop.borrow() {
                break;
            }
            let res = tokio::select! {
                r = self.poll_once(POLL_TIMEOUT_S) => r,
                r = stop.changed() => {
                    if r.is_err() || *stop.borrow() { break }
                    continue;
                }
            };
            match res {
                Ok(_) => backoff = Duration::from_secs(1),
                Err(e) => {
                    if matches!(&e, TelegramError::Api { code: 409, .. }) {
                        // A webhook is set: remove it and poll again.
                        let _ = self.app().telegram.delete_webhook(false).await;
                    }
                    tracing::warn!(error = %e, wait_s = backoff.as_secs(), "getUpdates failed");
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        r = stop.changed() => if r.is_err() || *stop.borrow() { break },
                    }
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
        }
        tracing::info!("Telegram bot: polling stopped");
    }
}
