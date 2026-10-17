//! `/admin/payments`: every top-up with filters by status and provider,
//! and the refund of Telegram Stars payments (with a confirmation step).

use std::collections::HashMap;

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use nyqorix_portal_core::domain::{Payment, PaymentFilter, PaymentStatus, Provider};
use nyqorix_portal_core::AppState;
use serde::Deserialize;

use super::{
    confirm_page, confirmed, page_no, short, user_refs, Admin, AdminCtx, AdminForm, Confirm,
    UserRef,
};
use crate::ctx::{Ctx, FlashKind};
use crate::render::{page, portal_error_page, redirect_error, redirect_flash};
use crate::views;

/// A payment row (dashboard, payments list, user card).
pub(crate) struct PaymentRow {
    pub id: String,
    pub id_short: String,
    pub date: String,
    pub ago: String,
    pub user: UserRef,
    pub provider: &'static str,
    pub amount: String,
    pub provider_amount: String,
    pub status: &'static str,
    pub status_class: &'static str,
    pub reference: String,
    pub paid: String,
    pub refundable: bool,
}

pub(crate) fn status_class(s: PaymentStatus) -> &'static str {
    match s {
        PaymentStatus::Paid => "ok",
        PaymentStatus::Pending => "warn",
        PaymentStatus::Refunded => "info",
        PaymentStatus::Failed => "danger",
        PaymentStatus::Expired => "muted",
    }
}

impl PaymentRow {
    pub(crate) fn new(p: &Payment, users: &HashMap<i64, UserRef>, tz: i32, now: i64) -> Self {
        Self {
            id: p.id.clone(),
            id_short: short(&p.id),
            date: views::datetime(p.created_at, tz),
            ago: views::ago(now, p.created_at),
            user: users
                .get(&p.user_id)
                .cloned()
                .unwrap_or_else(|| UserRef::unknown(p.user_id)),
            provider: p.provider.label(),
            amount: p.amount.to_string(),
            provider_amount: p.provider_amount.clone(),
            status: p.status.label(),
            status_class: status_class(p.status),
            reference: p.provider_ref.as_deref().map(short).unwrap_or_default(),
            paid: p
                .paid_at
                .map(|t| views::datetime(t, tz))
                .unwrap_or_default(),
            refundable: p.status == PaymentStatus::Paid && p.provider == Provider::Stars,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ListQuery {
    #[serde(default)]
    status: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    user: String,
    page: Option<u32>,
}

/// A filter option.
pub(crate) struct Opt {
    pub value: &'static str,
    pub label: &'static str,
    pub selected: bool,
}

#[derive(Template)]
#[template(path = "admin/payments.html")]
struct PaymentsTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    rows: Vec<PaymentRow>,
    statuses: Vec<Opt>,
    providers: Vec<Opt>,
    user_filter: Option<UserRef>,
    user_param: String,
    total: i64,
    page: u32,
    pages: u32,
    /// Query string of the filters (pager links).
    filter_qs: String,
}

/// `GET /admin/payments?status=&provider=&user=&page=`
pub(super) async fn list(
    State(app): State<AppState>,
    Admin(a): Admin,
    Query(q): Query<ListQuery>,
) -> Response {
    let ctx = &a.ctx;
    let status = PaymentStatus::parse(&q.status);
    let provider = Provider::parse(&q.provider);
    let user_id = q.user.trim().parse::<i64>().ok().filter(|v| *v > 0);
    let pg = match app
        .portal
        .list_payments(&PaymentFilter {
            user_id,
            status,
            provider,
            page: page_no(q.page),
            per_page: 50,
        })
        .await
    {
        Ok(p) => p,
        Err(e) => return portal_error_page(ctx, &e),
    };
    let ids: Vec<i64> = pg.items.iter().map(|p| p.user_id).chain(user_id).collect();
    let refs = user_refs(&app, ids).await;
    let mut filter_qs = Vec::new();
    if let Some(s) = status {
        filter_qs.push(("status", s.as_str().to_string()));
    }
    if let Some(p) = provider {
        filter_qs.push(("provider", p.as_str().to_string()));
    }
    if let Some(u) = user_id {
        filter_qs.push(("user", u.to_string()));
    }
    let tpl = PaymentsTpl {
        ctx,
        a: &a,
        rows: pg
            .items
            .iter()
            .map(|p| PaymentRow::new(p, &refs, ctx.tz(), ctx.now))
            .collect(),
        statuses: [
            PaymentStatus::Paid,
            PaymentStatus::Pending,
            PaymentStatus::Refunded,
            PaymentStatus::Expired,
            PaymentStatus::Failed,
        ]
        .into_iter()
        .map(|s| Opt {
            value: s.as_str(),
            label: s.label(),
            selected: status == Some(s),
        })
        .collect(),
        providers: [Provider::Stars, Provider::Cryptobot, Provider::Manual]
            .into_iter()
            .map(|p| Opt {
                value: p.as_str(),
                label: p.label(),
                selected: provider == Some(p),
            })
            .collect(),
        user_filter: user_id.and_then(|u| refs.get(&u).cloned()),
        user_param: user_id.map(|u| u.to_string()).unwrap_or_default(),
        total: pg.total,
        page: pg.page,
        pages: pg.pages(),
        filter_qs: serde_urlencoded::to_string(&filter_qs).unwrap_or_default(),
    };
    page(ctx, &tpl)
}

#[derive(Deserialize)]
pub(super) struct RefundForm {
    #[serde(default)]
    confirm: String,
}

/// `POST /admin/payments/{id}/refund` (confirmation step first).
pub(super) async fn refund(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, f): AdminForm<RefundForm>,
) -> Response {
    let ctx = &a.ctx;
    let back = "/admin/payments";
    let p = match app.portal.payment(&id).await {
        Ok(p) => p,
        Err(e) => return redirect_error(ctx, back, &e),
    };
    if !confirmed(&f.confirm) {
        let user = match app.portal.user_by_id(p.user_id).await {
            Ok(u) => UserRef::new(&u),
            Err(_) => UserRef::unknown(p.user_id),
        };
        return confirm_page(
            &a,
            Confirm {
                title: format!("Вернуть {}?", p.provider_amount),
                lead: "Звёзды вернутся пользователю в Telegram, а сумма пополнения спишется с баланса. Баланс может уйти в минус — это будет видно в карточке пользователя. Бонусы, уже начисленные за этот платёж, автоматически не отменяются.".into(),
                facts: vec![
                    ("Пользователь".into(), format!("{} {}", user.name, user.handle)),
                    ("Платёж".into(), p.id.clone()),
                    ("Оплачен".into(), p.paid_at.map(|t| views::datetime(t, ctx.tz())).unwrap_or_default()),
                    ("Спишется с баланса".into(), p.amount.to_string()),
                ],
                action: format!("/admin/payments/{}/refund", p.id),
                button: "Вернуть звёзды".into(),
                danger: true,
                back: back.into(),
                ..Default::default()
            },
        );
    }
    match app.portal.admin_refund(a.user(), &p.id).await {
        Ok(p) => redirect_flash(
            ctx,
            &format!("/admin/payments?user={}", p.user_id),
            FlashKind::Ok,
            &format!(
                "Возврат выполнен: {} вернулись пользователю, с баланса списано {}.",
                p.provider_amount, p.amount
            ),
        ),
        Err(e) => redirect_error(ctx, back, &e),
    }
}
