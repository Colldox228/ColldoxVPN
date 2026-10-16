//! Persistent storage.
//!
//! The control plane talks to storage only through [`Store`]. The bundled
//! implementation uses SQLite (single file, WAL mode): for one or a few VPS a
//! separate database server adds operational risk without benefit. The SQL
//! below sticks to the subset shared with PostgreSQL so a `PostgresStore` can
//! implement the same trait when the deployment grows.

use std::path::Path;
use std::sync::Mutex;

use anyhow::{anyhow, bail, Context, Result};
use nyqorix_common::api::{NodeHealth, ServerInfo, SessionReport};
use nyqorix_common::{Key32, Secret32};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: i64 = 3;

const MIGRATIONS: &[&str] = &[
    // v1
    "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS servers (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        country TEXT,
        host TEXT NOT NULL,
        enabled INTEGER NOT NULL DEFAULT 1,
        node_token_hash TEXT NOT NULL,
        info_json TEXT,
        health_json TEXT,
        applied_revision INTEGER NOT NULL DEFAULT 0,
        last_seen INTEGER,
        created_at INTEGER NOT NULL
     );
     CREATE TABLE IF NOT EXISTS devices (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        addr_index INTEGER NOT NULL UNIQUE,
        wg_public_key TEXT NOT NULL UNIQUE,
        wg_psk TEXT NOT NULL,
        nqx_pin TEXT NOT NULL UNIQUE,
        created_at INTEGER NOT NULL,
        revoked_at INTEGER,
        revoke_reason TEXT,
        last_seen INTEGER,
        rx_bytes INTEGER NOT NULL DEFAULT 0,
        tx_bytes INTEGER NOT NULL DEFAULT 0
     );
     CREATE TABLE IF NOT EXISTS sessions (
        server_id TEXT NOT NULL,
        device_id TEXT NOT NULL,
        transport TEXT NOT NULL,
        rx_bytes INTEGER NOT NULL,
        tx_bytes INTEGER NOT NULL,
        age_s INTEGER NOT NULL,
        rtt_ms INTEGER,
        reported_at INTEGER NOT NULL,
        PRIMARY KEY (server_id, device_id, transport)
     );
     CREATE TABLE IF NOT EXISTS audit (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        ts INTEGER NOT NULL,
        actor TEXT NOT NULL,
        action TEXT NOT NULL,
        target TEXT,
        detail TEXT
     );",
    // v2: diagnostics-only WireGuard key per device.
    "ALTER TABLE devices ADD COLUMN wg_probe_public_key TEXT;",
    // v3: device owner (portal account label) and suspension (subscription
    // not active: access paused, keys kept).
    "ALTER TABLE devices ADD COLUMN owner TEXT;
     ALTER TABLE devices ADD COLUMN suspended INTEGER NOT NULL DEFAULT 0;
     ALTER TABLE devices ADD COLUMN suspend_reason TEXT;
     CREATE INDEX IF NOT EXISTS devices_owner ON devices (owner);",
];

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// SHA-256 hex digest (tokens are stored hashed).
pub fn sha256_hex(s: &str) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, s.as_bytes()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServerRow {
    pub id: String,
    pub name: String,
    pub country: Option<String>,
    pub host: String,
    pub enabled: bool,
    pub info: Option<ServerInfo>,
    pub health: Option<NodeHealth>,
    pub applied_revision: u64,
    pub last_seen: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceRow {
    pub id: String,
    pub name: String,
    pub addr_index: u32,
    pub wg_public_key: Key32,
    #[serde(skip_serializing)]
    pub wg_psk: Option<Secret32>,
    pub nqx_pin: String,
    pub wg_probe_public_key: Option<Key32>,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
    pub revoke_reason: Option<String>,
    /// Account label set by whoever created the device (the portal uses
    /// `tg:<telegram id>`); `None` for devices created by the administrator.
    #[serde(default)]
    pub owner: Option<String>,
    /// Access paused (subscription not active); keys stay valid.
    #[serde(default)]
    pub suspended: bool,
    #[serde(default)]
    pub suspend_reason: Option<String>,
    pub last_seen: Option<i64>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

impl DeviceRow {
    /// Neither revoked nor suspended.
    pub fn has_access(&self) -> bool {
        self.revoked_at.is_none() && !self.suspended
    }
}

/// Result of [`Store::set_suspended`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspendOutcome {
    /// The flag changed (nodes get a new revision).
    Changed,
    /// Already in the requested state (the reason may have been updated).
    Unchanged,
    NotFound,
    /// Revoked devices can be neither suspended nor resumed.
    Revoked,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionRow {
    pub server_id: String,
    pub device_id: String,
    pub transport: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub age_s: u64,
    pub rtt_ms: Option<u32>,
    pub reported_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AuditRow {
    pub id: i64,
    pub ts: i64,
    pub actor: String,
    pub action: String,
    pub target: Option<String>,
    pub detail: Option<String>,
}

pub struct NewDevice {
    pub id: String,
    pub name: String,
    pub wg_public_key: Key32,
    pub wg_psk: Secret32,
    pub nqx_pin: String,
    pub wg_probe_public_key: Option<Key32>,
    pub owner: Option<String>,
}

/// Storage interface. All mutating calls that affect nodes bump the revision.
pub trait Store: Send + Sync {
    fn revision(&self) -> Result<u64>;
    fn get_setting(&self, key: &str) -> Result<Option<String>>;
    fn set_setting(&self, key: &str, value: &str) -> Result<()>;

    fn add_server(
        &self,
        id: &str,
        name: &str,
        host: &str,
        country: Option<&str>,
        token_hash: &str,
    ) -> Result<()>;
    fn update_server(
        &self,
        id: &str,
        name: Option<&str>,
        host: Option<&str>,
        country: Option<Option<&str>>,
        enabled: Option<bool>,
    ) -> Result<()>;
    fn set_server_token(&self, id: &str, token_hash: &str) -> Result<()>;
    fn remove_server(&self, id: &str) -> Result<()>;
    fn servers(&self) -> Result<Vec<ServerRow>>;
    fn server_by_token(&self, token_hash: &str) -> Result<Option<ServerRow>>;
    fn record_report(
        &self,
        server_id: &str,
        info: &ServerInfo,
        health: &NodeHealth,
        applied: u64,
        sessions: &[SessionReport],
    ) -> Result<()>;

    /// Inserts a device with the next free address index (≥ 2, ≤ `max_index`).
    fn add_device(&self, d: NewDevice, max_index: u32, max_devices: u32) -> Result<DeviceRow>;
    fn devices(&self, include_secrets: bool) -> Result<Vec<DeviceRow>>;
    /// Devices with this owner label (without secrets).
    fn devices_by_owner(&self, owner: &str) -> Result<Vec<DeviceRow>>;
    fn device(&self, id: &str) -> Result<Option<DeviceRow>>;
    fn revoke_device(&self, id: &str, reason: Option<&str>) -> Result<bool>;
    /// Suspends (`suspended = true`, optional reason) or resumes a device.
    /// Bumps the revision only when the flag changes; repeating a suspend
    /// with a new reason updates the reason.
    fn set_suspended(
        &self,
        id: &str,
        suspended: bool,
        reason: Option<&str>,
    ) -> Result<SuspendOutcome>;
    /// Replaces the keys of a device (after loss/compromise); un-revokes it.
    fn rekey_device(
        &self,
        id: &str,
        wg_public_key: Key32,
        wg_psk: Secret32,
        nqx_pin: &str,
        wg_probe_public_key: Option<Key32>,
    ) -> Result<DeviceRow>;
    fn purge_device(&self, id: &str) -> Result<bool>;

    fn sessions(&self, fresher_than: i64) -> Result<Vec<SessionRow>>;
    fn audit(
        &self,
        actor: &str,
        action: &str,
        target: Option<&str>,
        detail: Option<&str>,
    ) -> Result<()>;
    fn audit_log(&self, limit: u32) -> Result<Vec<AuditRow>>;
}

pub struct SqliteStore {
    conn: Mutex<Connection>,
}

impl SqliteStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        let conn = Connection::open(path)
            .with_context(|| format!("opening database {}", path.display()))?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )?;
        let version: i64 = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if version > SCHEMA_VERSION {
            bail!("database schema v{version} is newer than this binary (v{SCHEMA_VERSION}); refusing to downgrade");
        }
        for (i, m) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(m)?;
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('schema_version', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![(i as i64 + 1).to_string()],
            )?;
            tx.commit()?;
        }
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('revision', '1') ON CONFLICT(key) DO NOTHING",
            [],
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn bump(conn: &Connection) -> Result<()> {
        conn.execute("UPDATE meta SET value = CAST(CAST(value AS INTEGER) + 1 AS TEXT) WHERE key = 'revision'", [])?;
        Ok(())
    }
}

