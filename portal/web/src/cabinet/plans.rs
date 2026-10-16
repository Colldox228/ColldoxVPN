//! `/cabinet/plans`: plans, purchase / renewal / upgrade with a server-side
//! quote shown before the confirmation button, the free trial and
//! auto-renewal.
//!
//! A purchase is two steps: `GET /cabinet/plans?plan=<id>&months=<n>` (or
//! `?upgrade=<id>`) shows the quote — its kind (new / renewal / upgrade),
//! the exact price and the balance after; the confirmation form posts the
//! quoted price back, and the purchase is refused (and re-quoted) if the
//! price went up meanwhile. `buy` of a plan with more devices during an
//! active subscription (trial included) is an upgrade for the remaining
//! term: the months are ignored, and the quote says so.

use askama::Template;
use axum::extract::{Query, State};
use axum::response::Response;
use nyqorix_portal_core::domain::{PlanView, PurchaseKind, PurchaseOutcome, Quote, QuoteKind};
use nyqorix_portal_core::util::percent_encode;
use nyqorix_portal_core::{AppState, Money, PortalError};
use serde::Deserialize;

use super::SubVm;
use crate::ctx::{Ctx, FlashKind, Lk, LkForm};
use crate::render::{page, portal_error_page, redirect_error, redirect_flash};
use crate::views::{self, PlanVm};

/// How a plan relates to the user's subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Relation {
    /// No active subscription: any plan starts now.
    New,
    /// The active plan: renew.
    Current,
    /// More devices than the active plan: upgrade for the remaining term.
    Upgrade,
    /// Fewer (or as many) devices: after the current term ends.
    Lower,
}

pub(crate) struct CardVm {
    pub plan: PlanVm,
    pub relation: Relation,
}

impl CardVm {
    pub(crate) fn is_current(&self) -> bool {
        self.relation == Relation::Current
    }
    pub(crate) fn is_upgrade(&self) -> bool {
        self.relation == Relation::Upgrade
    }
    pub(crate) fn is_lower(&self) -> bool {
        self.relation == Relation::Lower
    }
}

/// The quote shown before the confirmation button.
pub(crate) struct ConfirmVm {
    pub kind: &'static str,
    pub title: &'static str,
    pub lead: String,
    pub plan: String,
    pub plan_name: String,
    pub months: u32,
    pub term: String,
    pub until: String,
    pub price: String,
    pub price_minor: i64,
    pub balance: String,
    pub balance_after: String,
    pub affordable: bool,
    pub missing: String,
    /// Suggested top-up (the missing amount, at least the minimum).
    pub topup_minor: i64,
    pub action: &'static str,
    pub button: String,
}

pub(crate) fn quote_title(kind: QuoteKind) -> &'static str {
    match kind {
        QuoteKind::New => "Новая подписка",
        QuoteKind::Renew => "Продление",
        QuoteKind::Upgrade => "Повышение тарифа",
    }
}

fn confirm_vm(q: &Quote, requested_months: u32, ctx: &Ctx) -> ConfirmVm {
    let tz = ctx.tz();
    let until = views::date(q.expires_at, tz);
    let (kind, lead, term) = match q.kind {
        QuoteKind::New => (
            "new",
            format!("Подписка начнётся сразу после оплаты и будет действовать до {until}."),
            views::months(q.months),
        ),
        QuoteKind::Renew => (
            "renew",
            format!(
                "Срок текущей подписки продлится на {}: до {until}.",
                views::months(q.months)
            ),
            views::months(q.months),
        ),
        QuoteKind::Upgrade => {
            let mut lead = format!(
                "Тариф сменится на «{}» сразу, срок подписки не меняется — до {until}. Вы доплачиваете разницу только за оставшиеся дни.",
                q.plan_name
            );
            if requested_months > 0 {
                lead.push_str(
                    " Выбранный срок не учитывается: продлить подписку можно после повышения.",
                );
            }
            ("upgrade", lead, "до конца текущего срока".to_string())
        }
    };
    let missing = q.missing();
    let min = ctx.settings.topup_min();
    let topup = if missing > min {
        missing.round_up_to_major()
    } else {
        min
    };
    ConfirmVm {
        kind,
        title: quote_title(q.kind),
        lead,
        plan: q.plan.clone(),
        plan_name: q.plan_name.clone(),
        months: q.months,
        term,
        until,
        price: q.price.to_string(),
        price_minor: q.price.minor(),
        balance: q.balance.to_string(),
        balance_after: q.balance_after.to_string(),
        affordable: q.affordable(),
        missing: missing.to_string(),
        topup_minor: topup.minor(),
        action: if q.kind == QuoteKind::Upgrade {
            "/cabinet/plans/upgrade"
        } else {
            "/cabinet/plans/buy"
        },
        button: if q.price.is_zero() {
            "Подтвердить".to_string()
        } else {
            format!("Оплатить {} с баланса", q.price)
        },
    }
}

