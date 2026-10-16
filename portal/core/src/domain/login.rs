//! Web login: one-time links from the bot, sessions, Telegram Login
//! Widget check (design §9 «Безопасность веба»).
//!
//! * Login tokens: 32 random bytes (base64url) handed out once; the
//!   database keeps only SHA-256; 10 minutes; single use.
//! * Sessions: 32 random bytes (cookie `nq_session`), SHA-256 in the
//!   database; 30 days, admin sessions 12 hours; a CSRF token per session.

use std::collections::BTreeMap;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use super::users::{load_user, require_user, TgUser, User};
use super::{Portal, PortalError, PortalResult};
use crate::util::{random_token, sha256_hex, truncate_chars, DAY};

pub const LOGIN_TOKEN_TTL_S: i64 = 600;
pub const SESSION_TTL_S: i64 = 30 * DAY;
pub const ADMIN_SESSION_TTL_S: i64 = 12 * 3600;
/// `last_seen_at` is refreshed at most this often.
const SEEN_REFRESH_S: i64 = 60;
/// Widget `auth_date` limits.
pub const WIDGET_MAX_AGE_S: i64 = DAY;
pub const WIDGET_ADMIN_MAX_AGE_S: i64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginPurpose {
    /// Personal cabinet.
    Lk,
    /// Admin panel (admins only, 12-hour session).
    Admin,
}

impl LoginPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            LoginPurpose::Lk => "lk",
            LoginPurpose::Admin => "admin",
        }
    }
}

/// A valid session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionInfo {
    pub user: User,
    pub csrf: String,
    pub admin: bool,
    pub created_at: i64,
    pub expires_at: i64,
}

impl SessionInfo {
    /// Checks the `csrf` field of a submitted form against the session's
    /// token (constant time; empty never matches).
    pub fn check_csrf(&self, submitted: &str) -> bool {
        !submitted.is_empty()
            && submitted.len() == self.csrf.len()
            && bool::from(self.csrf.as_bytes().ct_eq(submitted.as_bytes()))
    }
}

fn link_invalid() -> PortalError {
    PortalError::invalid("Ссылка для входа недействительна или устарела. Получите новую в боте.")
}

impl Portal {
    /// One-time login link token (raw value; only its hash is stored).
    pub async fn create_login_token(
        &self,
        user_id: i64,
        purpose: LoginPurpose,
    ) -> PortalResult<String> {
        let user = self.user_by_id(user_id).await?;
        if user.blocked {
            return Err(PortalError::Blocked);
        }
        if purpose == LoginPurpose::Admin && !self.is_admin(&user) {
            return Err(PortalError::Forbidden);
        }
        let raw = random_token();
        let now = self.now();
        self.db().with(|c| {
            c.execute(
                "INSERT INTO login_tokens (token_hash, user_id, purpose, expires_at) VALUES (?1, ?2, ?3, ?4)",
                params![sha256_hex(raw.as_bytes()), user_id, purpose.as_str(), now + LOGIN_TOKEN_TTL_S],
            )
        })?;
        Ok(raw)
    }

    /// Uses a login token once. Unknown, expired, used or wrong-purpose
    /// tokens all give the same error.
    pub async fn consume_login_token(
        &self,
        raw: &str,
        purpose: LoginPurpose,
    ) -> PortalResult<User> {
        if raw.is_empty() || raw.len() > 128 {
            return Err(link_invalid());
        }
        let hash = sha256_hex(raw.as_bytes());
        let now = self.now();
        let user = self.db().tx(|tx| -> PortalResult<User> {
            let n = tx.execute(
                "UPDATE login_tokens SET used_at = ?3 WHERE token_hash = ?1 AND purpose = ?2
                 AND used_at IS NULL AND expires_at > ?3",
                params![hash, purpose.as_str(), now],
            )?;
            if n != 1 {
                return Err(link_invalid());
            }
            let uid: i64 = tx.query_row(
                "SELECT user_id FROM login_tokens WHERE token_hash = ?1",
                params![hash],
                |r| r.get(0),
            )?;
            require_user(tx, uid)
        })?;
        if user.blocked {
            return Err(PortalError::Blocked);
        }
        if purpose == LoginPurpose::Admin && !self.is_admin(&user) {
            return Err(PortalError::Forbidden);
        }
        Ok(user)
    }

