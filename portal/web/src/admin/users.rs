//! Users: search, the user card and every action on a user (balance,
//! subscription, blocking, administrator flag, devices, a message from the
//! administrator). Changes go through the domain facade, which writes the
//! ledger and the audit log (actor `admin:<tg_id>`).

use std::collections::HashMap;

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use nyqorix_portal_core::control::CpDevice;
use nyqorix_portal_core::domain::{LedgerKind, PaymentFilter, PortalError, PurchaseKind, User};
use nyqorix_portal_core::util::{days_from_civil, DAY};
use nyqorix_portal_core::{AppState, Money};
use serde::Deserialize;

use super::payments::PaymentRow;
use super::{
    confirm_page, confirmed, page_no, parse_id, short, user_refs, Admin, AdminCtx, AdminForm,
    Confirm, UserRef,
};
use crate::ctx::{Ctx, FlashKind};
use crate::render::{error_page, page, portal_error_page, redirect_error, redirect_flash};
use crate::views;

// ------------------------------------------------------------------ list --

#[derive(Deserialize)]
pub(super) struct ListQuery {
    #[serde(default)]
    q: String,
    page: Option<u32>,
}

struct UserRow {
    id: i64,
    tg_id: i64,
    initial: String,
    name: String,
    handle: String,
    balance: String,
    balance_negative: bool,
    sub: String,
    sub_class: &'static str,
    created: String,
    seen: String,
    blocked: bool,
    admin: &'static str,
    bot_blocked: bool,
}

#[derive(Template)]
#[template(path = "admin/users.html")]
struct UsersTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    q: String,
    rows: Vec<UserRow>,
    total: i64,
    page: u32,
    pages: u32,
    q_param: String,
}

/// `GET /admin/users?q=&page=`
pub(super) async fn list(
    State(app): State<AppState>,
    Admin(a): Admin,
    Query(q): Query<ListQuery>,
) -> Response {
    let ctx = &a.ctx;
    let p = &app.portal;
    let query: String = q.q.trim().chars().take(100).collect();
    let pg = match p.search_users(&query, page_no(q.page)).await {
        Ok(pg) => pg,
        Err(e) => return portal_error_page(ctx, &e),
    };
    let tz = ctx.tz();
    let mut rows = Vec::with_capacity(pg.items.len());
    for u in &pg.items {
        let sub = p
            .account_overview(u.id)
            .await
            .ok()
            .and_then(|o| o.subscription);
        let (sub, sub_class) = match sub {
            Some(s) if s.active => (
                format!("{} до {}", s.plan_name, views::date(s.expires_at, tz)),
                if s.is_trial { "info" } else { "ok" },
            ),
            Some(s) => (
                format!(
                    "{} · закончилась {}",
                    s.plan_name,
                    views::date(s.expires_at, tz)
                ),
                "muted",
            ),
            None => ("нет".into(), ""),
        };
        let name = u.display_name();
        rows.push(UserRow {
            id: u.id,
            tg_id: u.tg_id,
            initial: initial(&name),
            name,
            handle: u
                .username
                .as_ref()
                .map(|n| format!("@{n}"))
                .unwrap_or_default(),
            balance: u.balance.to_string(),
            balance_negative: u.balance.is_negative(),
            sub,
            sub_class,
            created: views::date(u.created_at, tz),
            seen: views::ago(ctx.now, u.last_seen_at),
            blocked: u.blocked,
            admin: if p.is_owner(u) {
                "Владелец"
            } else if u.is_admin {
                "Админ"
            } else {
                ""
            },
            bot_blocked: u.bot_blocked,
        });
    }
    let tpl = UsersTpl {
        ctx,
        a: &a,
        q_param: serde_urlencoded::to_string([("q", query.as_str())]).unwrap_or_default(),
        q: query,
        rows,
        total: pg.total,
        page: pg.page,
        pages: pg.pages(),
    };
    page(ctx, &tpl)
}

// ------------------------------------------------------------------ card --