#[derive(Template)]
#[template(path = "lk/plans.html")]
struct PlansTpl<'a> {
    ctx: &'a Ctx,
    sub: Option<SubVm>,
    balance: String,
    cards: Vec<CardVm>,
    confirm: Option<ConfirmVm>,
    /// Error of the requested quote (shown instead of the confirmation).
    quote_error: String,
    trial_available: bool,
    trial_days: String,
    renew_price: String,
}

#[derive(Deserialize)]
pub(crate) struct PlansQuery {
    plan: Option<String>,
    months: Option<u32>,
    upgrade: Option<String>,
}

fn relation(plan: &PlanView, current: Option<&PlanView>) -> Relation {
    match current {
        None => Relation::New,
        Some(c) if c.id == plan.id => Relation::Current,
        Some(c) if plan.devices > c.devices => Relation::Upgrade,
        Some(_) => Relation::Lower,
    }
}

/// `GET /cabinet/plans[?plan=&months=|?upgrade=]`
pub(crate) async fn show(
    State(app): State<AppState>,
    Lk(ctx): Lk,
    Query(q): Query<PlansQuery>,
) -> Response {
    let uid = ctx.user().id;
    let portal = &app.portal;
    let ov = match portal.account_overview(uid).await {
        Ok(o) => o,
        Err(e) => return portal_error_page(&ctx, &e),
    };
    let all = match portal.list_plans().await {
        Ok(p) => p,
        Err(e) => return portal_error_page(&ctx, &e),
    };
    let active_sub = ov.subscription.as_ref().filter(|s| s.active);
    let current = active_sub.and_then(|s| all.iter().find(|p| p.id == s.plan));
    let shown: Vec<PlanView> = all
        .iter()
        .filter(|p| p.active || current.is_some_and(|c| c.id == p.id))
        .cloned()
        .collect();
    let vms = views::plan_cards(&shown);
    let cards = shown
        .iter()
        .zip(vms)
        .map(|(p, vm)| CardVm {
            plan: vm,
            relation: relation(p, current),
        })
        .collect();

    let mut quote_error = String::new();
    let quote = if let Some(to) = q.upgrade.as_deref() {
        Some(portal.quote_upgrade(uid, to).await.map(|qt| (qt, 0)))
    } else if let (Some(plan), Some(m)) = (q.plan.as_deref(), q.months) {
        Some(portal.quote_buy(uid, plan, m).await.map(|qt| (qt, m)))
    } else {
        None
    };
    let confirm = match quote {
        Some(Ok((qt, m))) => Some(confirm_vm(
            &qt,
            if qt.kind == QuoteKind::Upgrade { m } else { 0 },
            &ctx,
        )),
        Some(Err(e)) => {
            quote_error = e.user_message();
            None
        }
        None => None,
    };
    let renew_price = current
        .and_then(|p| p.monthly())
        .map(|m| m.to_string())
        .unwrap_or_default();
    let tpl = PlansTpl {
        sub: ov.subscription.as_ref().map(|s| SubVm::new(s, ctx.tz())),
        balance: ov.balance.to_string(),
        cards,
        confirm,
        quote_error,
        trial_available: ov.trial_available,
        trial_days: views::days(ctx.settings.trial_days as i64),
        renew_price,
        ctx: &ctx,
    };
    page(&ctx, &tpl)
}

/// Flash text after a successful purchase.
pub(crate) fn purchase_message(o: &PurchaseOutcome, tz: i32) -> String {
    let until = views::date(o.expires_at, tz);
    let mut s = match o.kind {
        PurchaseKind::Renew | PurchaseKind::AutoRenew => {
            format!("Подписка «{}» продлена до {until}.", o.plan_name)
        }
        PurchaseKind::Upgrade => format!(
            "Тариф повышен до «{}». Подписка действует до {until}.",
            o.plan_name
        ),
        PurchaseKind::Trial => format!(
            "Пробный период активирован до {until}. Добавьте устройство, чтобы подключиться."
        ),
        _ => format!("Подписка «{}» оформлена до {until}.", o.plan_name),
    };
    if o.price.is_positive() {
        s.push_str(&format!(" Списано {}, на балансе {}.", o.price, o.balance));
    }
    if o.devices_resumed {
        s.push_str(" Доступ на ваших устройствах восстановится в течение нескольких секунд.");
    }
    s
}