    /// New session: `(raw session id for the cookie, csrf token)`.
    pub async fn create_session(
        &self,
        user_id: i64,
        admin: bool,
        ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> PortalResult<(String, String)> {
        let user = self.user_by_id(user_id).await?;
        if user.blocked {
            return Err(PortalError::Blocked);
        }
        if admin && !self.is_admin(&user) {
            return Err(PortalError::Forbidden);
        }
        let raw = random_token();
        let csrf = random_token();
        let now = self.now();
        let ttl = if admin {
            ADMIN_SESSION_TTL_S
        } else {
            SESSION_TTL_S
        };
        self.db().with(|c| {
            c.execute(
                "INSERT INTO sessions (id_hash, user_id, csrf, admin, created_at, expires_at, last_seen_at, ip, user_agent)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5, ?7, ?8)",
                params![
                    sha256_hex(raw.as_bytes()),
                    user_id,
                    csrf,
                    admin as i64,
                    now,
                    now + ttl,
                    ip.map(|s| truncate_chars(s, 64)),
                    user_agent.map(|s| truncate_chars(s, 256)),
                ],
            )
        })?;
        Ok((raw, csrf))
    }

    /// The session for a cookie value, if valid (not expired, user not
    /// blocked; admin sessions only while the user is still an admin).
    pub async fn session(&self, raw_id: &str) -> PortalResult<Option<SessionInfo>> {
        if raw_id.is_empty() || raw_id.len() > 128 {
            return Ok(None);
        }
        let hash = sha256_hex(raw_id.as_bytes());
        let now = self.now();
        let row = self.db().with(|c| {
            c.query_row(
                "SELECT user_id, csrf, admin, created_at, expires_at, last_seen_at FROM sessions
                 WHERE id_hash = ?1 AND expires_at > ?2",
                params![hash, now],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)? != 0,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()
        })?;
        let Some((uid, csrf, admin, created_at, expires_at, seen)) = row else {
            return Ok(None);
        };
        let Some(user) = self.db().with(|c| load_user(c, uid))? else {
            return Ok(None);
        };
        if user.blocked || (admin && !self.is_admin(&user)) {
            return Ok(None);
        }
        if now - seen >= SEEN_REFRESH_S {
            self.db().with(|c| {
                c.execute(
                    "UPDATE sessions SET last_seen_at = ?2 WHERE id_hash = ?1",
                    params![hash, now],
                )
            })?;
        }
        Ok(Some(SessionInfo {
            user,
            csrf,
            admin,
            created_at,
            expires_at,
        }))
    }

    pub async fn destroy_session(&self, raw_id: &str) -> PortalResult<()> {
        let hash = sha256_hex(raw_id.as_bytes());
        self.db()
            .with(|c| c.execute("DELETE FROM sessions WHERE id_hash = ?1", params![hash]))?;
        Ok(())
    }

    /// Ends every session of a user («выйти везде»).
    pub async fn destroy_user_sessions(&self, user_id: i64) -> PortalResult<()> {
        self.db()
            .with(|c| c.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id]))?;
        Ok(())
    }

    /// Removes expired sessions and old login tokens.
    pub(crate) fn cleanup_login(&self, now: i64) -> PortalResult<usize> {
        Ok(self.db().with(|c| {
            let a = c.execute("DELETE FROM sessions WHERE expires_at <= ?1", params![now])?;
            let b = c.execute(
                "DELETE FROM login_tokens WHERE expires_at <= ?1",
                params![now - DAY],
            )?;
            Ok(a + b)
        })?)
    }
}

/// Why a Telegram Login Widget callback was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WidgetError {
    #[error("missing field {0}")]
    Missing(&'static str),
    #[error("bad hash")]
    BadHash,
    #[error("auth_date too old or in the future")]
    Expired,
}