struct DeviceRow {
    id: String,
    name: String,
    platform: &'static str,
    created: String,
    /// `active` | `suspended` | `revoked` | `missing`
    state: &'static str,
    state_label: String,
    traffic: String,
    seen: String,
}

struct LedgerRow {
    date: String,
    kind: &'static str,
    delta: String,
    positive: bool,
    note: String,
    actor: String,
}

struct PurchaseRowVm {
    date: String,
    kind: &'static str,
    plan: String,
    price: String,
    until: String,
}

/// A plan in the subscription form.
struct PlanOpt {
    id: String,
    name: String,
    selected: bool,
}

#[derive(Template)]
#[template(path = "admin/user.html")]
struct UserTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    u: User,
    initial: String,
    name: String,
    handle: String,
    tg_link: String,
    is_owner: bool,
    balance: String,
    balance_negative: bool,
    sub_title: String,
    sub_line: String,
    sub_class: &'static str,
    sub_until_value: String,
    plans: Vec<PlanOpt>,
    devices: Vec<DeviceRow>,
    devices_error: String,
    devices_limit: String,
    ledger: Vec<LedgerRow>,
    payments: Vec<PaymentRow>,
    purchases: Vec<PurchaseRowVm>,
    invited: i64,
    invited_paid: i64,
    earned: String,
    referrer: Option<UserRef>,
    created: String,
    seen: String,
    can_set_admin: bool,
    message_max: usize,
}

async fn load_user(app: &AppState, a: &AdminCtx, id: &str) -> Result<User, Response> {
    let not_found = || {
        error_page(
            &a.ctx,
            StatusCode::NOT_FOUND,
            "Пользователь не найден",
            "Такого пользователя нет. Проверьте ссылку или найдите его через поиск.",
        )
    };
    let Some(id) = parse_id(id) else {
        return Err(not_found());
    };
    match app.portal.user_by_id(id).await {
        Ok(u) => Ok(u),
        Err(PortalError::NotFound) => Err(not_found()),
        Err(e) => Err(portal_error_page(&a.ctx, &e)),
    }
}

fn actor_label(actor: &str) -> String {
    match actor {
        "system" => "система".into(),
        "user" => "пользователь".into(),
        a => a
            .strip_prefix("admin:")
            .map(|t| format!("админ {t}"))
            .unwrap_or_else(|| a.to_string()),
    }
}

fn cp_device_state(d: &CpDevice) -> (&'static str, String) {
    if d.is_revoked() {
        ("revoked", "Отозвано".into())
    } else if d.suspended {
        let why = match d.suspend_reason.as_deref() {
            Some("subscription expired") => "подписка закончилась",
            Some("account blocked") => "аккаунт заблокирован",
            Some("suspended by administrator") => "администратором",
            Some(_) => "другая причина",
            None => "",
        };
        (
            "suspended",
            if why.is_empty() {
                "Приостановлено".into()
            } else {
                format!("Приостановлено: {why}")
            },
        )
    } else {
        ("active", "Активно".into())
    }
}

/// `YYYY-MM-DD` of a local date.
fn date_value(ts: i64, tz: i32) -> String {
    let d = views::date(ts, tz); // dd.mm.yyyy
    let parts: Vec<&str> = d.split('.').collect();
    match parts.as_slice() {
        [dd, mm, yy] => format!("{yy}-{mm}-{dd}"),
        _ => String::new(),
    }
}

