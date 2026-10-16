//! Personal cabinet `/cabinet/*` (design §9): the same functions as the
//! bot — balance and top-up, subscription, devices, referrals, history.
//! Every page needs a session ([`Lk`]); every form carries the session's
//! CSRF token ([`crate::ctx::LkForm`]).

mod devices;
mod plans;
mod topup;

use askama::Template;
use axum::extract::{Query, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use nyqorix_portal_core::domain::referrals::{bot_referral_link, site_referral_link};
use nyqorix_portal_core::domain::{
    AccountOverview, PaymentFilter, PaymentStatus, PurchaseKind, SubscriptionView,
};
use nyqorix_portal_core::{AppState, Money};
use serde::Deserialize;

use crate::ctx::{Ctx, Lk};
use crate::render::{page, portal_error_page};
use crate::views;

pub(crate) use devices::DeviceVm;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/cabinet", get(overview))
        .route("/cabinet/topup", get(topup::show).post(topup::submit))
        .route("/cabinet/plans", get(plans::show))
        .route("/cabinet/plans/buy", post(plans::buy))
        .route("/cabinet/plans/upgrade", post(plans::upgrade))
        .route("/cabinet/plans/trial", post(plans::trial))
        .route("/cabinet/plans/autorenew", post(plans::autorenew))
        .route("/cabinet/devices", get(devices::show))
        .route("/cabinet/devices/add", post(devices::add))
        .route("/cabinet/devices/{id}/reissue", post(devices::reissue))
        .route("/cabinet/devices/{id}/rename", post(devices::rename))
        .route("/cabinet/devices/{id}/delete", post(devices::delete))
        .route("/cabinet/referral", get(referral))
        .route("/cabinet/payments", get(payments))
}

/// Subscription summary card.
#[derive(Debug, Clone)]
pub(crate) struct SubVm {
    pub plan_name: String,
    pub until: String,
    pub days_left: String,
    pub active: bool,
    pub is_trial: bool,
    pub auto_renew: bool,
    pub suspended: bool,
    pub devices_limit: u32,
    /// 0..=30 — days left on a 30-day scale (progress bar).
    pub meter: i64,
}

impl SubVm {
    pub(crate) fn new(s: &SubscriptionView, tz: i32) -> Self {
        Self {
            plan_name: s.plan_name.clone(),
            until: views::date(s.expires_at, tz),
            days_left: views::days(s.days_left),
            active: s.active,
            is_trial: s.is_trial,
            auto_renew: s.auto_renew,
            suspended: s.devices_suspended,
            devices_limit: s.devices_limit,
            meter: s.days_left.clamp(0, 30),
        }
    }

    /// Few days left: the card turns amber.
    pub(crate) fn ending(&self) -> bool {
        self.active && self.meter <= 3
    }
}

#[derive(Template)]
#[template(path = "lk/overview.html")]
struct OverviewTpl<'a> {
    ctx: &'a Ctx,
    balance: String,
    balance_negative: bool,
    sub: Option<SubVm>,
    devices: Vec<DeviceVm>,
    devices_count: usize,
    trial_available: bool,
    trial_days: String,
    renew_price: String,
}

/// `GET /cabinet`
async fn overview(State(app): State<AppState>, Lk(ctx): Lk) -> Response {
    let ov: AccountOverview = match app.portal.account_overview(ctx.user().id).await {
        Ok(o) => o,
        Err(e) => return portal_error_page(&ctx, &e),
    };
    let tz = ctx.tz();
    let renew_price = match &ov.subscription {
        Some(s) => app
            .portal
            .plan(&s.plan)
            .await
            .ok()
            .and_then(|p| p.monthly())
            .map(|m| m.to_string())
            .unwrap_or_default(),
        None => String::new(),
    };
    let tpl = OverviewTpl {
        ctx: &ctx,
        balance: ov.balance.to_string(),
        balance_negative: ov.balance.is_negative(),
        sub: ov.subscription.as_ref().map(|s| SubVm::new(s, tz)),
        devices_count: ov.devices.len(),
        devices: ov.devices.iter().map(|d| DeviceVm::new(d, tz)).collect(),
        trial_available: ov.trial_available,
        trial_days: views::days(ctx.settings.trial_days as i64),
        renew_price,
    };
    page(&ctx, &tpl)
}

