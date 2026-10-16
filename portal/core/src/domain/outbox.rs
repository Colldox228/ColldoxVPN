//! Notifications to users (outbox), scheduled deletion of messages with
//! keys, broadcasts. The bot crate sends; this module only stores and hands
//! out work.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::users::{require_user, User};
use super::{admin_actor, Portal, PortalError, PortalResult};
use crate::db::DbResult;
use crate::money::Money;

/// Delivery attempts before an outbox item is given up.
pub const MAX_ATTEMPTS: i64 = 5;
/// Longest broadcast or admin message (Telegram allows 4096 characters
/// after entity parsing).
pub const MAX_MESSAGE_CHARS: usize = 3500;

/// Outbox `kind` + JSON `payload` (design §7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum Notification {
    PaymentPaid {
        amount: Money,
        balance: Money,
    },
    ReferralBonus {
        amount: Money,
        from_name: String,
    },
    SubExpiring {
        days_left: i64,
        expires_at: i64,
    },
    SubExpired {},
    SubRenewed {
        plan: String,
        expires_at: i64,
        auto: bool,
    },
    DevicesResumed {},
    AdminMessage {
        text: String,
    },
    Refund {
        amount: Money,
    },
}

impl Notification {
    pub fn kind(&self) -> &'static str {
        match self {
            Notification::PaymentPaid { .. } => "payment_paid",
            Notification::ReferralBonus { .. } => "referral_bonus",
            Notification::SubExpiring { .. } => "sub_expiring",
            Notification::SubExpired {} => "sub_expired",
            Notification::SubRenewed { .. } => "sub_renewed",
            Notification::DevicesResumed {} => "devices_resumed",
            Notification::AdminMessage { .. } => "admin_message",
            Notification::Refund { .. } => "refund",
        }
    }

    /// The `payload` column (JSON object).
    pub fn payload_json(&self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v.get("payload").cloned())
            .unwrap_or(Value::Object(Default::default()))
            .to_string()
    }

    /// Back from the `kind` and `payload` columns.
    pub fn from_parts(kind: &str, payload: &str) -> Option<Self> {
        let payload: Value = serde_json::from_str(payload).ok()?;
        serde_json::from_value(serde_json::json!({ "kind": kind, "payload": payload })).ok()
    }
}