/// End of the local day `YYYY-MM-DD` (23:59 local time).
pub(crate) fn end_of_local_day(date: &str, tz: i32) -> Option<i64> {
    let mut it = date.trim().splitn(3, '-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    if !(2000..=2100).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    // Reject dates like 31.02 (they would roll over).
    let (yy, mm, dd) = nyqorix_portal_core::util::civil_from_days(days);
    if (yy, mm, dd) != (y, m, d) {
        return None;
    }
    Some(days * DAY - tz as i64 * 60 + DAY - 60)
}

/// `GET /admin/users/{id}`
pub(super) async fn card(
    State(app): State<AppState>,
    Admin(a): Admin,
    Path(id): Path<String>,
) -> Response {
    let u = match load_user(&app, &a, &id).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let ctx = &a.ctx;
    let p = &app.portal;
    let tz = ctx.tz();
    let now = ctx.now;
    let ov = match p.account_overview(u.id).await {
        Ok(o) => o,
        Err(e) => return portal_error_page(ctx, &e),
    };
    let plans = p.list_plans().await.unwrap_or_default();

    // Devices: the portal's list joined with the control plane's view.
    let (cp, devices_error) = match p.admin_user_devices(a.user(), u.id).await {
        Ok(v) => (v, String::new()),
        Err(e) => (Vec::new(), e.user_message()),
    };
    let cp_by_id: HashMap<&str, &CpDevice> = cp.iter().map(|d| (d.id.as_str(), d)).collect();
    let mut devices: Vec<DeviceRow> = ov
        .devices
        .iter()
        .map(|d| {
            let (state, state_label, traffic, seen) = match cp_by_id.get(d.id.as_str()) {
                Some(c) => {
                    let (s, l) = cp_device_state(c);
                    (
                        s,
                        l,
                        views::file_size(
                            c.rx_bytes.saturating_add(c.tx_bytes).min(i64::MAX as u64) as i64,
                        ),
                        c.last_seen
                            .map(|t| views::ago(now, t))
                            .unwrap_or_else(|| "не подключалось".into()),
                    )
                }
                None if devices_error.is_empty() => (
                    "missing",
                    "Нет в control plane".to_string(),
                    "—".to_string(),
                    "—".to_string(),
                ),
                None => ("unknown", "Нет данных".to_string(), "—".into(), "—".into()),
            };
            DeviceRow {
                id: d.id.clone(),
                name: d.name.clone(),
                platform: d.platform.label(),
                created: views::date(d.created_at, tz),
                state,
                state_label,
                traffic,
                seen,
            }
        })
        .collect();
    // Devices the control plane has for this owner but the portal does not
    // (e.g. created with nyqctl): shown so that they can be managed too.
    for c in cp.iter().filter(|c| !c.is_revoked()) {
        if ov.devices.iter().any(|d| d.id == c.id) {
            continue;
        }
        let (state, state_label) = cp_device_state(c);
        devices.push(DeviceRow {
            id: c.id.clone(),
            name: c.name.clone(),
            platform: "—",
            created: views::date(c.created_at, tz),
            state,
            state_label: format!("{state_label} · только в control plane"),
            traffic: views::file_size(
                c.rx_bytes.saturating_add(c.tx_bytes).min(i64::MAX as u64) as i64
            ),
            seen: c
                .last_seen
                .map(|t| views::ago(now, t))
                .unwrap_or_else(|| "—".into()),
        });
    }

    let ledger = p
        .ledger(u.id, 30)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|l| LedgerRow {
            date: views::datetime(l.created_at, tz),
            kind: l.kind.label(),
            delta: if l.delta.is_positive() {
                format!("+{}", l.delta)
            } else {
                l.delta.to_string()
            },
            positive: l.delta.is_positive(),
            note: match (&l.note, l.kind) {
                (Some(n), _) => n.clone(),
                (None, LedgerKind::Purchase | LedgerKind::Upgrade) => "подписка".into(),
                _ => l.reference.as_deref().map(short).unwrap_or_default(),
            },
            actor: actor_label(&l.actor),
        })
        .collect();
    let pays = p
        .list_payments(&PaymentFilter {
            user_id: Some(u.id),
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .await
        .map(|pg| pg.items)
        .unwrap_or_default();
    let refs = HashMap::from([(u.id, UserRef::new(&u))]);
    let payments = pays
        .iter()
        .map(|x| PaymentRow::new(x, &refs, tz, now))
        .collect();
    let plan_name = |id: &str| {
        plans
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| id.to_string())
    };
    let purchases = p
        .list_purchases(u.id, 10)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|x| PurchaseRowVm {
            date: views::datetime(x.created_at, tz),
            kind: x.kind.label(),
            plan: plan_name(&x.plan_id),
            price: if x.price.is_zero() {
                if x.kind == PurchaseKind::AdminGrant {
                    "—".into()
                } else {
                    "бесплатно".into()
                }
            } else {
                x.price.to_string()
            },
            until: views::date(x.ends_at, tz),
        })
        .collect();
    let refst = p.referral_stats(u.id).await.ok();
    let referrer = match u.referrer_id {
        Some(r) => user_refs(&app, vec![r]).await.remove(&r),
        None => None,
    };
    let sub = ov.subscription.as_ref();
    let (sub_title, sub_line, sub_class) = match sub {
        Some(s) if s.active => (
            s.plan_name.clone(),
            format!(
                "до {} · ещё {}{}{}",
                views::datetime(s.expires_at, tz),
                views::days(s.days_left),
                if s.is_trial {
                    " · пробный период"
                } else {
                    ""
                },
                if s.auto_renew {
                    " · автопродление"
                } else {
                    ""
                }
            ),
            "kpi-primary",
        ),
        Some(s) => (
            s.plan_name.clone(),
            format!(
                "закончилась {}{}",
                views::datetime(s.expires_at, tz),
                if s.devices_suspended {
                    " · устройства приостановлены"
                } else {
                    ""
                }
            ),
            "kpi-danger",
        ),
        None => (
            "Нет подписки".into(),
            "подписку можно выдать ниже".into(),
            "",
        ),
    };
    let current_plan = sub.map(|s| s.plan.clone()).unwrap_or_default();
    let is_owner = p.is_owner(&u);
    let tpl = UserTpl {
        ctx,
        a: &a,
        initial: initial(&u.display_name()),
        name: u.display_name(),
        handle: u
            .username
            .as_ref()
            .map(|n| format!("@{n}"))
            .unwrap_or_default(),
        tg_link: u
            .username
            .as_ref()
            .filter(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .map(|n| format!("https://t.me/{n}"))
            .unwrap_or_default(),
        is_owner,
        balance: ov.balance.to_string(),
        balance_negative: ov.balance.is_negative(),
        sub_title,
        sub_line,
        sub_class,
        sub_until_value: date_value(
            match sub {
                Some(s) if s.active => s.expires_at,
                _ => now + 30 * DAY,
            },
            tz,
        ),
        plans: plans
            .iter()
            .map(|pl| PlanOpt {
                id: pl.id.clone(),
                name: if pl.active {
                    format!("{} · {}", pl.name, views::devices(pl.devices))
                } else {
                    format!(
                        "{} · {} (снят с продажи)",
                        pl.name,
                        views::devices(pl.devices)
                    )
                },
                selected: if current_plan.is_empty() {
                    pl.id == "standard"
                } else {
                    pl.id == current_plan
                },
            })
            .collect(),
        devices_limit: sub
            .filter(|s| s.active)
            .map(|s| format!("{} из {}", ov.devices.len(), s.devices_limit))
            .unwrap_or_else(|| ov.devices.len().to_string()),
        devices,
        devices_error,
        ledger,
        payments,
        purchases,
        invited: refst.as_ref().map(|r| r.invited).unwrap_or(0),
        invited_paid: refst.as_ref().map(|r| r.paid).unwrap_or(0),
        earned: refst
            .as_ref()
            .map(|r| r.earned.to_string())
            .unwrap_or_default(),
        referrer,
        created: views::datetime(u.created_at, tz),
        seen: views::ago(now, u.last_seen_at),
        can_set_admin: a.owner && !is_owner,
        message_max: nyqorix_portal_core::domain::outbox::MAX_MESSAGE_CHARS,
        u,
    };
    page(ctx, &tpl)
}

/// First letter for the avatar circle.
fn initial(name: &str) -> String {
    name.trim_start_matches('@')
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "N".into())
}

