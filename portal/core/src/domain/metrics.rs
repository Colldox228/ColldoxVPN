//! Monitoring (design §10) and server management (proxy to the control
//! plane).
//!
//! Once a minute the scheduler takes `GET /admin/v1/servers` and
//! `GET /admin/v1/sessions` and writes one `metrics_samples` row per server:
//! online (report younger than 2 minutes), sessions and the summed traffic
//! counters of those sessions. Samples are kept for 30 days.

use rusqlite::params;
use serde::Serialize;

use super::users::User;
use super::{admin_actor, Portal, PortalError, PortalResult};
use crate::control::{
    ControlError, CpAudit, CpServer, CpSession, CpStatus, NewServer, ServerPatch,
};
use crate::db::DbResult;
use crate::money::Money;
use crate::util::{local_day_start, DAY};

/// A server is online when its last report is younger than this.
pub const ONLINE_WINDOW_S: i64 = 120;
pub const METRICS_RETENTION_S: i64 = 30 * DAY;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MetricPoint {
    pub ts: i64,
    /// Servers online (1/0 for a single-server series).
    pub online: i64,
    pub sessions: i64,
    pub rx_bytes: i64,
    pub tx_bytes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DashboardStats {
    pub users_total: i64,
    pub users_new_7d: i64,
    pub active_subs: i64,
    pub trial_subs: i64,
    /// Paid top-ups (Stars, CryptoBot) in 30 days, refunds excluded.
    pub revenue_30d: Money,
    /// 30 local days, oldest first: `(day start, revenue)`.
    pub revenue_by_day: Vec<(i64, Money)>,
    pub balances_total: Money,
    /// From the latest sample (≤ 5 minutes old), else 0.
    pub online_sessions: i64,
    pub servers_online: i64,
    pub servers_total: i64,
}

/// A server for the admin panel.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerView {
    pub server: CpServer,
    /// Report younger than 2 minutes.
    pub online: bool,
    pub sessions: usize,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

fn valid_server_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn map_server_error(e: ControlError) -> PortalError {
    if e.is_not_found() {
        PortalError::NotFound
    } else if e.status() == Some(400) || e.is_conflict() {
        match e {
            ControlError::Http { message, .. } => PortalError::InvalidInput(message),
            other => other.into(),
        }
    } else {
        e.into()
    }
}

fn is_online(s: &CpServer, now: i64) -> bool {
    s.last_seen.is_some_and(|t| now - t < ONLINE_WINDOW_S)
}

impl Portal {
    /// Takes one sample per server (timestamp rounded down to the minute)
    /// and prunes samples older than 30 days. Returns the rows written.
    pub async fn sample(&self, now: i64) -> PortalResult<usize> {
        let servers = self.control().list_servers().await?;
        let sessions = self.control().list_sessions().await?;
        let ts = now - now.rem_euclid(60);
        let rows: Vec<(String, bool, i64, i64, i64)> = servers
            .iter()
            .map(|s| {
                let mine = sessions.iter().filter(|x| x.server_id == s.id);
                let (n, rx, tx) = mine.fold((0i64, 0i64, 0i64), |(n, rx, tx), x| {
                    (
                        n + 1,
                        rx.saturating_add(x.rx_bytes.min(i64::MAX as u64) as i64),
                        tx.saturating_add(x.tx_bytes.min(i64::MAX as u64) as i64),
                    )
                });
                (s.id.clone(), is_online(s, now), n, rx, tx)
            })
            .collect();
        let n = rows.len();
        self.db().tx(|tx| -> PortalResult<()> {
            for (id, online, sessions, rx, txb) in &rows {
                tx.execute(
                    "INSERT OR REPLACE INTO metrics_samples (ts, server_id, online, sessions, rx_bytes, tx_bytes)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![ts, id, *online as i64, sessions, rx, txb],
                )?;
            }
            tx.execute(
                "DELETE FROM metrics_samples WHERE ts < ?1",
                params![now - METRICS_RETENTION_S],
            )?;
            Ok(())
        })?;
        Ok(n)
    }

    /// Samples of one server since `since`, oldest first.
    pub async fn server_series(
        &self,
        server_id: &str,
        since: i64,
    ) -> PortalResult<Vec<MetricPoint>> {
        Ok(self.db().with(|c| {
            let mut st = c.prepare(
                "SELECT ts, online, sessions, rx_bytes, tx_bytes FROM metrics_samples
                 WHERE server_id = ?1 AND ts >= ?2 ORDER BY ts",
            )?;
            let v = st
                .query_map(params![server_id, since], |r| {
                    Ok(MetricPoint {
                        ts: r.get(0)?,
                        online: r.get(1)?,
                        sessions: r.get(2)?,
                        rx_bytes: r.get(3)?,
                        tx_bytes: r.get(4)?,
                    })
                })?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(v)
        })?)
    }

    /// All servers summed per sample time (dashboard «сессии 24 ч»).
    pub async fn total_series(&self, since: i64) -> PortalResult<Vec<MetricPoint>> {
        Ok(self.db().with(|c| {
            let mut st = c.prepare(
                "SELECT ts, SUM(online), SUM(sessions), SUM(rx_bytes), SUM(tx_bytes)
                 FROM metrics_samples WHERE ts >= ?1 GROUP BY ts ORDER BY ts",
            )?;
            let v = st
                .query_map(params![since], |r| {
                    Ok(MetricPoint {
                        ts: r.get(0)?,
                        online: r.get(1)?,
                        sessions: r.get(2)?,
                        rx_bytes: r.get(3)?,
                        tx_bytes: r.get(4)?,
                    })
                })?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(v)
        })?)
    }

    pub async fn dashboard_stats(&self) -> PortalResult<DashboardStats> {
        let now = self.now();
        let tz = self.settings().await?.timezone_offset_min;
        Ok(self.db().with(|c| {
            let one = |sql: &str, p: &[i64]| -> DbResult<i64> {
                c.query_row(sql, rusqlite::params_from_iter(p.iter()), |r| r.get(0))
            };
            let users_total = one("SELECT COUNT(*) FROM users", &[])?;
            let users_new_7d = one(
                "SELECT COUNT(*) FROM users WHERE created_at > ?1",
                &[now - 7 * DAY],
            )?;
            let active_subs = one(
                "SELECT COUNT(*) FROM subscriptions WHERE expires_at > ?1",
                &[now],
            )?;
            let trial_subs = one(
                "SELECT COUNT(*) FROM subscriptions s WHERE s.expires_at > ?1 AND
                 (SELECT kind FROM purchases p WHERE p.user_id = s.user_id
                  ORDER BY created_at DESC, rowid DESC LIMIT 1) = 'trial'",
                &[now],
            )?;
            let first_day = local_day_start(now, tz) - 29 * DAY;
            let revenue_30d = one(
                "SELECT COALESCE(SUM(amount_minor), 0) FROM payments WHERE status = 'paid'
                 AND provider IN ('stars', 'cryptobot') AND paid_at >= ?1",
                &[now - 30 * DAY],
            )?;
            let mut by_day: Vec<(i64, Money)> = (0..30)
                .map(|i| (first_day + i * DAY, Money::ZERO))
                .collect();
            {
                let mut st = c.prepare(
                    "SELECT paid_at, amount_minor FROM payments WHERE status = 'paid'
                     AND provider IN ('stars', 'cryptobot') AND paid_at >= ?1",
                )?;
                let rows = st
                    .query_map(params![first_day], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                    })?
                    .collect::<DbResult<Vec<_>>>()?;
                for (paid_at, amount) in rows {
                    let idx = (local_day_start(paid_at, tz) - first_day) / DAY;
                    if let Some(slot) = by_day.get_mut(idx as usize) {
                        slot.1 += Money::from_minor(amount);
                    }
                }
            }
            let balances_total = one("SELECT COALESCE(SUM(balance_minor), 0) FROM users", &[])?;
            let latest: Option<i64> = c.query_row(
                "SELECT MAX(ts) FROM metrics_samples WHERE ts >= ?1",
                params![now - 300],
                |r| r.get(0),
            )?;
            let (online_sessions, servers_online, servers_total) = match latest {
                Some(ts) => c.query_row(
                    "SELECT COALESCE(SUM(sessions), 0), COALESCE(SUM(online), 0), COUNT(*)
                     FROM metrics_samples WHERE ts = ?1",
                    params![ts],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?,
                None => (0, 0, 0),
            };
            Ok(DashboardStats {
                users_total,
                users_new_7d,
                active_subs,
                trial_subs,
                revenue_30d: Money::from_minor(revenue_30d),
                revenue_by_day: by_day,
                balances_total: Money::from_minor(balances_total),
                online_sessions,
                servers_online,
                servers_total,
            })
        })?)
    }

    /// Servers with live session counts (one control plane round trip).
    pub async fn list_servers(&self) -> PortalResult<Vec<ServerView>> {
        let now = self.now();
        let servers = self.control().list_servers().await?;
        let sessions = self.control().list_sessions().await?;
        Ok(servers
            .into_iter()
            .map(|s| {
                let mine: Vec<&CpSession> =
                    sessions.iter().filter(|x| x.server_id == s.id).collect();
                ServerView {
                    online: is_online(&s, now),
                    sessions: mine.len(),
                    rx_bytes: mine.iter().map(|x| x.rx_bytes).sum(),
                    tx_bytes: mine.iter().map(|x| x.tx_bytes).sum(),
                    server: s,
                }
            })
            .collect())
    }

    pub async fn server(&self, id: &str) -> PortalResult<ServerView> {
        self.list_servers()
            .await?
            .into_iter()
            .find(|s| s.server.id == id)
            .ok_or(PortalError::NotFound)
    }

    pub async fn list_sessions(&self) -> PortalResult<Vec<CpSession>> {
        Ok(self.control().list_sessions().await?)
    }

    pub async fn control_status(&self) -> PortalResult<CpStatus> {
        Ok(self.control().status().await?)
    }

    pub async fn control_audit(&self, limit: u32) -> PortalResult<Vec<CpAudit>> {
        Ok(self.control().audit(limit).await?)
    }

    /// Registers a server; returns its node token (shown once, never
    /// logged or audited).
    pub async fn add_server(&self, admin: &User, server: NewServer) -> PortalResult<String> {
        self.require_admin(admin)?;
        if !valid_server_id(&server.id) {
            return Err(PortalError::invalid(
                "Код сервера: латиница, цифры, - и _ (до 64)",
            ));
        }
        if crate::util::clean_text(&server.name, 64).is_none() {
            return Err(PortalError::invalid(
                "Название сервера: от 1 до 64 символов",
            ));
        }
        if !nyqorix_common::profile::valid_host(server.host.trim()) {
            return Err(PortalError::invalid("Адрес сервера: IP или доменное имя"));
        }
        if let Some(c) = &server.country {
            if c.len() != 2 || !c.chars().all(|c| c.is_ascii_uppercase()) {
                return Err(PortalError::invalid(
                    "Страна: двухбуквенный код, например DE",
                ));
            }
        }
        let server = NewServer {
            host: server.host.trim().to_string(),
            name: server.name.trim().to_string(),
            ..server
        };
        let token = self
            .control()
            .add_server(&server)
            .await
            .map_err(map_server_error)?;
        self.audit(
            &admin_actor(admin),
            "server.add",
            Some(&server.id),
            Some(&format!("{} {}", server.name, server.host)),
        )
        .await?;
        Ok(token)
    }

    pub async fn set_server_enabled(
        &self,
        admin: &User,
        id: &str,
        enabled: bool,
    ) -> PortalResult<()> {
        self.require_admin(admin)?;
        self.control()
            .update_server(
                id,
                &ServerPatch {
                    enabled: Some(enabled),
                    ..Default::default()
                },
            )
            .await
            .map_err(map_server_error)?;
        self.audit(
            &admin_actor(admin),
            if enabled {
                "server.enable"
            } else {
                "server.disable"
            },
            Some(id),
            None,
        )
        .await
    }

    /// New node token (the old one stops working); shown once.
    pub async fn rotate_server_token(&self, admin: &User, id: &str) -> PortalResult<String> {
        self.require_admin(admin)?;
        let token = self
            .control()
            .rotate_server_token(id)
            .await
            .map_err(map_server_error)?;
        self.audit(&admin_actor(admin), "server.rotate_token", Some(id), None)
            .await?;
        Ok(token)
    }

    pub async fn remove_server(&self, admin: &User, id: &str) -> PortalResult<()> {
        self.require_admin(admin)?;
        self.control()
            .remove_server(id)
            .await
            .map_err(map_server_error)?;
        self.db().with(|c| {
            c.execute(
                "DELETE FROM metrics_samples WHERE server_id = ?1",
                params![id],
            )
        })?;
        self.audit(&admin_actor(admin), "server.remove", Some(id), None)
            .await
    }
}