fn row_to_device(r: &rusqlite::Row<'_>, secrets: bool) -> rusqlite::Result<DeviceRow> {
    let pk: String = r.get("wg_public_key")?;
    let psk: String = r.get("wg_psk")?;
    Ok(DeviceRow {
        id: r.get("id")?,
        name: r.get("name")?,
        addr_index: r.get::<_, i64>("addr_index")? as u32,
        wg_public_key: Key32::from_base64(&pk).unwrap_or(Key32([0; 32])),
        wg_psk: if secrets {
            Secret32::from_base64(&psk)
        } else {
            None
        },
        nqx_pin: r.get("nqx_pin")?,
        wg_probe_public_key: r
            .get::<_, Option<String>>("wg_probe_public_key")?
            .and_then(|k| Key32::from_base64(&k)),
        created_at: r.get("created_at")?,
        revoked_at: r.get("revoked_at")?,
        revoke_reason: r.get("revoke_reason")?,
        owner: r.get("owner")?,
        suspended: r.get::<_, i64>("suspended")? != 0,
        suspend_reason: r.get("suspend_reason")?,
        last_seen: r.get("last_seen")?,
        rx_bytes: r.get::<_, i64>("rx_bytes")? as u64,
        tx_bytes: r.get::<_, i64>("tx_bytes")? as u64,
    })
}