fn card_url(id: i64) -> String {
    format!("/admin/users/{id}")
}

// --------------------------------------------------------------- actions --

#[derive(Deserialize)]
pub(super) struct BalanceForm {
    #[serde(default)]
    direction: String,
    #[serde(default)]
    amount: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    confirm: String,
}

/// `POST /admin/users/{id}/balance` — credit or debit with a reason.
pub(super) async fn balance(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, f): AdminForm<BalanceForm>,
) -> Response {
    let u = match load_user(&app, &a, &id).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let ctx = &a.ctx;
    let back = card_url(u.id);
    let amount = match Money::parse_user(&f.amount) {
        Ok(m) if m.is_positive() => m,
        _ => {
            return redirect_flash(
                ctx,
                &back,
                FlashKind::Err,
                "Сумма: положительное число, например 150 или 99,90.",
            )
        }
    };
    let reason = f.reason.trim();
    if reason.is_empty() {
        return redirect_flash(
            ctx,
            &back,
            FlashKind::Err,
            "Укажите причину изменения баланса — она попадёт в журнал.",
        );
    }
    let debit = f.direction == "debit";
    let delta = if debit { -amount } else { amount };
    if !confirmed(&f.confirm) {
        let after = u.balance + delta;
        return confirm_page(
            &a,
            Confirm {
                title: if debit {
                    format!("Списать {amount}?")
                } else {
                    format!("Начислить {amount}?")
                },
                lead: "Изменение попадёт в журнал баланса пользователя и в журнал действий. Реферальные бонусы за ручное начисление не платятся.".into(),
                facts: vec![
                    ("Пользователь".into(), format!("{} (ID {})", u.display_name(), u.tg_id)),
                    ("Баланс сейчас".into(), u.balance.to_string()),
                    ("Баланс после".into(), after.to_string()),
                    ("Причина".into(), reason.to_string()),
                ],
                action: format!("{back}/balance"),
                fields: vec![
                    ("direction".into(), if debit { "debit" } else { "credit" }.into()),
                    ("amount".into(), f.amount.trim().to_string()),
                    ("reason".into(), reason.to_string()),
                ],
                button: if debit { "Списать".into() } else { "Начислить".into() },
                danger: debit,
                back: back.clone(),
                ..Default::default()
            },
        );
    }
    match app
        .portal
        .admin_adjust_balance(a.user(), u.id, delta, reason)
        .await
    {
        Ok(bal) => redirect_flash(
            ctx,
            &back,
            FlashKind::Ok,
            &format!(
                "Баланс изменён на {}{delta}. Теперь: {bal}.",
                if debit { "" } else { "+" }
            ),
        ),
        Err(e) => redirect_error(ctx, &back, &e),
    }
}

