//! Referral program statistics and links (design §6 «Рефералы»; the
//! bonuses themselves are paid in [`Portal::mark_paid`]).

use rusqlite::params;
use serde::Serialize;

use super::users::load_user;
use super::{Portal, PortalError, PortalResult};
use crate::money::Money;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReferralStats {
    /// The user's `ref_code`.
    pub link_code: String,
    /// Users who joined with the code.
    pub invited: i64,
    /// Invited users with at least one paid top-up.
    pub paid: i64,
    /// Referral bonuses received.
    pub earned: Money,
}

/// `https://t.me/<bot>?start=ref_<code>`
pub fn bot_referral_link(bot_username: &str, code: &str) -> String {
    crate::telegram::start_link(bot_username, &format!("ref_{code}"))
}

/// `<public_url>/?ref=<code>` (empty when the site is not public).
pub fn site_referral_link(public_url: &str, code: &str) -> String {
    if public_url.is_empty() {
        String::new()
    } else {
        format!("{}/?ref={code}", public_url.trim_end_matches('/'))
    }
}

impl Portal {
    pub async fn referral_stats(&self, user_id: i64) -> PortalResult<ReferralStats> {
        self.db().with(|c| {
            let Some(u) = load_user(c, user_id)? else {
                return Ok(Err(PortalError::NotFound));
            };
            let invited: i64 = c.query_row(
                "SELECT COUNT(*) FROM users WHERE referrer_id = ?1",
                params![user_id],
                |r| r.get(0),
            )?;
            let paid: i64 = c.query_row(
                "SELECT COUNT(DISTINCT p.user_id) FROM payments p JOIN users u ON u.id = p.user_id
                 WHERE u.referrer_id = ?1 AND p.status IN ('paid', 'refunded')
                 AND p.provider IN ('stars', 'cryptobot')",
                params![user_id],
                |r| r.get(0),
            )?;
            let earned: i64 = c.query_row(
                "SELECT COALESCE(SUM(delta_minor), 0) FROM ledger WHERE user_id = ?1 AND kind = 'referral_bonus'",
                params![user_id],
                |r| r.get(0),
            )?;
            Ok(Ok(ReferralStats {
                link_code: u.ref_code,
                invited,
                paid,
                earned: Money::from_minor(earned),
            }))
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            bot_referral_link("Nyqorix_vpn_bot", "abcd1234"),
            "https://t.me/Nyqorix_vpn_bot?start=ref_abcd1234"
        );
        assert_eq!(
            site_referral_link("https://vpn.example.com", "abcd1234"),
            "https://vpn.example.com/?ref=abcd1234"
        );
        assert_eq!(site_referral_link("", "abcd1234"), "");
    }
}
