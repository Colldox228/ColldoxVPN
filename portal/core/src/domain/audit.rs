//! Portal audit log: every administrative change (actor `admin:<tg_id>`),
//! plus system events worth keeping.

use rusqlite::{params, Connection};
use serde::Serialize;

use super::{Page, Portal, PortalResult};
use crate::db::DbResult;
use crate::util::truncate_chars;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditEntry {
    pub id: i64,
    pub actor: String,
    pub action: String,
    pub target: Option<String>,
    pub details: Option<String>,
    pub created_at: i64,
}

/// Entries per page of [`Portal::list_audit`].
pub const AUDIT_PAGE: u32 = 50;

pub(crate) fn insert(
    c: &Connection,
    actor: &str,
    action: &str,
    target: Option<&str>,
    details: Option<&str>,
    now: i64,
) -> DbResult<()> {
    c.execute(
        "INSERT INTO audit (actor, action, target, details, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            truncate_chars(actor, 64),
            truncate_chars(action, 64),
            target.map(|t| truncate_chars(t, 128)),
            details.map(|d| truncate_chars(d, 1000)),
            now
        ],
    )?;
    Ok(())
}

impl Portal {
    /// Records an audit entry. Never pass secrets in `details`.
    pub async fn audit(
        &self,
        actor: &str,
        action: &str,
        target: Option<&str>,
        details: Option<&str>,
    ) -> PortalResult<()> {
        let now = self.now();
        self.db()
            .with(|c| insert(c, actor, action, target, details, now))?;
        Ok(())
    }

    /// Newest first, [`AUDIT_PAGE`] per page (1-based).
    pub async fn list_audit(&self, page: u32) -> PortalResult<Page<AuditEntry>> {
        let page = page.max(1);
        let offset = Page::<AuditEntry>::offset(page, AUDIT_PAGE);
        Ok(self.db().with(|c| {
            let total: i64 = c.query_row("SELECT COUNT(*) FROM audit", [], |r| r.get(0))?;
            let mut st = c.prepare(
                "SELECT id, actor, action, target, details, created_at FROM audit
                 ORDER BY id DESC LIMIT ?1 OFFSET ?2",
            )?;
            let items = st
                .query_map(params![AUDIT_PAGE, offset], |r| {
                    Ok(AuditEntry {
                        id: r.get(0)?,
                        actor: r.get(1)?,
                        action: r.get(2)?,
                        target: r.get(3)?,
                        details: r.get(4)?,
                        created_at: r.get(5)?,
                    })
                })?
                .collect::<DbResult<Vec<_>>>()?;
            Ok(Page {
                items,
                page,
                per_page: AUDIT_PAGE,
                total,
            })
        })?)
    }
}
