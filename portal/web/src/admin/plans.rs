//! `/admin/plans`: plans and prices. Plans are never deleted (subscriptions
//! and purchases refer to them) — they are withdrawn from sale. The price
//! of one month is required: upgrades and auto-renewal are based on it.

use askama::Template;
use axum::extract::State;
use axum::response::Response;
use nyqorix_portal_core::domain::PlanEdit;
use nyqorix_portal_core::{AppState, Money};

use super::{Admin, AdminCtx, AdminForm};
use crate::ctx::{Ctx, FlashKind};
use crate::render::{page, portal_error_page, redirect_error, redirect_flash};
use crate::views;

/// Terms offered as separate fields (others appear as extra rows).
const STANDARD_TERMS: [u32; 4] = [1, 3, 6, 12];

struct PriceField {
    months: String,
    label: String,
    price: String,
    /// Months can be edited (extra rows).
    custom: bool,
    per_month: String,
}

struct PlanCard {
    id: String,
    name: String,
    devices: u32,
    sort: i64,
    active: bool,
    prices: Vec<PriceField>,
    summary: String,
}

#[derive(Template)]
#[template(path = "admin/plans.html")]
struct PlansTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    plans: Vec<PlanCard>,
    new_plan: PlanCard,
    next_sort: i64,
}

fn price_input(m: Money) -> String {
    m.to_decimal_string()
        .trim_end_matches(".00")
        .replace('.', ",")
}

fn fields(prices: &[(u32, Money)]) -> Vec<PriceField> {
    let mut out: Vec<PriceField> = STANDARD_TERMS
        .iter()
        .map(|&m| {
            let price = prices.iter().find(|(pm, _)| *pm == m).map(|(_, p)| *p);
            PriceField {
                months: m.to_string(),
                label: views::months(m),
                price: price.map(price_input).unwrap_or_default(),
                custom: false,
                per_month: price
                    .filter(|_| m > 1)
                    .map(|p| format!("{}/мес", views::per_month(p, m)))
                    .unwrap_or_default(),
            }
        })
        .collect();
    for &(m, p) in prices.iter().filter(|(m, _)| !STANDARD_TERMS.contains(m)) {
        out.push(PriceField {
            months: m.to_string(),
            label: views::months(m),
            price: price_input(p),
            custom: true,
            per_month: format!("{}/мес", views::per_month(p, m)),
        });
    }
    out.push(PriceField {
        months: String::new(),
        label: "Другой срок".into(),
        price: String::new(),
        custom: true,
        per_month: String::new(),
    });
    out
}

/// `GET /admin/plans`
pub(super) async fn show(State(app): State<AppState>, Admin(a): Admin) -> Response {
    let ctx = &a.ctx;
    let plans = match app.portal.list_plans().await {
        Ok(p) => p,
        Err(e) => return portal_error_page(ctx, &e),
    };
    let next_sort = plans.iter().map(|p| p.sort).max().unwrap_or(0) + 10;
    let tpl = PlansTpl {
        ctx,
        a: &a,
        plans: plans
            .iter()
            .map(|p| PlanCard {
                id: p.id.clone(),
                name: p.name.clone(),
                devices: p.devices,
                sort: p.sort,
                active: p.active,
                prices: fields(&p.prices),
                summary: format!(
                    "{} · {}",
                    views::devices(p.devices),
                    p.monthly()
                        .map(|m| format!("{m} в месяц"))
                        .unwrap_or_else(|| "нет цены за месяц".into())
                ),
            })
            .collect(),
        new_plan: PlanCard {
            id: String::new(),
            name: String::new(),
            devices: 3,
            sort: next_sort,
            active: false,
            prices: fields(&[]),
            summary: String::new(),
        },
        next_sort,
    };
    page(ctx, &tpl)
}

