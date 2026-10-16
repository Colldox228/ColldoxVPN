//! Plans, prices and quotes (design §6 «Тарифы», «Подписка»).
//!
//! The pricing rules are pure functions over one connection so that the
//! quote shown to the user and the purchase itself use the same code (the
//! purchase re-checks inside its transaction).

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use super::billing::load_sub;
use super::users::User;
use super::{admin_actor, Portal, PortalError, PortalResult};
use crate::db::DbResult;
use crate::money::Money;
use crate::util::{clean_text, DAY};

/// «Месяц = 30 суток».
pub const MONTH_S: i64 = 30 * DAY;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanView {
    pub id: String,
    pub name: String,
    pub devices: u32,
    /// `(months, price)` sorted by months.
    pub prices: Vec<(u32, Money)>,
    pub active: bool,
    pub sort: i64,
}

impl PlanView {
    pub fn price(&self, months: u32) -> Option<Money> {
        self.prices
            .iter()
            .find(|(m, _)| *m == months)
            .map(|(_, p)| *p)
    }

    /// Price of one month (upgrades and auto-renewal use it).
    pub fn monthly(&self) -> Option<Money> {
        self.price(1)
    }
}

/// Plan as edited in the admin panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEdit {
    pub id: String,
    pub name: String,
    pub devices: u32,
    pub active: bool,
    pub sort: i64,
    pub prices: Vec<(u32, Money)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuoteKind {
    /// No active subscription: starts now.
    New,
    /// Same plan, active: the term is extended.
    Renew,
    /// A plan with more devices, active: same term, prorated price.
    Upgrade,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Quote {
    pub kind: QuoteKind,
    pub plan: String,
    pub plan_name: String,
    /// 0 for upgrades (the term does not change).
    pub months: u32,
    pub price: Money,
    pub balance: Money,
    pub balance_after: Money,
    pub starts_at: i64,
    /// Expiry after the purchase.
    pub expires_at: i64,
}

impl Quote {
    pub fn affordable(&self) -> bool {
        !self.balance_after.is_negative()
    }

    /// How much is missing (zero when affordable).
    pub fn missing(&self) -> Money {
        if self.affordable() {
            Money::ZERO
        } else {
            -self.balance_after
        }
    }
}

/// `ceil((new_1m − cur_1m) · remaining / (30·86400))`, rounded up to whole
/// rubles; never negative.
pub fn upgrade_price(current_monthly: Money, new_monthly: Money, remaining_s: i64) -> Money {
    let diff = (new_monthly.minor() - current_monthly.minor()) as i128;
    if diff <= 0 || remaining_s <= 0 {
        return Money::ZERO;
    }
    let num = diff * remaining_s as i128;
    let den = MONTH_S as i128 * 100;
    let rubles = (num + den - 1) / den;
    Money::from_minor((rubles * 100) as i64)
}

pub(crate) fn load_plan(c: &Connection, id: &str) -> DbResult<Option<PlanView>> {
    let base = c
        .query_row(
            "SELECT id, name, devices, active, sort FROM plans WHERE id = ?1",
            params![id],
            |r| {
                Ok(PlanView {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    devices: r.get::<_, i64>(2)?.max(0) as u32,
                    prices: vec![],
                    active: r.get::<_, i64>(3)? != 0,
                    sort: r.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(mut p) = base else { return Ok(None) };
    let mut st = c.prepare(
        "SELECT months, price_minor FROM plan_prices WHERE plan_id = ?1 ORDER BY months",
    )?;
    p.prices = st
        .query_map(params![id], |r| {
            Ok((r.get::<_, i64>(0)? as u32, Money::from_minor(r.get(1)?)))
        })?
        .collect::<DbResult<Vec<_>>>()?;
    Ok(Some(p))
}

pub(crate) fn load_plans(c: &Connection) -> DbResult<Vec<PlanView>> {
    let ids: Vec<String> = {
        let mut st = c.prepare("SELECT id FROM plans ORDER BY sort, id")?;
        let v = st
            .query_map([], |r| r.get(0))?
            .collect::<DbResult<Vec<_>>>()?;
        v
    };
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(p) = load_plan(c, &id)? {
            out.push(p);
        }
    }
    Ok(out)
}

fn device_count(c: &Connection, user_id: i64) -> DbResult<u32> {
    c.query_row(
        "SELECT COUNT(*) FROM devices WHERE user_id = ?1",
        params![user_id],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n as u32)
}

fn quote(
    kind: QuoteKind,
    plan: &PlanView,
    months: u32,
    price: Money,
    user: &User,
    starts_at: i64,
    expires_at: i64,
) -> Quote {
    Quote {
        kind,
        plan: plan.id.clone(),
        plan_name: plan.name.clone(),
        months,
        price,
        balance: user.balance,
        balance_after: user.balance - price,
        starts_at,
        expires_at,
    }
}

/// What `buy(plan, months)` would do now (§6 «Покупка/продление»).
pub(crate) fn plan_buy(
    c: &Connection,
    user: &User,
    plan_id: &str,
    months: u32,
    now: i64,
) -> PortalResult<Quote> {
    let plan = load_plan(c, plan_id)?.ok_or_else(|| PortalError::invalid("Такого тарифа нет"))?;
    let sub = load_sub(c, user.id)?.filter(|s| s.expires_at > now);
    match sub {
        None => {
            if !plan.active {
                return Err(PortalError::invalid("Этот тариф больше не продаётся"));
            }
            let price = plan
                .price(months)
                .ok_or_else(|| PortalError::invalid("Такого срока для этого тарифа нет"))?;
            let have = device_count(c, user.id)?;
            if have > plan.devices {
                return Err(PortalError::TooManyDevices {
                    have,
                    limit: plan.devices,
                });
            }
            Ok(quote(
                QuoteKind::New,
                &plan,
                months,
                price,
                user,
                now,
                now + months as i64 * MONTH_S,
            ))
        }
        Some(s) if s.plan_id == plan.id => {
            // Renewing the current plan stays possible even if it was
            // withdrawn from sale.
            let price = plan
                .price(months)
                .ok_or_else(|| PortalError::invalid("Такого срока для этого тарифа нет"))?;
            Ok(quote(
                QuoteKind::Renew,
                &plan,
                months,
                price,
                user,
                s.expires_at,
                s.expires_at + months as i64 * MONTH_S,
            ))
        }
        Some(s) => {
            let cur_devices = load_plan(c, &s.plan_id)?.map(|p| p.devices).unwrap_or(0);
            if plan.devices > cur_devices {
                plan_upgrade(c, user, plan_id, now)
            } else if plan.devices < cur_devices {
                Err(PortalError::DowngradeWhileActive)
            } else {
                Err(PortalError::invalid(
                    "Сменить тариф можно после окончания текущей подписки",
                ))
            }
        }
    }
}

/// What `upgrade(to_plan)` would do now (§6 «Улучшение»).
pub(crate) fn plan_upgrade(
    c: &Connection,
    user: &User,
    to_plan: &str,
    now: i64,
) -> PortalResult<Quote> {
    let sub = load_sub(c, user.id)?
        .filter(|s| s.expires_at > now)
        .ok_or(PortalError::NoActiveSubscription)?;
    let to = load_plan(c, to_plan)?.ok_or_else(|| PortalError::invalid("Такого тарифа нет"))?;
    if to.id == sub.plan_id {
        return Err(PortalError::invalid("Этот тариф уже подключён"));
    }
    let cur = load_plan(c, &sub.plan_id)?
        .ok_or_else(|| PortalError::Internal(format!("plan {} is missing", sub.plan_id)))?;
    if to.devices < cur.devices {
        return Err(PortalError::DowngradeWhileActive);
    }
    if to.devices == cur.devices {
        return Err(PortalError::invalid(
            "Улучшить можно только до тарифа с большим числом устройств",
        ));
    }
    if !to.active {
        return Err(PortalError::invalid("Этот тариф больше не продаётся"));
    }
    let (Some(cur_m), Some(to_m)) = (cur.monthly(), to.monthly()) else {
        return Err(PortalError::invalid(
            "Для тарифа не задана цена за месяц — обратитесь в поддержку",
        ));
    };
    let price = upgrade_price(cur_m, to_m, sub.expires_at - now);
    Ok(quote(
        QuoteKind::Upgrade,
        &to,
        0,
        price,
        user,
        now,
        sub.expires_at,
    ))
}

fn valid_plan_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

impl Portal {
    /// All plans (active and withdrawn), in display order.
    pub async fn list_plans(&self) -> PortalResult<Vec<PlanView>> {
        Ok(self.db().with(load_plans)?)
    }

    /// Plans on sale.
    pub async fn active_plans(&self) -> PortalResult<Vec<PlanView>> {
        Ok(self
            .list_plans()
            .await?
            .into_iter()
            .filter(|p| p.active)
            .collect())
    }

    pub async fn plan(&self, id: &str) -> PortalResult<PlanView> {
        self.db()
            .with(|c| load_plan(c, id))?
            .ok_or(PortalError::NotFound)
    }

    pub async fn quote_buy(&self, user_id: i64, plan: &str, months: u32) -> PortalResult<Quote> {
        let now = self.now();
        self.db().with(|c| {
            Ok(super::users::load_user(c, user_id)?
                .ok_or(PortalError::NotFound)
                .and_then(|u| plan_buy(c, &u, plan, months, now)))
        })?
    }

    pub async fn quote_upgrade(&self, user_id: i64, to_plan: &str) -> PortalResult<Quote> {
        let now = self.now();
        self.db().with(|c| {
            Ok(super::users::load_user(c, user_id)?
                .ok_or(PortalError::NotFound)
                .and_then(|u| plan_upgrade(c, &u, to_plan, now)))
        })?
    }

    /// Creates or changes a plan and replaces its prices. Plans are never
    /// deleted (subscriptions and purchases refer to them): withdraw them
    /// with `active = false`.
    pub async fn admin_update_plan(&self, admin: &User, edit: PlanEdit) -> PortalResult<()> {
        self.require_admin(admin)?;
        if !valid_plan_id(&edit.id) {
            return Err(PortalError::invalid(
                "Код тарифа: 1–32 символа a-z, 0-9, _ или -",
            ));
        }
        let name = clean_text(&edit.name, 32)
            .ok_or_else(|| PortalError::invalid("Название тарифа: 1–32 символа"))?;
        if !(1..=50).contains(&edit.devices) {
            return Err(PortalError::invalid("Устройств: от 1 до 50"));
        }
        if edit.prices.is_empty() || edit.prices.len() > 12 {
            return Err(PortalError::invalid("Укажите от 1 до 12 цен"));
        }
        let mut months_seen = std::collections::HashSet::new();
        for (m, p) in &edit.prices {
            if !(1..=36).contains(m) || !months_seen.insert(*m) {
                return Err(PortalError::invalid(
                    "Срок: от 1 до 36 месяцев, без повторов",
                ));
            }
            if !p.is_positive() || p.minor() > 100_000_000 {
                return Err(PortalError::invalid(
                    "Цена: больше нуля и не больше 1 000 000 ₽",
                ));
            }
        }
        if !months_seen.contains(&1) {
            return Err(PortalError::invalid(
                "Нужна цена за 1 месяц: по ней считаются улучшение и автопродление",
            ));
        }
        let now = self.now();
        let details = serde_json::json!({
            "name": name, "devices": edit.devices, "active": edit.active, "sort": edit.sort,
            "prices": edit.prices.iter().map(|(m, p)| (m.to_string(), p.minor())).collect::<std::collections::BTreeMap<_, _>>(),
        })
        .to_string();
        self.db().tx(|tx| -> PortalResult<()> {
            tx.execute(
                "INSERT INTO plans (id, name, devices, active, sort) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, devices = excluded.devices,
                   active = excluded.active, sort = excluded.sort",
                params![edit.id, name, edit.devices, edit.active as i64, edit.sort],
            )?;
            tx.execute(
                "DELETE FROM plan_prices WHERE plan_id = ?1",
                params![edit.id],
            )?;
            for (m, p) in &edit.prices {
                tx.execute(
                    "INSERT INTO plan_prices (plan_id, months, price_minor) VALUES (?1, ?2, ?3)",
                    params![edit.id, m, p.minor()],
                )?;
            }
            super::audit::insert(
                tx,
                &admin_actor(admin),
                "plan.update",
                Some(&edit.id),
                Some(&details),
                now,
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_proration_rounds_up_to_rubles() {
        let std1 = Money::rubles(199);
        let prem1 = Money::rubles(299);
        // Full month left: exactly the difference.
        assert_eq!(upgrade_price(std1, prem1, MONTH_S), Money::rubles(100));
        // Half a month: 50 ₽.
        assert_eq!(upgrade_price(std1, prem1, MONTH_S / 2), Money::rubles(50));
        // 10 days: 100 · 10/30 = 33.33… → 34 ₽.
        assert_eq!(upgrade_price(std1, prem1, 10 * DAY), Money::rubles(34));
        // One second left: still 1 ₽ (rounded up).
        assert_eq!(upgrade_price(std1, prem1, 1), Money::rubles(1));
        // Two months left (after a renewal): twice the difference.
        assert_eq!(upgrade_price(std1, prem1, 2 * MONTH_S), Money::rubles(200));
        // Kopecks in prices: (299,99 − 199,00) · 1/3 = 33,66… → 34 ₽.
        assert_eq!(
            upgrade_price(
                Money::from_minor(19_900),
                Money::from_minor(29_999),
                10 * DAY
            ),
            Money::rubles(34)
        );
        // Never negative, nothing for an expired subscription.
        assert_eq!(upgrade_price(prem1, std1, MONTH_S), Money::ZERO);
        assert_eq!(upgrade_price(std1, prem1, 0), Money::ZERO);
        assert_eq!(upgrade_price(std1, prem1, -5), Money::ZERO);
    }

    #[test]
    fn quote_helpers() {
        let q = Quote {
            kind: QuoteKind::New,
            plan: "standard".into(),
            plan_name: "Стандарт".into(),
            months: 1,
            price: Money::rubles(199),
            balance: Money::rubles(150),
            balance_after: Money::rubles(-49),
            starts_at: 0,
            expires_at: MONTH_S,
        };
        assert!(!q.affordable());
        assert_eq!(q.missing(), Money::rubles(49));
        assert!(valid_plan_id("premium-2"));
        assert!(!valid_plan_id("Premium"));
        assert!(!valid_plan_id(""));
    }
}