#[derive(Deserialize)]
pub(super) struct SubscriptionForm {
    #[serde(default)]
    plan: String,
    #[serde(default)]
    until: String,
    #[serde(default)]
    confirm: String,
}

/// `POST /admin/users/{id}/subscription` — grant or change (plan and the
/// last day); a past date ends the subscription.
pub(super) async fn subscription(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, f): AdminForm<SubscriptionForm>,
) -> Response {
    let u = match load_user(&app, &a, &id).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let ctx = &a.ctx;
    let back = card_url(u.id);
    let tz = ctx.tz();
    let Some(expires_at) = end_of_local_day(&f.until, tz) else {
        return redirect_flash(
            ctx,
            &back,
            FlashKind::Err,
            "Укажите дату окончания подписки.",
        );
    };
    let plan = match app.portal.plan(f.plan.trim()).await {
        Ok(p) => p,
        Err(_) => return redirect_flash(ctx, &back, FlashKind::Err, "Такого тарифа нет."),
    };
    if !confirmed(&f.confirm) {
        let current = app
            .portal
            .account_overview(u.id)
            .await
            .ok()
            .and_then(|o| o.subscription);
        let ends = expires_at <= ctx.now;
        return confirm_page(
            &a,
            Confirm {
                title: if ends {
                    "Завершить подписку?".into()
                } else if current.as_ref().is_some_and(|s| s.active) {
                    "Изменить подписку?".into()
                } else {
                    "Выдать подписку?".into()
                },
                lead: if ends {
                    "Дата в прошлом: подписка закончится, планировщик приостановит устройства пользователя в течение минуты.".into()
                } else {
                    "Бесплатно, без списания с баланса. Если устройства были приостановлены, доступ восстановится в течение нескольких секунд. Пользователь получит уведомление в боте.".into()
                },
                facts: vec![
                    (
                        "Пользователь".into(),
                        format!("{} (ID {})", u.display_name(), u.tg_id),
                    ),
                    (
                        "Сейчас".into(),
                        match &current {
                            Some(s) => format!(
                                "{} до {}{}",
                                s.plan_name,
                                views::datetime(s.expires_at, tz),
                                if s.active {
                                    ""
                                } else {
                                    " (закончилась)"
                                }
                            ),
                            None => "нет подписки".into(),
                        },
                    ),
                    (
                        "Будет".into(),
                        format!("{} до {}", plan.name, views::datetime(expires_at, tz)),
                    ),
                ],
                action: format!("{back}/subscription"),
                fields: vec![
                    ("plan".into(), plan.id.clone()),
                    ("until".into(), f.until.trim().to_string()),
                ],
                button: if ends {
                    "Завершить".into()
                } else {
                    "Сохранить подписку".into()
                },
                danger: ends,
                back: back.clone(),
                ..Default::default()
            },
        );
    }
    match app
        .portal
        .admin_set_subscription(a.user(), u.id, &plan.id, expires_at)
        .await
    {
        Ok(()) => redirect_flash(
            ctx,
            &back,
            FlashKind::Ok,
            &if expires_at > ctx.now {
                format!(
                    "Подписка «{}» действует до {}. Если устройства были приостановлены, доступ восстановится в течение нескольких секунд.",
                    plan.name,
                    views::datetime(expires_at, tz)
                )
            } else {
                "Подписка завершена; устройства будут приостановлены.".to_string()
            },
        ),
        Err(e) => redirect_error(ctx, &back, &e),
    }
}

