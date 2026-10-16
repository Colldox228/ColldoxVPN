//! SQLite storage (design §5): schema, migrations, connection handling.
//!
//! One connection behind a mutex: the portal serves one bot and one site,
//! and SQLite with WAL handles that load easily. Closures passed to
//! [`Db::with`] and [`Db::tx`] are synchronous, so the lock is never held
//! across an `.await`. Writes that must be atomic (a ledger row and the
//! cached balance, a payment and its bonuses) happen in one [`Db::tx`].
//!
//! Versioning: `meta.schema_version`. Each entry of [`MIGRATIONS`] moves
//! the schema one version up inside a transaction; a binary refuses to open
//! a database whose schema is newer than it knows.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

/// Schema version this binary writes.
pub const SCHEMA_VERSION: i64 = 1;

/// Schema v1 — table and column names are the contract of design §5.
const SCHEMA_V1: &str = r#"
CREATE TABLE users (
  id INTEGER PRIMARY KEY,
  tg_id INTEGER NOT NULL UNIQUE,
  username TEXT, first_name TEXT, last_name TEXT,
  created_at INTEGER NOT NULL, last_seen_at INTEGER NOT NULL,
  referrer_id INTEGER REFERENCES users(id),
  ref_code TEXT NOT NULL UNIQUE,
  balance_minor INTEGER NOT NULL DEFAULT 0,
  blocked INTEGER NOT NULL DEFAULT 0, blocked_reason TEXT,
  is_admin INTEGER NOT NULL DEFAULT 0,
  bot_blocked INTEGER NOT NULL DEFAULT 0,
  trial_used INTEGER NOT NULL DEFAULT 0,
  welcome_bonus_paid INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE ledger (
  id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id),
  delta_minor INTEGER NOT NULL,
  kind TEXT NOT NULL,
  ref TEXT,
  note TEXT, actor TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX ledger_once ON ledger(user_id, kind, ref)
  WHERE kind IN ('topup','referral_bonus','welcome_bonus','refund');
CREATE TABLE plans (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL, devices INTEGER NOT NULL,
  active INTEGER NOT NULL DEFAULT 1, sort INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE plan_prices (
  plan_id TEXT NOT NULL REFERENCES plans(id), months INTEGER NOT NULL,
  price_minor INTEGER NOT NULL, PRIMARY KEY (plan_id, months)
);
CREATE TABLE subscriptions (
  user_id INTEGER PRIMARY KEY REFERENCES users(id),
  plan_id TEXT NOT NULL REFERENCES plans(id),
  expires_at INTEGER NOT NULL,
  auto_renew INTEGER NOT NULL DEFAULT 0,
  devices_suspended INTEGER NOT NULL DEFAULT 0,
  notified_3d INTEGER NOT NULL DEFAULT 0, notified_1d INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL
);
CREATE TABLE purchases (
  id TEXT PRIMARY KEY, user_id INTEGER NOT NULL, plan_id TEXT NOT NULL,
  months INTEGER NOT NULL, price_minor INTEGER NOT NULL,
  kind TEXT NOT NULL,
  starts_at INTEGER NOT NULL, ends_at INTEGER NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE devices (
  id TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id),
  name TEXT NOT NULL,
  platform TEXT NOT NULL,
  created_at INTEGER NOT NULL, last_profile_at INTEGER NOT NULL
);
CREATE TABLE payments (
  id TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL,
  provider TEXT NOT NULL,
  amount_minor INTEGER NOT NULL,
  provider_amount TEXT NOT NULL,
  status TEXT NOT NULL,
  provider_ref TEXT UNIQUE,
  pay_url TEXT,
  created_at INTEGER NOT NULL, paid_at INTEGER, refunded_at INTEGER
);
CREATE TABLE login_tokens (
  token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL,
  purpose TEXT NOT NULL,
  expires_at INTEGER NOT NULL, used_at INTEGER
);
CREATE TABLE sessions (
  id_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL,
  csrf TEXT NOT NULL, admin INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL, ip TEXT, user_agent TEXT
);
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE outbox (
  id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL,
  kind TEXT NOT NULL, payload TEXT NOT NULL,
  created_at INTEGER NOT NULL, sent_at INTEGER, attempts INTEGER NOT NULL DEFAULT 0,
  error TEXT
);
CREATE TABLE scheduled_deletes (
  chat_id INTEGER NOT NULL, message_id INTEGER NOT NULL, delete_at INTEGER NOT NULL,
  PRIMARY KEY (chat_id, message_id)
);
CREATE TABLE broadcasts (
  id INTEGER PRIMARY KEY, text TEXT NOT NULL, created_by TEXT NOT NULL,
  created_at INTEGER NOT NULL, status TEXT NOT NULL,
  total INTEGER NOT NULL DEFAULT 0, sent INTEGER NOT NULL DEFAULT 0,
  failed INTEGER NOT NULL DEFAULT 0, cursor_user_id INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE audit (
  id INTEGER PRIMARY KEY, actor TEXT NOT NULL, action TEXT NOT NULL,
  target TEXT, details TEXT, created_at INTEGER NOT NULL
);
CREATE TABLE metrics_samples (
  ts INTEGER NOT NULL, server_id TEXT NOT NULL, online INTEGER NOT NULL,
  sessions INTEGER NOT NULL, rx_bytes INTEGER NOT NULL, tx_bytes INTEGER NOT NULL,
  PRIMARY KEY (ts, server_id)
);
CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);

-- Indexes for the queries in domain/* (not part of the column contract).
CREATE INDEX ledger_user ON ledger(user_id, id);
CREATE INDEX users_referrer ON users(referrer_id);
CREATE INDEX purchases_user ON purchases(user_id, created_at);
CREATE INDEX devices_user ON devices(user_id);
CREATE INDEX payments_user ON payments(user_id, created_at);
CREATE INDEX payments_status ON payments(status, provider, created_at);
CREATE INDEX login_tokens_expiry ON login_tokens(expires_at);
CREATE INDEX sessions_user ON sessions(user_id);
CREATE INDEX sessions_expiry ON sessions(expires_at);
CREATE INDEX outbox_pending ON outbox(sent_at, id);
CREATE INDEX scheduled_deletes_due ON scheduled_deletes(delete_at);
CREATE INDEX audit_time ON audit(created_at);
CREATE INDEX metrics_server ON metrics_samples(server_id, ts);
CREATE INDEX subscriptions_expiry ON subscriptions(expires_at);

-- Default plans (§6); the admin panel changes them later.
INSERT INTO plans (id, name, devices, active, sort) VALUES
  ('standard', 'Стандарт', 3, 1, 10),
  ('premium', 'Премиум', 5, 1, 20);
INSERT INTO plan_prices (plan_id, months, price_minor) VALUES
  ('standard', 1, 19900), ('standard', 3, 54900), ('standard', 6, 99900), ('standard', 12, 179900),
  ('premium', 1, 29900), ('premium', 3, 79900), ('premium', 6, 149900), ('premium', 12, 269900);
"#;

/// `MIGRATIONS[i]` upgrades the schema from version `i` to `i + 1`.
pub const MIGRATIONS: &[&str] = &[SCHEMA_V1];

/// Database errors are internal: callers turn them into
/// [`crate::domain::PortalError::Internal`].
pub type DbResult<T> = rusqlite::Result<T>;

pub struct Db {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Db")
    }
}

impl Db {
    /// Opens (creating if needed, mode 0600) and migrates the database.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("creating {}", dir.display()))?;
            }
        }
        if !path.exists() {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .with_context(|| format!("creating {}", path.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("opening database {}", path.display()))?;
        Self::init(conn, true)
    }

    /// A private in-memory database (tests, tools).
    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, false)
    }

    fn init(mut conn: Connection, wal: bool) -> Result<Self> {
        if wal {
            let mode: String =
                conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
            if !mode.eq_ignore_ascii_case("wal") {
                bail!("SQLite refused WAL mode (got {mode})");
            }
        }
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(Duration::from_secs(5))?;
        register_functions(&conn)?;
        migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave a transaction open
        // (rusqlite rolls back on drop), so the connection stays usable.
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Runs `f` with the connection (autocommit; one statement at a time).
    pub fn with<T>(&self, f: impl FnOnce(&Connection) -> DbResult<T>) -> DbResult<T> {
        f(&self.lock())
    }

    /// Runs `f` in a transaction: committed if `f` returns `Ok`, rolled back
    /// otherwise.
    pub fn tx<T, E: From<rusqlite::Error>>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut c = self.lock();
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    /// Current schema version.
    pub fn schema_version(&self) -> DbResult<i64> {
        self.with(read_version)
    }

    /// Value from the `kv` table.
    pub fn kv_get(&self, key: &str) -> DbResult<Option<String>> {
        self.with(|c| {
            c.query_row("SELECT value FROM kv WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()
        })
    }

    pub fn kv_set(&self, key: &str, value: &str) -> DbResult<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO kv (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map(|_| ())
        })
    }

    pub fn kv_delete(&self, key: &str) -> DbResult<()> {
        self.with(|c| {
            c.execute("DELETE FROM kv WHERE key = ?1", params![key])
                .map(|_| ())
        })
    }
}

/// SQL functions the queries use: `portal_lower(text)` lowercases with
/// Unicode rules (SQLite's `lower()` and `LIKE` fold ASCII only, so
/// «Иван» would not match «иван»).
fn register_functions(conn: &Connection) -> DbResult<()> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        "portal_lower",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(ctx.get::<Option<String>>(0)?.map(|s| s.to_lowercase())),
    )
}

fn read_version(c: &Connection) -> DbResult<i64> {
    Ok(c.query_row(
        "SELECT value FROM meta WHERE key = 'schema_version'",
        [],
        |r| r.get::<_, String>(0),
    )
    .optional()?
    .and_then(|v| v.parse().ok())
    .unwrap_or(0))
}

/// Brings the schema to [`SCHEMA_VERSION`], one transaction per step.
fn migrate(conn: &mut Connection) -> Result<()> {
    migrate_with(conn, MIGRATIONS)
}

fn migrate_with(conn: &mut Connection, migrations: &[&str]) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )?;
    let version = read_version(conn)?;
    let latest = migrations.len() as i64;
    if version > latest {
        bail!(
            "portal database schema v{version} is newer than this program (v{latest}); \
             refusing to open it — install the newer nyqorix-portal or restore a backup"
        );
    }
    for (i, step) in migrations.iter().enumerate().skip(version as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(step)
            .with_context(|| format!("migrating portal database to v{}", i + 1))?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![(i as i64 + 1).to_string()],
        )?;
        tx.commit()?;
        tracing::info!(version = i + 1, "portal database migrated");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(db: &Db) -> Vec<String> {
        db.with(|c| {
            let mut st =
                c.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
            let v = st
                .query_map([], |r| r.get(0))?
                .collect::<DbResult<Vec<String>>>()?;
            Ok(v)
        })
        .unwrap()
    }

    fn columns(db: &Db, table: &str) -> Vec<String> {
        db.with(|c| {
            let mut st = c.prepare(&format!("PRAGMA table_info({table})"))?;
            let v = st
                .query_map([], |r| r.get(1))?
                .collect::<DbResult<Vec<String>>>()?;
            Ok(v)
        })
        .unwrap()
    }

    #[test]
    fn schema_matches_design() {
        let db = Db::in_memory().unwrap();
        assert_eq!(db.schema_version().unwrap(), 1);
        // Every table and column of design §5, in order.
        let design: &[(&str, &[&str])] = &[
            (
                "audit",
                &["id", "actor", "action", "target", "details", "created_at"],
            ),
            (
                "broadcasts",
                &[
                    "id",
                    "text",
                    "created_by",
                    "created_at",
                    "status",
                    "total",
                    "sent",
                    "failed",
                    "cursor_user_id",
                ],
            ),
            (
                "devices",
                &[
                    "id",
                    "user_id",
                    "name",
                    "platform",
                    "created_at",
                    "last_profile_at",
                ],
            ),
            ("kv", &["key", "value"]),
            (
                "ledger",
                &[
                    "id",
                    "user_id",
                    "delta_minor",
                    "kind",
                    "ref",
                    "note",
                    "actor",
                    "created_at",
                ],
            ),
            (
                "login_tokens",
                &["token_hash", "user_id", "purpose", "expires_at", "used_at"],
            ),
            ("meta", &["key", "value"]),
            (
                "metrics_samples",
                &[
                    "ts",
                    "server_id",
                    "online",
                    "sessions",
                    "rx_bytes",
                    "tx_bytes",
                ],
            ),
            (
                "outbox",
                &[
                    "id",
                    "user_id",
                    "kind",
                    "payload",
                    "created_at",
                    "sent_at",
                    "attempts",
                    "error",
                ],
            ),
            (
                "payments",
                &[
                    "id",
                    "user_id",
                    "provider",
                    "amount_minor",
                    "provider_amount",
                    "status",
                    "provider_ref",
                    "pay_url",
                    "created_at",
                    "paid_at",
                    "refunded_at",
                ],
            ),
            ("plan_prices", &["plan_id", "months", "price_minor"]),
            ("plans", &["id", "name", "devices", "active", "sort"]),
            (
                "purchases",
                &[
                    "id",
                    "user_id",
                    "plan_id",
                    "months",
                    "price_minor",
                    "kind",
                    "starts_at",
                    "ends_at",
                    "created_at",
                ],
            ),
            ("scheduled_deletes", &["chat_id", "message_id", "delete_at"]),
            (
                "sessions",
                &[
                    "id_hash",
                    "user_id",
                    "csrf",
                    "admin",
                    "created_at",
                    "expires_at",
                    "last_seen_at",
                    "ip",
                    "user_agent",
                ],
            ),
            ("settings", &["key", "value"]),
            (
                "subscriptions",
                &[
                    "user_id",
                    "plan_id",
                    "expires_at",
                    "auto_renew",
                    "devices_suspended",
                    "notified_3d",
                    "notified_1d",
                    "updated_at",
                ],
            ),
            (
                "users",
                &[
                    "id",
                    "tg_id",
                    "username",
                    "first_name",
                    "last_name",
                    "created_at",
                    "last_seen_at",
                    "referrer_id",
                    "ref_code",
                    "balance_minor",
                    "blocked",
                    "blocked_reason",
                    "is_admin",
                    "bot_blocked",
                    "trial_used",
                    "welcome_bonus_paid",
                ],
            ),
        ];
        assert_eq!(
            tables(&db),
            design
                .iter()
                .map(|(t, _)| t.to_string())
                .collect::<Vec<_>>()
        );
        for (table, cols) in design {
            assert_eq!(&columns(&db, table), cols, "columns of {table}");
        }
        // Default plans and prices (§6).
        let prices: Vec<(String, i64, i64)> = db
            .with(|c| {
                let mut st = c.prepare(
                    "SELECT plan_id, months, price_minor FROM plan_prices ORDER BY plan_id, months",
                )?;
                let v = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<DbResult<Vec<_>>>()?;
                Ok(v)
            })
            .unwrap();
        let expected: Vec<(String, i64, i64)> = [
            ("premium", 1, 29_900),
            ("premium", 3, 79_900),
            ("premium", 6, 149_900),
            ("premium", 12, 269_900),
            ("standard", 1, 19_900),
            ("standard", 3, 54_900),
            ("standard", 6, 99_900),
            ("standard", 12, 179_900),
        ]
        .into_iter()
        .map(|(p, m, c)| (p.to_string(), m, c))
        .collect();
        assert_eq!(prices, expected);
        let plans: Vec<(String, String, i64)> = db
            .with(|c| {
                let mut st = c.prepare("SELECT id, name, devices FROM plans ORDER BY sort")?;
                let v = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<DbResult<Vec<_>>>()?;
                Ok(v)
            })
            .unwrap();
        assert_eq!(
            plans,
            vec![
                ("standard".into(), "Стандарт".into(), 3),
                ("premium".into(), "Премиум".into(), 5)
            ]
        );
    }

    #[test]
    fn foreign_keys_and_ledger_uniqueness_are_enforced() {
        let db = Db::in_memory().unwrap();
        let fk = db.with(|c| {
            c.execute(
                "INSERT INTO ledger (user_id, delta_minor, kind, actor, created_at) VALUES (999, 1, 'topup', 'system', 0)",
                [],
            )
        });
        assert!(fk.is_err(), "foreign keys are on");
        db.with(|c| {
            c.execute(
                "INSERT INTO users (tg_id, created_at, last_seen_at, ref_code) VALUES (1, 0, 0, 'aaaaaaaa')",
                [],
            )
        })
        .unwrap();
        let ins = |kind: &str| {
            db.with(|c| {
                c.execute(
                    "INSERT INTO ledger (user_id, delta_minor, kind, ref, actor, created_at) VALUES (1, 100, ?1, 'p1', 'system', 0)",
                    params![kind],
                )
            })
        };
        ins("topup").unwrap();
        assert!(ins("topup").is_err(), "a payment is credited once");
        ins("purchase").unwrap();
        ins("purchase").unwrap();
    }

    #[test]
    fn file_database_is_private_wal_and_reopens() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/portal.db");
        {
            let db = Db::open(&path).unwrap();
            db.kv_set("bot_offset", "42").unwrap();
            let mode: String = db
                .with(|c| c.query_row("PRAGMA journal_mode", [], |r| r.get(0)))
                .unwrap();
            assert_eq!(mode, "wal");
            let fk: i64 = db
                .with(|c| c.query_row("PRAGMA foreign_keys", [], |r| r.get(0)))
                .unwrap();
            assert_eq!(fk, 1);
        }
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let db = Db::open(&path).unwrap();
        assert_eq!(db.kv_get("bot_offset").unwrap().as_deref(), Some("42"));
        db.kv_set("bot_offset", "43").unwrap();
        assert_eq!(db.kv_get("bot_offset").unwrap().as_deref(), Some("43"));
        db.kv_delete("bot_offset").unwrap();
        assert_eq!(db.kv_get("bot_offset").unwrap(), None);
        assert_eq!(db.schema_version().unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn migrations_are_stepwise_and_refuse_newer_schema() {
        let mut conn = Connection::open_in_memory().unwrap();
        let steps = [
            "CREATE TABLE a (x INTEGER);",
            "ALTER TABLE a ADD COLUMN y INTEGER;",
        ];
        migrate_with(&mut conn, &steps[..1]).unwrap();
        assert_eq!(read_version(&conn).unwrap(), 1);
        migrate_with(&mut conn, &steps).unwrap();
        assert_eq!(read_version(&conn).unwrap(), 2);
        conn.execute("INSERT INTO a (x, y) VALUES (1, 2)", [])
            .unwrap();
        // Re-running is a no-op.
        migrate_with(&mut conn, &steps).unwrap();
        // An older binary refuses the newer schema.
        let e = migrate_with(&mut conn, &steps[..1]).unwrap_err();
        assert!(e.to_string().contains("newer"), "{e}");
        // A failing step leaves the version untouched.
        let bad = [
            "CREATE TABLE a (x INTEGER);",
            "ALTER TABLE a ADD COLUMN y INTEGER;",
            "NOT SQL",
        ];
        assert!(migrate_with(&mut conn, &bad).is_err());
        assert_eq!(read_version(&conn).unwrap(), 2);
    }

    #[test]
    fn unicode_lower_function() {
        let db = Db::in_memory().unwrap();
        let v: Option<String> = db
            .with(|c| c.query_row("SELECT portal_lower('ИВАН Ёж ABC')", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(v.as_deref(), Some("иван ёж abc"));
        let n: Option<String> = db
            .with(|c| c.query_row("SELECT portal_lower(NULL)", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(n, None);
    }

    #[test]
    fn tx_rolls_back_on_error() {
        let db = Db::in_memory().unwrap();
        let r: Result<(), rusqlite::Error> = db.tx(|tx| {
            tx.execute("INSERT INTO kv (key, value) VALUES ('a', '1')", [])?;
            Err(rusqlite::Error::InvalidQuery)
        });
        assert!(r.is_err());
        assert_eq!(db.kv_get("a").unwrap(), None);
        db.tx::<_, rusqlite::Error>(|tx| {
            tx.execute("INSERT INTO kv (key, value) VALUES ('a', '1')", [])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.kv_get("a").unwrap().as_deref(), Some("1"));
    }
}