pub(crate) fn insert(c: &Connection, user_id: i64, n: &Notification, now: i64) -> DbResult<i64> {
    c.execute(
        "INSERT INTO outbox (user_id, kind, payload, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![user_id, n.kind(), n.payload_json(), now],
    )?;
    Ok(c.last_insert_rowid())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutboxItem {
    pub id: i64,
    pub user_id: i64,
    /// Chat to send to (private chat id = Telegram user id).
    pub tg_id: i64,
    pub notification: Notification,
    pub attempts: u32,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BroadcastStatus {
    Queued,
    Sending,
    Done,
    Cancelled,
}

impl BroadcastStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            BroadcastStatus::Queued => "queued",
            BroadcastStatus::Sending => "sending",
            BroadcastStatus::Done => "done",
            BroadcastStatus::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => BroadcastStatus::Queued,
            "sending" => BroadcastStatus::Sending,
            "done" => BroadcastStatus::Done,
            "cancelled" => BroadcastStatus::Cancelled,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Broadcast {
    pub id: i64,
    pub text: String,
    pub created_by: String,
    pub created_at: i64,
    pub status: BroadcastStatus,
    pub total: i64,
    pub sent: i64,
    pub failed: i64,
    /// Last user id handled (resume point after a restart).
    pub cursor_user_id: i64,
}

const BROADCAST_COLS: &str =
    "id, text, created_by, created_at, status, total, sent, failed, cursor_user_id";

fn row_to_broadcast(r: &Row<'_>) -> rusqlite::Result<Broadcast> {
    let st: String = r.get(4)?;
    Ok(Broadcast {
        id: r.get(0)?,
        text: r.get(1)?,
        created_by: r.get(2)?,
        created_at: r.get(3)?,
        status: BroadcastStatus::parse(&st).unwrap_or(BroadcastStatus::Cancelled),
        total: r.get(5)?,
        sent: r.get(6)?,
        failed: r.get(7)?,
        cursor_user_id: r.get(8)?,
    })
}

fn message_text(text: &str) -> PortalResult<String> {
    let t = text.trim();
    if t.is_empty() || t.chars().count() > MAX_MESSAGE_CHARS {
        return Err(PortalError::invalid(format!(
            "Текст сообщения: от 1 до {MAX_MESSAGE_CHARS} символов"
        )));
    }
    Ok(t.to_string())
}

impl Portal {
    pub async fn enqueue(&self, user_id: i64, n: &Notification) -> PortalResult<i64> {
        let now = self.now();
        Ok(self.db().with(|c| insert(c, user_id, n, now))?)
    }

    /// Unsent notifications, oldest first, skipping users who blocked the
    /// bot. Items that cannot be decoded are given up.
    pub async fn next_batch(&self, limit: u32) -> PortalResult<Vec<OutboxItem>> {
        let rows: Vec<(i64, i64, i64, String, String, i64, i64)> = self.db().with(|c| {
            let mut st = c.prepare(
                "SELECT o.id, o.user_id, u.tg_id, o.kind, o.payload, o.attempts, o.created_at
                 FROM outbox o JOIN users u ON u.id = o.user_id
                 WHERE o.sent_at IS NULL AND o.attempts < ?1 AND u.bot_blocked = 0
                 ORDER BY o.id LIMIT ?2",
            )?;
            let v = st
                .query_map(params![MAX_ATTEMPTS, limit.min(1000)], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                })?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(v)
        })?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, user_id, tg_id, kind, payload, attempts, created_at) in rows {
            match Notification::from_parts(&kind, &payload) {
                Some(notification) => out.push(OutboxItem {
                    id,
                    user_id,
                    tg_id,
                    notification,
                    attempts: attempts as u32,
                    created_at,
                }),
                None => {
                    tracing::error!(outbox_id = id, kind = %kind, "undecodable notification dropped");
                    self.mark_failed(id, "undecodable payload", true).await?;
                }
            }
        }
        Ok(out)
    }

    pub async fn mark_sent(&self, id: i64) -> PortalResult<()> {
        let now = self.now();
        self.db().with(|c| {
            c.execute(
                "UPDATE outbox SET sent_at = ?2, attempts = attempts + 1, error = NULL WHERE id = ?1",
                params![id, now],
            )
        })?;
        Ok(())
    }

    /// Records a failed attempt; `permanent` gives the item up (e.g. the
    /// user blocked the bot).
    pub async fn mark_failed(&self, id: i64, error: &str, permanent: bool) -> PortalResult<()> {
        let error = crate::util::truncate_chars(error, 300);
        self.db().with(|c| {
            c.execute(
                "UPDATE outbox SET attempts = CASE WHEN ?3 THEN ?4 ELSE attempts + 1 END, error = ?2
                 WHERE id = ?1",
                params![id, error, permanent, MAX_ATTEMPTS],
            )
        })?;
        Ok(())
    }

    /// An administrator's personal message to a user (sent by the bot).
    pub async fn admin_message_user(
        &self,
        admin: &User,
        user_id: i64,
        text: &str,
    ) -> PortalResult<()> {
        self.require_admin(admin)?;
        let text = message_text(text)?;
        let now = self.now();
        let actor = admin_actor(admin);
        self.db().tx(|tx| {
            require_user(tx, user_id)?;
            insert(tx, user_id, &Notification::AdminMessage { text }, now)?;
            super::audit::insert(
                tx,
                &actor,
                "user.message",
                Some(&user_id.to_string()),
                None,
                now,
            )?;
            Ok(())
        })
    }

    /// Deletes a message with keys at `delete_at` (the bot does it).
    pub async fn schedule_delete(
        &self,
        chat_id: i64,
        message_id: i64,
        delete_at: i64,
    ) -> PortalResult<()> {
        self.db().with(|c| {
            c.execute(
                "INSERT INTO scheduled_deletes (chat_id, message_id, delete_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(chat_id, message_id) DO UPDATE SET delete_at = excluded.delete_at",
                params![chat_id, message_id, delete_at],
            )
        })?;
        Ok(())
    }

    /// `(chat_id, message_id)` whose time has come, oldest first.
    pub async fn due_deletes(&self, now: i64, limit: u32) -> PortalResult<Vec<(i64, i64)>> {
        Ok(self.db().with(|c| {
            let mut st = c.prepare(
                "SELECT chat_id, message_id FROM scheduled_deletes WHERE delete_at <= ?1
                 ORDER BY delete_at LIMIT ?2",
            )?;
            let v = st
                .query_map(params![now, limit.min(1000)], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(v)
        })?)
    }

    pub async fn remove_scheduled_delete(&self, chat_id: i64, message_id: i64) -> PortalResult<()> {
        self.db().with(|c| {
            c.execute(
                "DELETE FROM scheduled_deletes WHERE chat_id = ?1 AND message_id = ?2",
                params![chat_id, message_id],
            )
        })?;
        Ok(())
    }

    /// Queues a broadcast to every user who can receive it.
    pub async fn create_broadcast(&self, admin: &User, text: &str) -> PortalResult<Broadcast> {
        self.require_admin(admin)?;
        let text = message_text(text)?;
        let now = self.now();
        let actor = admin_actor(admin);
        let id = self.db().tx(|tx| -> PortalResult<i64> {
            let total: i64 = tx.query_row(
                "SELECT COUNT(*) FROM users WHERE blocked = 0 AND bot_blocked = 0",
                [],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO broadcasts (text, created_by, created_at, status, total)
                 VALUES (?1, ?2, ?3, 'queued', ?4)",
                params![text, actor, now, total],
            )?;
            let id = tx.last_insert_rowid();
            super::audit::insert(
                tx,
                &actor,
                "broadcast.create",
                Some(&id.to_string()),
                None,
                now,
            )?;
            Ok(id)
        })?;
        self.broadcast(id).await
    }

    pub async fn broadcast(&self, id: i64) -> PortalResult<Broadcast> {
        self.db()
            .with(|c| {
                c.query_row(
                    &format!("SELECT {BROADCAST_COLS} FROM broadcasts WHERE id = ?1"),
                    params![id],
                    row_to_broadcast,
                )
                .optional()
            })?
            .ok_or(PortalError::NotFound)
    }

    pub async fn list_broadcasts(&self, limit: u32) -> PortalResult<Vec<Broadcast>> {
        Ok(self.db().with(|c| {
            let mut st = c.prepare(&format!(
                "SELECT {BROADCAST_COLS} FROM broadcasts ORDER BY id DESC LIMIT ?1"
            ))?;
            let v = st
                .query_map(params![limit.min(500)], row_to_broadcast)?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(v)
        })?)
    }

    /// The broadcast to work on (oldest queued or sending).
    pub async fn active_broadcast(&self) -> PortalResult<Option<Broadcast>> {
        Ok(self.db().with(|c| {
            c.query_row(
                &format!(
                    "SELECT {BROADCAST_COLS} FROM broadcasts WHERE status IN ('queued', 'sending')
                     ORDER BY id LIMIT 1"
                ),
                [],
                row_to_broadcast,
            )
            .optional()
        })?)
    }

    /// Next recipients after `after_user_id`: `(user_id, tg_id)`.
    pub async fn broadcast_recipients(
        &self,
        after_user_id: i64,
        limit: u32,
    ) -> PortalResult<Vec<(i64, i64)>> {
        Ok(self.db().with(|c| {
            let mut st = c.prepare(
                "SELECT id, tg_id FROM users WHERE id > ?1 AND blocked = 0 AND bot_blocked = 0
                 ORDER BY id LIMIT ?2",
            )?;
            let v = st
                .query_map(params![after_user_id, limit.min(1000)], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(v)
        })?)
    }

    /// Saves progress (resume point and counters) and marks it `sending`.
    /// Does nothing to a cancelled broadcast.
    pub async fn broadcast_progress(
        &self,
        id: i64,
        cursor_user_id: i64,
        sent_delta: i64,
        failed_delta: i64,
    ) -> PortalResult<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE broadcasts SET cursor_user_id = MAX(cursor_user_id, ?2), sent = sent + ?3,
                 failed = failed + ?4, status = 'sending'
                 WHERE id = ?1 AND status IN ('queued', 'sending')",
                params![id, cursor_user_id, sent_delta, failed_delta],
            )
        })?;
        Ok(())
    }

    pub async fn finish_broadcast(&self, id: i64) -> PortalResult<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE broadcasts SET status = 'done' WHERE id = ?1 AND status IN ('queued', 'sending')",
                params![id],
            )
        })?;
        Ok(())
    }

    pub async fn cancel_broadcast(&self, admin: &User, id: i64) -> PortalResult<()> {
        self.require_admin(admin)?;
        let now = self.now();
        let actor = admin_actor(admin);
        self.db().tx(|tx| {
            let n = tx.execute(
                "UPDATE broadcasts SET status = 'cancelled' WHERE id = ?1 AND status IN ('queued', 'sending')",
                params![id],
            )?;
            if n == 0 {
                return Err(PortalError::NotFound);
            }
            super::audit::insert(tx, &actor, "broadcast.cancel", Some(&id.to_string()), None, now)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_roundtrip_through_columns() {
        let all = vec![
            Notification::PaymentPaid {
                amount: Money::rubles(300),
                balance: Money::rubles(450),
            },
            Notification::ReferralBonus {
                amount: Money::rubles(30),
                from_name: "Иван".into(),
            },
            Notification::SubExpiring {
                days_left: 3,
                expires_at: 1_800_000_000,
            },
            Notification::SubExpired {},
            Notification::SubRenewed {
                plan: "Стандарт".into(),
                expires_at: 1_800_000_000,
                auto: true,
            },
            Notification::DevicesResumed {},
            Notification::AdminMessage {
                text: "Привет".into(),
            },
            Notification::Refund {
                amount: Money::rubles(300),
            },
        ];
        for n in all {
            let back = Notification::from_parts(n.kind(), &n.payload_json()).unwrap();
            assert_eq!(back, n);
        }
        assert_eq!(
            Notification::PaymentPaid {
                amount: Money::rubles(300),
                balance: Money::rubles(450)
            }
            .payload_json(),
            r#"{"amount":30000,"balance":45000}"#
        );
        assert_eq!(Notification::SubExpired {}.payload_json(), "{}");
        assert_eq!(Notification::from_parts("nope", "{}"), None);
        assert_eq!(Notification::from_parts("payment_paid", "not json"), None);
    }
}