#[derive(Deserialize)]
pub(super) struct BlockForm {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    confirm: String,
}

/// `POST /admin/users/{id}/block` (confirmation step first).
pub(super) async fn block(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, f): AdminForm<BlockForm>,
) -> Response {
    let u = match load_user(&app, &a, &id).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let ctx = &a.ctx;
    let back = card_url(u.id);
    if !confirmed(&f.confirm) {
        return confirm_page(
            &a,
            Confirm {
                title: format!("Заблокировать {}?", u.display_name()),
                lead: "Все устройства пользователя будут приостановлены, сеансы на сайте завершены; бот будет отвечать ему текстом о блокировке. Баланс и подписка сохранятся — после разблокировки всё вернётся.".into(),
                facts: vec![
                    ("Пользователь".into(), format!("{} (ID {})", u.display_name(), u.tg_id)),
                    (
                        "Причина".into(),
                        if f.reason.trim().is_empty() {
                            "не указана".into()
                        } else {
                            f.reason.trim().to_string()
                        },
                    ),
                ],
                action: format!("{back}/block"),
                fields: vec![("reason".into(), f.reason.trim().to_string())],
                button: "Заблокировать".into(),
                danger: true,
                back: back.clone(),
                ..Default::default()
            },
        );
    }
    let reason = Some(f.reason.trim()).filter(|r| !r.is_empty());
    match app.portal.set_blocked(a.user(), u.id, true, reason).await {
        Ok(()) => redirect_flash(
            ctx,
            &back,
            FlashKind::Ok,
            "Пользователь заблокирован, его устройства приостановлены.",
        ),
        Err(e) => redirect_error(ctx, &back, &e),
    }
}

#[derive(Deserialize)]
pub(super) struct EmptyForm {}

/// `POST /admin/users/{id}/unblock`
pub(super) async fn unblock(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, _f): AdminForm<EmptyForm>,
) -> Response {
    let u = match load_user(&app, &a, &id).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let back = card_url(u.id);
    match app.portal.set_blocked(a.user(), u.id, false, None).await {
        Ok(()) => redirect_flash(
            &a.ctx,
            &back,
            FlashKind::Ok,
            "Пользователь разблокирован. Если подписка активна, доступ восстановится в течение нескольких секунд.",
        ),
        Err(e) => redirect_error(&a.ctx, &back, &e),
    }
}