/// The submitted plan: `id`, `name`, `devices`, `sort`, `active` and pairs
/// of `months` / `price` (in form order; an empty price drops the term).
pub(crate) fn parse_plan(form: &[(String, String)]) -> Result<PlanEdit, String> {
    let get = |k: &str| {
        form.iter()
            .find(|(fk, _)| fk == k)
            .map(|(_, v)| v.trim())
            .unwrap_or("")
    };
    let devices: u32 = get("devices")
        .parse()
        .map_err(|_| "Устройств: целое число от 1 до 50".to_string())?;
    let sort: i64 = if get("sort").is_empty() {
        0
    } else {
        get("sort")
            .parse()
            .map_err(|_| "Порядок: целое число".to_string())?
    };
    let months: Vec<&str> = form
        .iter()
        .filter(|(k, _)| k == "months")
        .map(|(_, v)| v.trim())
        .collect();
    let prices: Vec<&str> = form
        .iter()
        .filter(|(k, _)| k == "price")
        .map(|(_, v)| v.trim())
        .collect();
    if months.len() != prices.len() {
        return Err("Форма цен повреждена: обновите страницу".into());
    }
    let mut out = Vec::new();
    for (m, p) in months.iter().zip(prices.iter()) {
        if p.is_empty() {
            continue;
        }
        let m: u32 = m
            .parse()
            .map_err(|_| format!("Срок для цены {p}: число месяцев от 1 до 36"))?;
        let price = Money::parse_user(p)
            .map_err(|_| format!("Цена за {}: например 199 или 199,90", views::months(m)))?;
        out.push((m, price));
    }
    out.sort_by_key(|(m, _)| *m);
    Ok(PlanEdit {
        id: get("id").to_lowercase(),
        name: get("name").to_string(),
        devices,
        active: get("active") == "1",
        sort,
        prices: out,
    })
}

/// `POST /admin/plans` — create or save one plan.
pub(super) async fn save(
    State(app): State<AppState>,
    AdminForm(a, form): AdminForm<Vec<(String, String)>>,
) -> Response {
    let ctx = &a.ctx;
    let back = "/admin/plans";
    let edit = match parse_plan(&form) {
        Ok(e) => e,
        Err(msg) => return redirect_flash(ctx, back, FlashKind::Err, &msg),
    };
    let name = edit.name.clone();
    let active = edit.active;
    match app.portal.admin_update_plan(a.user(), edit).await {
        Ok(()) => redirect_flash(
            ctx,
            back,
            FlashKind::Ok,
            &format!(
                "Тариф «{name}» сохранён{}.",
                if active {
                    ""
                } else {
                    " (не продаётся)"
                }
            ),
        ),
        Err(e) => redirect_error(ctx, back, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn plan_forms() {
        let e = parse_plan(&f(&[
            ("csrf", "x"),
            ("id", "Premium"),
            ("name", "Премиум"),
            ("devices", "5"),
            ("sort", "20"),
            ("active", "1"),
            ("months", "12"),
            ("price", "2 699"),
            ("months", "1"),
            ("price", "299,50"),
            ("months", "3"),
            ("price", ""),
            ("months", ""),
            ("price", ""),
        ]))
        .unwrap();
        assert_eq!(e.id, "premium");
        assert_eq!(e.devices, 5);
        assert!(e.active);
        assert_eq!(
            e.prices,
            vec![(1, Money::from_minor(29_950)), (12, Money::rubles(2699))]
        );
        assert!(parse_plan(&f(&[("devices", "x")])).is_err());
        assert!(parse_plan(&f(&[("devices", "3"), ("months", "1")])).is_err());
        assert!(parse_plan(&f(&[("devices", "3"), ("months", "x"), ("price", "1")])).is_err());
        assert!(parse_plan(&f(&[("devices", "3"), ("months", "1"), ("price", "-5")])).is_err());
        assert_eq!(price_input(Money::rubles(199)), "199");
        assert_eq!(price_input(Money::from_minor(19_950)), "199,50");
    }
}