#[derive(Template)]
#[template(path = "lk/referral.html")]
struct ReferralTpl<'a> {
    ctx: &'a Ctx,
    site_link: String,
    bot_link: String,
    invited: String,
    paid: i64,
    earned: String,
    percent: u32,
    welcome_bonus: String,
}

/// `GET /cabinet/referral`
async fn referral(State(app): State<AppState>, Lk(ctx): Lk) -> Response {
    let st = match app.portal.referral_stats(ctx.user().id).await {
        Ok(s) => s,
        Err(e) => return portal_error_page(&ctx, &e),
    };
    let tpl = ReferralTpl {
        site_link: site_referral_link(app.public_url(), &st.link_code),
        bot_link: if app.bot_username.is_empty() {
            String::new()
        } else {
            bot_referral_link(&app.bot_username, &st.link_code)
        },
        invited: views::people(st.invited),
        paid: st.paid,
        earned: st.earned.to_string(),
        percent: ctx.settings.referral_percent,
        welcome_bonus: ctx.settings.welcome_bonus().to_string(),
        ctx: &ctx,
    };
    page(&ctx, &tpl)
}

/// A row of the top-up history.
pub(crate) struct PaymentVm {
    pub date: String,
    pub provider: &'static str,
    pub amount: String,
    pub provider_amount: String,
    pub status: &'static str,
    /// CSS badge modifier.
    pub status_class: &'static str,
    /// Pending CryptoBot invoice: the payment link.
    pub pay_url: String,
}

/// A row of the purchase history.
pub(crate) struct PurchaseVm {
    pub date: String,
    pub kind: &'static str,
    pub plan: String,
    pub term: String,
    pub price: String,
    pub until: String,
}

#[derive(Template)]
#[template(path = "lk/payments.html")]
struct PaymentsTpl<'a> {
    ctx: &'a Ctx,
    payments: Vec<PaymentVm>,
    purchases: Vec<PurchaseVm>,
    page: u32,
    pages: u32,
}

#[derive(Deserialize)]
struct PageQuery {
    page: Option<u32>,
}

/// `GET /cabinet/payments[?page=N]`
async fn payments(
    State(app): State<AppState>,
    Lk(ctx): Lk,
    Query(q): Query<PageQuery>,
) -> Response {
    let uid = ctx.user().id;
    let tz = ctx.tz();
    let pg = match app
        .portal
        .list_payments(&PaymentFilter {
            user_id: Some(uid),
            page: q.page.unwrap_or(1).clamp(1, 10_000),
            per_page: 20,
            ..Default::default()
        })
        .await
    {
        Ok(p) => p,
        Err(e) => return portal_error_page(&ctx, &e),
    };
    let purchases = match app.portal.list_purchases(uid, 50).await {
        Ok(p) => p,
        Err(e) => return portal_error_page(&ctx, &e),
    };
    let plans = app.portal.list_plans().await.unwrap_or_default();
    let plan_name = |id: &str| {
        plans
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| id.to_string())
    };
    let tpl = PaymentsTpl {
        ctx: &ctx,
        pages: pg.pages(),
        page: pg.page,
        payments: pg
            .items
            .iter()
            .map(|p| PaymentVm {
                date: views::datetime(p.created_at, tz),
                provider: p.provider.label(),
                amount: p.amount.to_string(),
                provider_amount: p.provider_amount.clone(),
                status: p.status.label(),
                status_class: match p.status {
                    PaymentStatus::Paid => "ok",
                    PaymentStatus::Pending => "warn",
                    PaymentStatus::Refunded => "info",
                    PaymentStatus::Failed | PaymentStatus::Expired => "muted",
                },
                pay_url: match (&p.pay_url, p.status) {
                    (Some(u), PaymentStatus::Pending) if u.starts_with("https://") => u.clone(),
                    _ => String::new(),
                },
            })
            .collect(),
        purchases: purchases
            .iter()
            .map(|p| PurchaseVm {
                date: views::datetime(p.created_at, tz),
                kind: p.kind.label(),
                plan: plan_name(&p.plan_id),
                term: match p.kind {
                    PurchaseKind::Trial => views::days(((p.ends_at - p.starts_at) / 86_400).max(1)),
                    PurchaseKind::Upgrade | PurchaseKind::AdminGrant => "—".into(),
                    _ => views::months(p.months),
                },
                price: if p.price == Money::ZERO {
                    "бесплатно".into()
                } else {
                    p.price.to_string()
                },
                until: views::date(p.ends_at, tz),
            })
            .collect(),
    };
    page(&ctx, &tpl)
}