#[derive(Deserialize)]
pub(super) struct AdminFlagForm {
    #[serde(default)]
    on: String,
    #[serde(default)]
    confirm: String,
}

/// `POST /admin/users/{id}/admin` — owners only (confirmation step first).
pub(super) async fn set_admin(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, f): AdminForm<AdminFlagForm>,
) -> Response {
    let ctx = &a.ctx;
    if !a.owner {
        tracing::warn!(code = "forbidden", path = %ctx.path, "admin flag: not an owner");
        return error_page(
            ctx,
            StatusCode::FORBIDDEN,
            "Только для владельцев",
            "Назначать и снимать администраторов могут только владельцы сервиса из конфигурации портала.",
        );
    }
    let u = match load_user(&app, &a, &id).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let back = card_url(u.id);
    let on = f.on == "1";
    if !confirmed(&f.confirm) {
        return confirm_page(
            &a,
            Confirm {
                title: if on {
                    format!("Назначить {} администратором?", u.display_name())
                } else {
                    format!("Снять права администратора с {}?", u.display_name())
                },
                lead: if on {
                    "Администратор видит всех пользователей и платежи, меняет балансы и подписки, управляет серверами, тарифами и рассылками. Назначать администраторов он не может.".into()
                } else {
                    "Его сеансы в админке будут завершены сразу.".into()
                },
                facts: vec![(
                    "Пользователь".into(),
                    format!("{} (ID {})", u.display_name(), u.tg_id),
                )],
                action: format!("{back}/admin"),
                fields: vec![("on".into(), if on { "1" } else { "0" }.into())],
                button: if on {
                    "Назначить".into()
                } else {
                    "Снять права".into()
                },
                danger: true,
                back: back.clone(),
                ..Default::default()
            },
        );
    }
    match app.portal.set_admin(a.user(), u.id, on).await {
        Ok(()) => redirect_flash(
            ctx,
            &back,
            FlashKind::Ok,
            if on {
                "Пользователь назначен администратором. Вход в админку — через /login?scope=admin или команду /admin в боте."
            } else {
                "Права администратора сняты."
            },
        ),
        Err(e) => redirect_error(ctx, &back, &e),
    }
}

#[derive(Deserialize)]
pub(super) struct DeviceForm {
    #[serde(default)]
    confirm: String,
}