/// Checks the Telegram Login Widget fields (`id, first_name, last_name,
/// username, photo_url, auth_date, hash`):
/// `hash == hex(HMAC-SHA256(key = SHA-256(bot_token), data_check_string))`
/// where `data_check_string` is the sorted `key=value` pairs without `hash`
/// joined by `\n`; compared in constant time; `auth_date` not older than
/// `max_age_s` (24 h, admin 1 h).
pub fn verify_widget(
    fields: &BTreeMap<String, String>,
    bot_token_sha256: &[u8; 32],
    now: i64,
    max_age_s: i64,
) -> Result<TgUser, WidgetError> {
    let hash = fields.get("hash").ok_or(WidgetError::Missing("hash"))?;
    let dcs = fields
        .iter()
        .filter(|(k, _)| k.as_str() != "hash")
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, bot_token_sha256);
    let expected = hex::encode(ring::hmac::sign(&key, dcs.as_bytes()).as_ref());
    if !bool::from(
        expected
            .as_bytes()
            .ct_eq(hash.to_ascii_lowercase().as_bytes()),
    ) {
        return Err(WidgetError::BadHash);
    }
    let auth_date: i64 = fields
        .get("auth_date")
        .and_then(|v| v.parse().ok())
        .ok_or(WidgetError::Missing("auth_date"))?;
    if auth_date > now + 60 || now - auth_date > max_age_s {
        return Err(WidgetError::Expired);
    }
    let id: i64 = fields
        .get("id")
        .and_then(|v| v.parse().ok())
        .filter(|&i| i > 0)
        .ok_or(WidgetError::Missing("id"))?;
    Ok(TgUser {
        id,
        username: fields.get("username").cloned(),
        first_name: fields.get("first_name").cloned().unwrap_or_default(),
        last_name: fields.get("last_name").cloned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(token: &str, fields: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut m: BTreeMap<String, String> = fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let dcs = m
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n");
        let key = ring::hmac::Key::new(
            ring::hmac::HMAC_SHA256,
            &crate::util::sha256(token.as_bytes()),
        );
        m.insert(
            "hash".into(),
            hex::encode(ring::hmac::sign(&key, dcs.as_bytes()).as_ref()),
        );
        m
    }

    #[test]
    fn widget_signature_and_age() {
        let token = "123456:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let key = crate::util::sha256(token.as_bytes());
        let now = 1_800_000_000;
        let f = signed(
            token,
            &[
                ("id", "42"),
                ("first_name", "Иван"),
                ("username", "ivan"),
                ("auth_date", &(now - 100).to_string()),
            ],
        );
        // Independent vector (Python: hmac.new(sha256(token).digest(),
        // data_check_string, sha256).hexdigest()).
        assert_eq!(
            f["hash"],
            "7ea392313535bb669bcaf528515cd7e7d090a5d010ca31f55653a85abe6db732"
        );
        let u = verify_widget(&f, &key, now, WIDGET_MAX_AGE_S).unwrap();
        assert_eq!(u.id, 42);
        assert_eq!(u.username.as_deref(), Some("ivan"));
        // Wrong hash.
        let mut bad = f.clone();
        bad.insert("first_name".into(), "Пётр".into());
        assert_eq!(
            verify_widget(&bad, &key, now, WIDGET_MAX_AGE_S),
            Err(WidgetError::BadHash)
        );
        // Other bot's token.
        let other = crate::util::sha256(b"999:BBBB");
        assert_eq!(
            verify_widget(&f, &other, now, WIDGET_MAX_AGE_S),
            Err(WidgetError::BadHash)
        );
        // Too old for an admin session (1 h), fine for the cabinet (24 h).
        let old = signed(
            token,
            &[
                ("id", "42"),
                ("first_name", "И"),
                ("auth_date", &(now - 7200).to_string()),
            ],
        );
        assert!(verify_widget(&old, &key, now, WIDGET_MAX_AGE_S).is_ok());
        assert_eq!(
            verify_widget(&old, &key, now, WIDGET_ADMIN_MAX_AGE_S),
            Err(WidgetError::Expired)
        );
        let ancient = signed(
            token,
            &[
                ("id", "42"),
                ("first_name", "И"),
                ("auth_date", &(now - 2 * DAY).to_string()),
            ],
        );
        assert_eq!(
            verify_widget(&ancient, &key, now, WIDGET_MAX_AGE_S),
            Err(WidgetError::Expired)
        );
        let mut nohash = f.clone();
        nohash.remove("hash");
        assert_eq!(
            verify_widget(&nohash, &key, now, WIDGET_MAX_AGE_S),
            Err(WidgetError::Missing("hash"))
        );
    }
}