fn quote_url(plan: &str, months: u32) -> String {
    format!(
        "/cabinet/plans?plan={}&months={months}",
        percent_encode(plan)
    )
}

const PRICE_CHANGED: &str = "Стоимость изменилась — проверьте сумму и подтвердите ещё раз.";

#[derive(Deserialize)]
pub(crate) struct BuyForm {
    plan: String,
    months: u32,
    /// The price the user saw (minor units).
    price: i64,
}

/// `POST /cabinet/plans/buy` (plan, months, price)
pub(crate) async fn buy(State(app): State<AppState>, LkForm(ctx, f): LkForm<BuyForm>) -> Response {
    let uid = ctx.user().id;
    let back = quote_url(&f.plan, f.months);
    match app.portal.quote_buy(uid, &f.plan, f.months).await {
        Ok(q) if q.price > Money::from_minor(f.price) => {
            return redirect_flash(&ctx, &back, FlashKind::Info, PRICE_CHANGED)
        }
        Ok(_) => {}
        Err(e) => return redirect_error(&ctx, "/cabinet/plans", &e),
    }
    match app.portal.buy(uid, &f.plan, f.months).await {
        Ok(o) => redirect_flash(
            &ctx,
            "/cabinet",
            FlashKind::Ok,
            &purchase_message(&o, ctx.tz()),
        ),
        Err(e) => redirect_error(&ctx, &back, &e),
    }
}

#[derive(Deserialize)]
pub(crate) struct UpgradeForm {
    plan: String,
    price: i64,
}

/// `POST /cabinet/plans/upgrade` (plan, price)
pub(crate) async fn upgrade(
    State(app): State<AppState>,
    LkForm(ctx, f): LkForm<UpgradeForm>,
) -> Response {
    let uid = ctx.user().id;
    let back = format!("/cabinet/plans?upgrade={}", percent_encode(&f.plan));
    match app.portal.quote_upgrade(uid, &f.plan).await {
        Ok(q) if q.price > Money::from_minor(f.price) => {
            return redirect_flash(&ctx, &back, FlashKind::Info, PRICE_CHANGED)
        }
        Ok(_) => {}
        Err(e) => return redirect_error(&ctx, "/cabinet/plans", &e),
    }
    match app.portal.upgrade(uid, &f.plan).await {
        Ok(o) => redirect_flash(
            &ctx,
            "/cabinet",
            FlashKind::Ok,
            &purchase_message(&o, ctx.tz()),
        ),
        Err(e) => redirect_error(&ctx, &back, &e),
    }
}

#[derive(Deserialize)]
pub(crate) struct Empty {}

/// `POST /cabinet/plans/trial`
pub(crate) async fn trial(State(app): State<AppState>, LkForm(ctx, _): LkForm<Empty>) -> Response {
    match app.portal.start_trial(ctx.user().id).await {
        Ok(o) => redirect_flash(
            &ctx,
            "/cabinet/devices",
            FlashKind::Ok,
            &purchase_message(&o, ctx.tz()),
        ),
        Err(e) => redirect_error(&ctx, "/cabinet/plans", &e),
    }
}

#[derive(Deserialize)]
pub(crate) struct AutoRenewForm {
    on: String,
}

/// `POST /cabinet/plans/autorenew` (on = 1 | 0)
pub(crate) async fn autorenew(
    State(app): State<AppState>,
    LkForm(ctx, f): LkForm<AutoRenewForm>,
) -> Response {
    let on = match f.on.as_str() {
        "1" => true,
        "0" => false,
        _ => {
            return redirect_error(
                &ctx,
                "/cabinet/plans",
                &PortalError::InvalidInput("Некорректное значение".into()),
            )
        }
    };
    match app.portal.set_auto_renew(ctx.user().id, on).await {
        Ok(()) => redirect_flash(
            &ctx,
            "/cabinet/plans",
            FlashKind::Ok,
            if on {
                "Автопродление включено: в день окончания подписка продлится на месяц, если на балансе хватит средств."
            } else {
                "Автопродление выключено."
            },
        ),
        Err(e) => redirect_error(&ctx, "/cabinet/plans", &e),
    }
}