/// The device must belong to this user (portal or control plane owner).
async fn owned_device(
    app: &AppState,
    a: &AdminCtx,
    u: &User,
    dev: &str,
) -> Result<String, Response> {
    let in_portal = app
        .portal
        .list_devices(u.id)
        .await
        .map(|v| v.into_iter().find(|d| d.id == dev).map(|d| d.name))
        .unwrap_or(None);
    if let Some(name) = in_portal {
        return Ok(name);
    }
    match app.portal.admin_user_devices(a.user(), u.id).await {
        Ok(v) => match v.into_iter().find(|d| d.id == dev) {
            Some(d) => Ok(d.name),
            None => Err(redirect_error(
                &a.ctx,
                &card_url(u.id),
                &PortalError::NotFound,
            )),
        },
        Err(e) => Err(redirect_error(&a.ctx, &card_url(u.id), &e)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceAction {
    Suspend,
    Resume,
    Delete,
}

async fn device_action(
    app: AppState,
    id: String,
    dev: String,
    a: AdminCtx,
    f: DeviceForm,
    action: DeviceAction,
) -> Response {
    let u = match load_user(&app, &a, &id).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let back = card_url(u.id);
    let name = match owned_device(&app, &a, &u, &dev).await {
        Ok(n) => n,
        Err(r) => return r,
    };
    if action == DeviceAction::Delete && !confirmed(&f.confirm) {
        return confirm_page(
            &a,
            Confirm {
                title: format!("Удалить устройство «{name}»?"),
                lead: "Профиль устройства будет отозван в control plane — подключиться с ним больше нельзя. Пользователь сможет добавить новое устройство сам.".into(),
                facts: vec![
                    ("Пользователь".into(), format!("{} (ID {})", u.display_name(), u.tg_id)),
                    ("Устройство".into(), format!("{name} · {dev}")),
                ],
                action: format!("{back}/devices/{dev}/delete"),
                button: "Удалить устройство".into(),
                danger: true,
                back: back.clone(),
                ..Default::default()
            },
        );
    }
    let p = &app.portal;
    let (res, ok) = match action {
        DeviceAction::Suspend => (
            p.admin_suspend_device(a.user(), &dev).await,
            "Устройство приостановлено: узлы отключат его в течение нескольких секунд.",
        ),
        DeviceAction::Resume => (
            p.admin_resume_device(a.user(), &dev).await,
            "Устройство возобновлено: доступ восстановится в течение нескольких секунд.",
        ),
        DeviceAction::Delete => (
            p.admin_delete_device(a.user(), &dev).await,
            "Устройство удалено, профиль отозван.",
        ),
    };
    match res {
        Ok(()) => redirect_flash(&a.ctx, &back, FlashKind::Ok, ok),
        Err(e) => redirect_error(&a.ctx, &back, &e),
    }
}

/// `POST /admin/users/{id}/devices/{dev}/suspend`
pub(super) async fn device_suspend(
    State(app): State<AppState>,
    Path((id, dev)): Path<(String, String)>,
    AdminForm(a, f): AdminForm<DeviceForm>,
) -> Response {
    device_action(app, id, dev, a, f, DeviceAction::Suspend).await
}

/// `POST /admin/users/{id}/devices/{dev}/resume`
pub(super) async fn device_resume(
    State(app): State<AppState>,
    Path((id, dev)): Path<(String, String)>,
    AdminForm(a, f): AdminForm<DeviceForm>,
) -> Response {
    device_action(app, id, dev, a, f, DeviceAction::Resume).await
}

/// `POST /admin/users/{id}/devices/{dev}/delete` (confirmation step first).
pub(super) async fn device_delete(
    State(app): State<AppState>,
    Path((id, dev)): Path<(String, String)>,
    AdminForm(a, f): AdminForm<DeviceForm>,
) -> Response {
    device_action(app, id, dev, a, f, DeviceAction::Delete).await
}

#[derive(Deserialize)]
pub(super) struct MessageForm {
    #[serde(default)]
    text: String,
}

/// `POST /admin/users/{id}/message` — queued in the outbox; the bot sends
/// it within a minute.
pub(super) async fn message(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, f): AdminForm<MessageForm>,
) -> Response {
    let u = match load_user(&app, &a, &id).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let back = card_url(u.id);
    match app.portal.admin_message_user(a.user(), u.id, &f.text).await {
        Ok(()) => redirect_flash(
            &a.ctx,
            &back,
            FlashKind::Ok,
            if u.bot_blocked {
                "Сообщение поставлено в очередь, но пользователь заблокировал бота — доставить, скорее всего, не получится."
            } else {
                "Сообщение поставлено в очередь: бот отправит его в течение минуты."
            },
        ),
        Err(e) => redirect_error(&a.ctx, &back, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_for_the_subscription_form() {
        // 2026-11-12 in Moscow (UTC+3): ends 23:59 local = 20:59 UTC.
        let t = end_of_local_day("2026-11-12", 180).unwrap();
        assert_eq!(views::datetime(t, 180), "12.11.2026 23:59");
        assert_eq!(date_value(t, 180), "2026-11-12");
        assert_eq!(end_of_local_day("2026-02-31", 180), None);
        assert_eq!(end_of_local_day("12.11.2026", 180), None);
        assert_eq!(end_of_local_day("", 180), None);
        assert_eq!(end_of_local_day("1990-01-01", 0), None);
        assert_eq!(actor_label("admin:42"), "админ 42");
        assert_eq!(actor_label("system"), "система");
    }
}
