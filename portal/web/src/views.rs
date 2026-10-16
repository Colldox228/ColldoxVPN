//! Formatting for pages (Russian plurals, dates, sizes) and view models
//! shared by several pages (plan cards).

use nyqorix_portal_core::domain::PlanView;
use nyqorix_portal_core::util::{format_date, format_datetime};
use nyqorix_portal_core::Money;

/// Russian plural form for `n`: `one` (1, 21), `few` (2–4, 22–24), `many`.
pub(crate) fn plural<'a>(n: i64, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    let n = n.unsigned_abs() % 100;
    let d = n % 10;
    if (11..=14).contains(&n) {
        many
    } else if d == 1 {
        one
    } else if (2..=4).contains(&d) {
        few
    } else {
        many
    }
}

pub(crate) fn days(n: i64) -> String {
    format!("{n}\u{a0}{}", plural(n, "день", "дня", "дней"))
}

pub(crate) fn months(n: u32) -> String {
    let n = n as i64;
    format!("{n}\u{a0}{}", plural(n, "месяц", "месяца", "месяцев"))
}

pub(crate) fn devices(n: u32) -> String {
    let n = n as i64;
    format!(
        "{n}\u{a0}{}",
        plural(n, "устройство", "устройства", "устройств")
    )
}

pub(crate) fn people(n: i64) -> String {
    format!("{n}\u{a0}{}", plural(n, "человек", "человека", "человек"))
}

pub(crate) fn date(ts: i64, tz: i32) -> String {
    format_date(ts, tz)
}

pub(crate) fn datetime(ts: i64, tz: i32) -> String {
    format_datetime(ts, tz)
}

/// `24,3 МБ`, `812 КБ`.
pub(crate) fn file_size(bytes: i64) -> String {
    let b = bytes.max(0);
    let (value_x10, unit) = if b >= 1024 * 1024 * 1024 {
        (b * 10 / (1024 * 1024 * 1024), "ГБ")
    } else if b >= 1024 * 1024 {
        (b * 10 / (1024 * 1024), "МБ")
    } else if b >= 1024 {
        (b * 10 / 1024, "КБ")
    } else {
        return format!("{b}\u{a0}Б");
    };
    let whole = value_x10 / 10;
    let frac = value_x10 % 10;
    if frac == 0 || whole >= 100 {
        format!("{whole}\u{a0}{unit}")
    } else {
        format!("{whole},{frac}\u{a0}{unit}")
    }
}

/// Price per month, rounded to whole rubles.
pub(crate) fn per_month(price: Money, months: u32) -> Money {
    if months == 0 {
        return price;
    }
    let m = months as i64;
    let rub = (price.minor() / m + 50) / 100;
    Money::rubles(rub)
}

/// Discount of a longer term against paying monthly, whole percent.
pub(crate) fn saving_percent(monthly: Option<Money>, price: Money, months: u32) -> Option<i64> {
    let monthly = monthly?;
    if months <= 1 || !monthly.is_positive() {
        return None;
    }
    let full = monthly.minor() * months as i64;
    let pct = (full - price.minor()) * 100 / full;
    (pct >= 1).then_some(pct)
}

/// One term of a plan.
#[derive(Debug, Clone)]
pub(crate) struct PriceVm {
    pub months: u32,
    pub label: String,
    pub price: String,
    /// `−8 %`
    pub saving: String,
}

/// A plan card.
#[derive(Debug, Clone)]
pub(crate) struct PlanVm {
    pub id: String,
    pub name: String,
    pub devices_label: String,
    /// `от 150 ₽/мес`
    pub from_price: String,
    pub prices: Vec<PriceVm>,
    /// Highlighted card (the plan with the most devices).
    pub featured: bool,
}

pub(crate) fn plan_cards(plans: &[PlanView]) -> Vec<PlanVm> {
    let max_devices = plans.iter().map(|p| p.devices).max().unwrap_or(0);
    let several = plans.len() > 1;
    plans
        .iter()
        .map(|p| {
            let monthly = p.monthly();
            let prices: Vec<PriceVm> = p
                .prices
                .iter()
                .map(|&(m, price)| PriceVm {
                    months: m,
                    label: months(m),
                    price: price.to_string(),
                    saving: saving_percent(monthly, price, m)
                        .map(|s| format!("−{s}\u{a0}%"))
                        .unwrap_or_default(),
                })
                .collect();
            let cheapest = p
                .prices
                .iter()
                .map(|&(m, price)| per_month(price, m))
                .min()
                .unwrap_or(Money::ZERO);
            PlanVm {
                id: p.id.clone(),
                name: p.name.clone(),
                devices_label: devices(p.devices),
                from_price: format!("от {cheapest}/мес"),
                prices,
                featured: several && p.devices == max_devices,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn russian_plurals() {
        assert_eq!(days(1), "1\u{a0}день");
        assert_eq!(days(3), "3\u{a0}дня");
        assert_eq!(days(5), "5\u{a0}дней");
        assert_eq!(days(11), "11\u{a0}дней");
        assert_eq!(days(21), "21\u{a0}день");
        assert_eq!(days(112), "112\u{a0}дней");
        assert_eq!(months(1), "1\u{a0}месяц");
        assert_eq!(months(3), "3\u{a0}месяца");
        assert_eq!(months(12), "12\u{a0}месяцев");
        assert_eq!(devices(3), "3\u{a0}устройства");
        assert_eq!(devices(5), "5\u{a0}устройств");
        assert_eq!(people(2), "2\u{a0}человека");
    }

    #[test]
    fn sizes_and_prices() {
        assert_eq!(file_size(512), "512\u{a0}Б");
        assert_eq!(file_size(25_480_000), "24,2\u{a0}МБ");
        assert_eq!(file_size(2 * 1024 * 1024), "2\u{a0}МБ");
        assert_eq!(per_month(Money::rubles(549), 3), Money::rubles(183));
        assert_eq!(per_month(Money::rubles(999), 6), Money::rubles(167));
        assert_eq!(
            saving_percent(Some(Money::rubles(199)), Money::rubles(1799), 12),
            Some(24)
        );
        assert_eq!(
            saving_percent(Some(Money::rubles(199)), Money::rubles(199), 1),
            None
        );
    }
}