fn row_to_server(r: &rusqlite::Row<'_>) -> rusqlite::Result<ServerRow> {
    let info: Option<String> = r.get("info_json")?;
    let health: Option<String> = r.get("health_json")?;
    Ok(ServerRow {
        id: r.get("id")?,
        name: r.get("name")?,
        country: r.get("country")?,
        host: r.get("host")?,
        enabled: r.get::<_, i64>("enabled")? != 0,
        info: info.and_then(|s| serde_json::from_str(&s).ok()),
        health: health.and_then(|s| serde_json::from_str(&s).ok()),
        applied_revision: r.get::<_, i64>("applied_revision")? as u64,
        last_seen: r.get("last_seen")?,
        created_at: r.get("created_at")?,
    })
}

impl Store for SqliteStore {
    fn revision(&self) -> Result<u64> {
        let c = self.conn.lock().unwrap();
        let v: String = c.query_row("SELECT value FROM meta WHERE key = 'revision'", [], |r| {
            r.get(0)
        })?;
        Ok(v.parse()?)
    }

    fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let c = self.conn.lock().unwrap();
        Ok(c.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![format!("setting.{key}")],
            |r| r.get(0),
        )
        .optional()?)
    }

    fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![format!("setting.{key}"), value],
        )?;
        Ok(())
    }

    fn add_server(
        &self,
        id: &str,
        name: &str,
        host: &str,
        country: Option<&str>,
        token_hash: &str,
    ) -> Result<()> {
        let c = self.conn.lock().unwrap();
        let tx = c.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO servers (id, name, country, host, node_token_hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, name, country, host, token_hash, now()],
        )
        .map_err(|e| anyhow!("server '{id}' could not be added: {e}"))?;
        Self::bump(&tx)?;
        tx.commit()?;
        Ok(())
    }

    fn update_server(
        &self,
        id: &str,
        name: Option<&str>,
        host: Option<&str>,
        country: Option<Option<&str>>,
        enabled: Option<bool>,
    ) -> Result<()> {
        let c = self.conn.lock().unwrap();
        let tx = c.unchecked_transaction()?;
        let mut n = 0;
        if let Some(v) = name {
            n += tx.execute("UPDATE servers SET name = ?2 WHERE id = ?1", params![id, v])?;
        }
        if let Some(v) = host {
            n += tx.execute("UPDATE servers SET host = ?2 WHERE id = ?1", params![id, v])?;
        }
        if let Some(v) = country {
            n += tx.execute(
                "UPDATE servers SET country = ?2 WHERE id = ?1",
                params![id, v],
            )?;
        }
        if let Some(v) = enabled {
            n += tx.execute(
                "UPDATE servers SET enabled = ?2 WHERE id = ?1",
                params![id, v as i64],
            )?;
        }
        if n == 0
            && tx
                .query_row("SELECT 1 FROM servers WHERE id = ?1", params![id], |_| {
                    Ok(())
                })
                .optional()?
                .is_none()
        {
            bail!("server '{id}' not found");
        }
        Self::bump(&tx)?;
        tx.commit()?;
        Ok(())
    }

    fn set_server_token(&self, id: &str, token_hash: &str) -> Result<()> {
        let c = self.conn.lock().unwrap();
        if c.execute(
            "UPDATE servers SET node_token_hash = ?2 WHERE id = ?1",
            params![id, token_hash],
        )? == 0
        {
            bail!("server '{id}' not found");
        }
        Ok(())
    }

    fn remove_server(&self, id: &str) -> Result<()> {
        let c = self.conn.lock().unwrap();
        let tx = c.unchecked_transaction()?;
        if tx.execute("DELETE FROM servers WHERE id = ?1", params![id])? == 0 {
            bail!("server '{id}' not found");
        }
        tx.execute("DELETE FROM sessions WHERE server_id = ?1", params![id])?;
        Self::bump(&tx)?;
        tx.commit()?;
        Ok(())
    }

    fn servers(&self) -> Result<Vec<ServerRow>> {
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare("SELECT * FROM servers ORDER BY id")?;
        let rows = st
            .query_map([], row_to_server)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn server_by_token(&self, token_hash: &str) -> Result<Option<ServerRow>> {
        let c = self.conn.lock().unwrap();
        // The hash is compared in SQL; tokens are 256-bit random values, so a
        // timing difference reveals nothing useful about other tokens.
        Ok(c.query_row(
            "SELECT * FROM servers WHERE node_token_hash = ?1",
            params![token_hash],
            row_to_server,
        )
        .optional()?)
    }

    fn record_report(
        &self,
        server_id: &str,
        info: &ServerInfo,
        health: &NodeHealth,
        applied: u64,
        sessions: &[SessionReport],
    ) -> Result<()> {
        let c = self.conn.lock().unwrap();
        let tx = c.unchecked_transaction()?;
        let ts = now();
        // Info changes (new keys/ports) affect profiles but not node state: no bump.
        tx.execute(
            "UPDATE servers SET info_json = ?2, health_json = ?3, applied_revision = ?4, last_seen = ?5 WHERE id = ?1",
            params![server_id, serde_json::to_string(info)?, serde_json::to_string(health)?, applied as i64, ts],
        )?;
        tx.execute(
            "DELETE FROM sessions WHERE server_id = ?1",
            params![server_id],
        )?;
        for s in sessions.iter().take(100_000) {
            tx.execute(
                "INSERT INTO sessions (server_id, device_id, transport, rx_bytes, tx_bytes, age_s, rtt_ms, reported_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(server_id, device_id, transport) DO UPDATE SET rx_bytes = excluded.rx_bytes,
                 tx_bytes = excluded.tx_bytes, age_s = excluded.age_s, rtt_ms = excluded.rtt_ms, reported_at = excluded.reported_at",
                params![server_id, s.device_id, s.transport, s.rx_bytes as i64, s.tx_bytes as i64, s.age_s as i64, s.rtt_ms.map(i64::from), ts],
            )?;
            tx.execute(
                "UPDATE devices SET last_seen = ?2 WHERE id = ?1",
                params![s.device_id, ts],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn add_device(&self, d: NewDevice, max_index: u32, max_devices: u32) -> Result<DeviceRow> {
        let c = self.conn.lock().unwrap();
        let tx = c.unchecked_transaction()?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))?;
        if count as u64 >= u64::from(max_devices) {
            bail!("device limit ({max_devices}) reached");
        }
        // Lowest free index ≥ 2 (indexes of purged devices are reused).
        let mut st = tx.prepare("SELECT addr_index FROM devices ORDER BY addr_index")?;
        let used: Vec<i64> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        drop(st);
        let mut idx: i64 = 2;
        for u in used {
            if u == idx {
                idx += 1;
            } else if u > idx {
                break;
            }
        }
        if idx > i64::from(max_index) {
            bail!("no free tunnel addresses left");
        }
        tx.execute(
            "INSERT INTO devices (id, name, addr_index, wg_public_key, wg_psk, nqx_pin, created_at, wg_probe_public_key, owner) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![d.id, d.name, idx, d.wg_public_key.to_base64(), d.wg_psk.to_base64(), d.nqx_pin,
                now(),
                d.wg_probe_public_key.map(|k| k.to_base64()),
                d.owner
            ],
        )?;
        Self::bump(&tx)?;
        let row = tx.query_row("SELECT * FROM devices WHERE id = ?1", params![d.id], |r| {
            row_to_device(r, false)
        })?;
        tx.commit()?;
        Ok(row)
    }

    fn devices(&self, include_secrets: bool) -> Result<Vec<DeviceRow>> {
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare("SELECT * FROM devices ORDER BY created_at, id")?;
        let rows = st
            .query_map([], |r| row_to_device(r, include_secrets))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn devices_by_owner(&self, owner: &str) -> Result<Vec<DeviceRow>> {
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare("SELECT * FROM devices WHERE owner = ?1 ORDER BY created_at, id")?;
        let rows = st
            .query_map(params![owner], |r| row_to_device(r, false))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn device(&self, id: &str) -> Result<Option<DeviceRow>> {
        let c = self.conn.lock().unwrap();
        Ok(
            c.query_row("SELECT * FROM devices WHERE id = ?1", params![id], |r| {
                row_to_device(r, false)
            })
            .optional()?,
        )
    }

    fn revoke_device(&self, id: &str, reason: Option<&str>) -> Result<bool> {
        let c = self.conn.lock().unwrap();
        let tx = c.unchecked_transaction()?;
        let n = tx.execute(
            "UPDATE devices SET revoked_at = ?2, revoke_reason = ?3 WHERE id = ?1 AND revoked_at IS NULL",
            params![id, now(), reason],
        )?;
        if n > 0 {
            Self::bump(&tx)?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    fn set_suspended(
        &self,
        id: &str,
        suspended: bool,
        reason: Option<&str>,
    ) -> Result<SuspendOutcome> {
        let c = self.conn.lock().unwrap();
        let tx = c.unchecked_transaction()?;
        let cur: Option<(Option<i64>, i64, Option<String>)> = tx
            .query_row(
                "SELECT revoked_at, suspended, suspend_reason FROM devices WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((revoked_at, cur_suspended, cur_reason)) = cur else {
            return Ok(SuspendOutcome::NotFound);
        };
        if revoked_at.is_some() {
            return Ok(SuspendOutcome::Revoked);
        }
        let reason = if suspended { reason } else { None };
        if (cur_suspended != 0) == suspended {
            // Same state: only a new reason for a suspended device is recorded.
            if suspended && reason.is_some() && reason != cur_reason.as_deref() {
                tx.execute(
                    "UPDATE devices SET suspend_reason = ?2 WHERE id = ?1",
                    params![id, reason],
                )?;
            }
            tx.commit()?;
            return Ok(SuspendOutcome::Unchanged);
        }
        tx.execute(
            "UPDATE devices SET suspended = ?2, suspend_reason = ?3 WHERE id = ?1",
            params![id, i64::from(suspended), reason],
        )?;
        Self::bump(&tx)?;
        tx.commit()?;
        Ok(SuspendOutcome::Changed)
    }

    fn rekey_device(
        &self,
        id: &str,
        wg_public_key: Key32,
        wg_psk: Secret32,
        nqx_pin: &str,
        wg_probe_public_key: Option<Key32>,
    ) -> Result<DeviceRow> {
        let c = self.conn.lock().unwrap();
        let tx = c.unchecked_transaction()?;
        let n = tx.execute(
            "UPDATE devices SET wg_public_key = ?2, wg_psk = ?3, nqx_pin = ?4, wg_probe_public_key = ?5, revoked_at = NULL, revoke_reason = NULL WHERE id = ?1",
            params![id, wg_public_key.to_base64(), wg_psk.to_base64(), nqx_pin, wg_probe_public_key.map(|k| k.to_base64())],
        )?;
        if n == 0 {
            bail!("device '{id}' not found");
        }
        Self::bump(&tx)?;
        let row = tx.query_row("SELECT * FROM devices WHERE id = ?1", params![id], |r| {
            row_to_device(r, false)
        })?;
        tx.commit()?;
        Ok(row)
    }

    fn purge_device(&self, id: &str) -> Result<bool> {
        let c = self.conn.lock().unwrap();
        let tx = c.unchecked_transaction()?;
        let n = tx.execute(
            "DELETE FROM devices WHERE id = ?1 AND revoked_at IS NOT NULL",
            params![id],
        )?;
        if n > 0 {
            tx.execute("DELETE FROM sessions WHERE device_id = ?1", params![id])?;
            Self::bump(&tx)?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    fn sessions(&self, fresher_than: i64) -> Result<Vec<SessionRow>> {
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare(
            "SELECT * FROM sessions WHERE reported_at >= ?1 ORDER BY server_id, device_id",
        )?;
        let rows = st
            .query_map(params![fresher_than], |r| {
                Ok(SessionRow {
                    server_id: r.get("server_id")?,
                    device_id: r.get("device_id")?,
                    transport: r.get("transport")?,
                    rx_bytes: r.get::<_, i64>("rx_bytes")? as u64,
                    tx_bytes: r.get::<_, i64>("tx_bytes")? as u64,
                    age_s: r.get::<_, i64>("age_s")? as u64,
                    rtt_ms: r.get::<_, Option<i64>>("rtt_ms")?.map(|v| v as u32),
                    reported_at: r.get("reported_at")?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn audit(
        &self,
        actor: &str,
        action: &str,
        target: Option<&str>,
        detail: Option<&str>,
    ) -> Result<()> {
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO audit (ts, actor, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![now(), actor, action, target, detail],
        )?;
        Ok(())
    }

    fn audit_log(&self, limit: u32) -> Result<Vec<AuditRow>> {
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare("SELECT * FROM audit ORDER BY id DESC LIMIT ?1")?;
        let rows = st
            .query_map(params![limit.min(10_000)], |r| {
                Ok(AuditRow {
                    id: r.get("id")?,
                    ts: r.get("ts")?,
                    actor: r.get("actor")?,
                    action: r.get("action")?,
                    target: r.get("target")?,
                    detail: r.get("detail")?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nd(id: &str, b: u8) -> NewDevice {
        NewDevice {
            id: id.into(),
            name: id.into(),
            wg_public_key: Key32([b; 32]),
            wg_psk: Secret32::new([b; 32]),
            nqx_pin: format!("{b:02x}").repeat(32),
            wg_probe_public_key: Some(Key32([b ^ 0xff; 32])),
            owner: None,
        }
    }

    #[test]
    fn device_lifecycle_and_revision() {
        let s = SqliteStore::in_memory().unwrap();
        let r0 = s.revision().unwrap();
        let a = s.add_device(nd("a", 1), 100, 10).unwrap();
        let b = s.add_device(nd("b", 2), 100, 10).unwrap();
        assert_eq!((a.addr_index, b.addr_index), (2, 3));
        assert!(s.revision().unwrap() > r0);
        // Duplicate key rejected.
        assert!(s.add_device(nd("c", 1), 100, 10).is_err());
        // Purge only after revoke; index is reused.
        assert!(!s.purge_device("a").unwrap());
        assert!(s.revoke_device("a", Some("lost")).unwrap());
        assert!(!s.revoke_device("a", None).unwrap(), "idempotent");
        assert!(s.purge_device("a").unwrap());
        assert_eq!(s.add_device(nd("d", 4), 100, 10).unwrap().addr_index, 2);
        // Limits.
        assert!(s.add_device(nd("e", 5), 3, 10).is_err(), "address space");
        assert!(s.add_device(nd("f", 6), 100, 2).is_err(), "device limit");
        // Secrets only on request.
        assert!(s.devices(false).unwrap().iter().all(|d| d.wg_psk.is_none()));
        assert!(s.devices(true).unwrap().iter().all(|d| d.wg_psk.is_some()));
    }

    #[test]
    fn rekey_unrevokes_and_changes_keys() {
        let s = SqliteStore::in_memory().unwrap();
        s.add_device(nd("a", 1), 100, 10).unwrap();
        s.revoke_device("a", None).unwrap();
        let r = s
            .rekey_device(
                "a",
                Key32([9; 32]),
                Secret32::new([9; 32]),
                &"99".repeat(32),
                None,
            )
            .unwrap();
        assert!(r.revoked_at.is_none());
        assert_eq!(r.wg_public_key, Key32([9; 32]));
    }

    #[test]
    fn servers_and_reports() {
        let s = SqliteStore::in_memory().unwrap();
        s.add_server(
            "fra",
            "Frankfurt",
            "203.0.113.1",
            Some("DE"),
            &sha256_hex("tok"),
        )
        .unwrap();
        assert!(s.add_server("fra", "dup", "x", None, "h").is_err());
        assert_eq!(
            s.server_by_token(&sha256_hex("tok")).unwrap().unwrap().id,
            "fra"
        );
        assert!(s.server_by_token(&sha256_hex("bad")).unwrap().is_none());
        s.add_device(nd("a", 1), 100, 10).unwrap();
        let rep = SessionReport {
            device_id: "a".into(),
            transport: "wireguard".into(),
            rx_bytes: 10,
            tx_bytes: 20,
            age_s: 5,
            rtt_ms: None,
        };
        s.record_report(
            "fra",
            &ServerInfo::default(),
            &NodeHealth::default(),
            3,
            &[rep],
        )
        .unwrap();
        let sess = s.sessions(0).unwrap();
        assert_eq!(sess.len(), 1);
        assert!(s.device("a").unwrap().unwrap().last_seen.is_some());
        s.update_server("fra", None, None, None, Some(false))
            .unwrap();
        assert!(!s.servers().unwrap()[0].enabled);
        assert!(s
            .update_server("nope", Some("x"), None, None, None)
            .is_err());
    }

    #[test]
    fn owner_filter_and_suspension() {
        let s = SqliteStore::in_memory().unwrap();
        let mut a = nd("a", 1);
        a.owner = Some("tg:1".into());
        assert_eq!(
            s.add_device(a, 100, 10).unwrap().owner.as_deref(),
            Some("tg:1")
        );
        let mut b = nd("b", 2);
        b.owner = Some("tg:2".into());
        s.add_device(b, 100, 10).unwrap();
        s.add_device(nd("c", 3), 100, 10).unwrap();
        let ids = |v: Vec<DeviceRow>| v.into_iter().map(|d| d.id).collect::<Vec<_>>();
        assert_eq!(ids(s.devices_by_owner("tg:1").unwrap()), vec!["a"]);
        assert!(s.devices_by_owner("tg:3").unwrap().is_empty());
        assert!(s.devices_by_owner("tg:1").unwrap()[0].wg_psk.is_none());
        assert!(s.device("c").unwrap().unwrap().owner.is_none());

        let r0 = s.revision().unwrap();
        assert_eq!(
            s.set_suspended("a", true, Some("subscription expired"))
                .unwrap(),
            SuspendOutcome::Changed
        );
        let r1 = s.revision().unwrap();
        assert!(r1 > r0, "nodes must learn about the suspension");
        let d = s.device("a").unwrap().unwrap();
        assert!(d.suspended && !d.has_access());
        assert_eq!(d.suspend_reason.as_deref(), Some("subscription expired"));
        // Idempotent: same state, no new revision; a new reason is recorded.
        assert_eq!(
            s.set_suspended("a", true, None).unwrap(),
            SuspendOutcome::Unchanged
        );
        assert_eq!(
            s.device("a").unwrap().unwrap().suspend_reason.as_deref(),
            Some("subscription expired")
        );
        assert_eq!(
            s.set_suspended("a", true, Some("blocked")).unwrap(),
            SuspendOutcome::Unchanged
        );
        assert_eq!(
            s.device("a").unwrap().unwrap().suspend_reason.as_deref(),
            Some("blocked")
        );
        assert_eq!(s.revision().unwrap(), r1);
        // Resume clears the reason and bumps the revision once.
        assert_eq!(
            s.set_suspended("a", false, Some("ignored")).unwrap(),
            SuspendOutcome::Changed
        );
        let d = s.device("a").unwrap().unwrap();
        assert!(!d.suspended && d.suspend_reason.is_none() && d.has_access());
        let r2 = s.revision().unwrap();
        assert!(r2 > r1);
        assert_eq!(
            s.set_suspended("a", false, None).unwrap(),
            SuspendOutcome::Unchanged
        );
        assert_eq!(s.revision().unwrap(), r2);
        assert_eq!(
            s.set_suspended("nope", true, None).unwrap(),
            SuspendOutcome::NotFound
        );
        // Revoked devices can be neither suspended nor resumed.
        s.revoke_device("b", None).unwrap();
        assert_eq!(
            s.set_suspended("b", true, None).unwrap(),
            SuspendOutcome::Revoked
        );
        assert_eq!(
            s.set_suspended("b", false, None).unwrap(),
            SuspendOutcome::Revoked
        );
        // New keys do not lift a suspension.
        s.set_suspended("a", true, None).unwrap();
        let r = s
            .rekey_device(
                "a",
                Key32([8; 32]),
                Secret32::new([8; 32]),
                &"88".repeat(32),
                None,
            )
            .unwrap();
        assert!(r.suspended);
    }

    #[test]
    fn migrates_v2_database_preserving_data() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("control.db");
        // A database written by the previous release (schema v2): its schema
        // is exactly the first two migrations, which never change.
        {
            let c = Connection::open(&p).unwrap();
            c.execute_batch(MIGRATIONS[0]).unwrap();
            c.execute_batch(MIGRATIONS[1]).unwrap();
            c.execute_batch(
                r#"INSERT INTO meta (key, value) VALUES ('schema_version', '2'), ('revision', '17'),
                     ('setting.profile', '{"dns":["9.9.9.9"],"allow_experimental":true,"allowed_transports":[]}');
                   INSERT INTO servers (id, name, country, host, node_token_hash, created_at, applied_revision, last_seen)
                     VALUES ('fra', 'Frankfurt', 'DE', '203.0.113.1', 'tokenhash', 100, 17, 200);
                   INSERT INTO sessions (server_id, device_id, transport, rx_bytes, tx_bytes, age_s, rtt_ms, reported_at)
                     VALUES ('fra', 'old', 'wireguard', 1, 2, 3, NULL, 200);
                   INSERT INTO audit (ts, actor, action, target, detail) VALUES (5, 'admin', 'device.add', 'old', 'phone');"#,
            )
            .unwrap();
            for (id, idx, b, revoked) in [("old", 2, 1u8, None), ("gone", 3, 2u8, Some(150i64))] {
                c.execute(
                    "INSERT INTO devices (id, name, addr_index, wg_public_key, wg_psk, nqx_pin, created_at,
                       revoked_at, revoke_reason, last_seen, rx_bytes, tx_bytes, wg_probe_public_key)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 100, ?7, ?8, 190, 1000, 2000, ?9)",
                    params![
                        id,
                        format!("{id} phone"),
                        idx,
                        Key32([b; 32]).to_base64(),
                        Secret32::new([b; 32]).to_base64(),
                        format!("{b:02x}").repeat(32),
                        revoked,
                        revoked.map(|_| "lost"),
                        Key32([b ^ 0xff; 32]).to_base64(),
                    ],
                )
                .unwrap();
            }
        }
        let s = SqliteStore::open(&p).unwrap();
        let version: String = s
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION.to_string());
        assert_eq!(SCHEMA_VERSION, 3);
        assert_eq!(s.revision().unwrap(), 17, "revision preserved");
        assert!(s
            .get_setting("profile")
            .unwrap()
            .unwrap()
            .contains("9.9.9.9"));
        let servers = s.servers().unwrap();
        assert_eq!(
            (
                servers.len(),
                servers[0].applied_revision,
                servers[0].last_seen
            ),
            (1, 17, Some(200))
        );
        assert_eq!(s.server_by_token("tokenhash").unwrap().unwrap().id, "fra");
        assert_eq!(s.sessions(0).unwrap().len(), 1);
        assert_eq!(s.audit_log(10).unwrap()[0].target.as_deref(), Some("old"));

        let devs = s.devices(true).unwrap();
        assert_eq!(devs.len(), 2);
        let old = devs.iter().find(|d| d.id == "old").unwrap();
        assert_eq!(old.name, "old phone");
        assert_eq!(old.addr_index, 2);
        assert_eq!(old.wg_public_key, Key32([1; 32]));
        assert_eq!(old.wg_psk.as_ref().unwrap().expose(), &[1; 32]);
        assert_eq!(old.nqx_pin, "01".repeat(32));
        assert_eq!(old.wg_probe_public_key, Some(Key32([0xfe; 32])));
        assert_eq!(
            (old.created_at, old.last_seen, old.rx_bytes, old.tx_bytes),
            (100, Some(190), 1000, 2000)
        );
        assert!(old.revoked_at.is_none() && old.has_access());
        // New columns get neutral values.
        assert!(old.owner.is_none() && !old.suspended && old.suspend_reason.is_none());
        let gone = devs.iter().find(|d| d.id == "gone").unwrap();
        assert_eq!(
            (gone.revoked_at, gone.revoke_reason.as_deref()),
            (Some(150), Some("lost"))
        );

        // New features work on the migrated database.
        assert_eq!(
            s.set_suspended("old", true, Some("subscription expired"))
                .unwrap(),
            SuspendOutcome::Changed
        );
        assert!(s.revision().unwrap() > 17);
        assert_eq!(
            s.set_suspended("gone", true, None).unwrap(),
            SuspendOutcome::Revoked
        );
        let mut n = nd("new", 9);
        n.owner = Some("tg:42".into());
        assert_eq!(s.add_device(n, 100, 10).unwrap().addr_index, 4);
        drop(s);
        // Reopening does not migrate again and keeps everything.
        let s = SqliteStore::open(&p).unwrap();
        assert!(s.device("old").unwrap().unwrap().suspended);
        assert_eq!(s.devices_by_owner("tg:42").unwrap().len(), 1);
    }

    #[test]
    fn refuses_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("db");
        drop(SqliteStore::open(&p).unwrap());
        let c = Connection::open(&p).unwrap();
        c.execute(
            "UPDATE meta SET value = '99' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
        drop(c);
        assert!(SqliteStore::open(&p).is_err());
    }
}
