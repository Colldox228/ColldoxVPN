//! `GET /admin/audit?page=` — the portal's audit log (every administrative
//! change, actor `admin:<tg_id>`) and the latest entries of the control
//! plane's own audit log.

use std::collections::HashMap;

use askama::Template;
use axum::extract::{Query, State};
use axum::response::Response;
use nyqorix_portal_core::AppState;
use serde::Deserialize;

use super::{page_no, Admin, AdminCtx, UserRef};
use crate::ctx::Ctx;
use crate::render::{page, portal_error_page};
use crate::views;

/// Russian name of an audit action.
pub(crate) fn action_label(action: &str) -> &'static str {
    match action {
        "balance.adjust" => "Изменение баланса",
        "subscription.set" => "Подписка выдана или изменена",
        "user.block" => "Блокировка",
        "user.unblock" => "Разблокировка",
        "user.admin_grant" => "Назначен администратор",
        "user.admin_revoke" => "Сняты права администратора",
        "user.message" => "Сообщение пользователю",
        "device.add" => "Устройство добавлено",
        "device.reissue" => "Профиль перевыпущен",
        "device.revoke" => "Устройство отозвано",
        "device.delete" => "Устройство удалено",
        "device.suspend" => "Устройство приостановлено",
        "device.resume" => "Устройство возобновлено",
        "payment.refund" => "Возврат платежа",
        "server.add" => "Сервер добавлен",
        "server.update" => "Сервер изменён",
        "server.enable" => "Сервер включён",
        "server.disable" => "Сервер выключен",
        "server.rotate_token" => "Новый токен узла",
        "server.remove" => "Сервер удалён",
        "plan.update" => "Тариф изменён",
        "settings.update" => "Настройки изменены",
        "broadcast.create" => "Рассылка создана",
        "broadcast.cancel" => "Рассылка отменена",
        "bot.commands" => "Команды бота",
        "app.upload" => "Загружено приложение",
        _ => "",
    }
}

/// Link for the target of an action.
fn target_link(action: &str, target: &str) -> String {
    let (kind, _) = action.split_once('.').unwrap_or((action, ""));
    match kind {
        "balance" | "subscription" | "user" if target.parse::<i64>().is_ok() => {
            format!("/admin/users/{target}")
        }
        "server" if action != "server.remove" => format!("/admin/servers/{target}"),
        "broadcast" => "/admin/bot#broadcast".into(),
        "plan" => "/admin/plans".into(),
        "app" => "/admin/app".into(),
        _ => String::new(),
    }
}

/// Details made readable: Unix times (`premium до 1796058437`) become
/// local dates.
pub(crate) fn humanize_details(details: &str, tz: i32) -> String {
    details
        .split(' ')
        .map(|w| match w.parse::<i64>() {
            Ok(ts) if (1_000_000_000..=9_999_999_999).contains(&ts) => views::datetime(ts, tz),
            _ => w.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

struct Row {
    date: String,
    actor: String,
    actor_link: String,
    action: String,
    code: String,
    target: String,
    target_link: String,
    details: String,
}

#[derive(Template)]
#[template(path = "admin/audit.html")]
struct AuditTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    rows: Vec<Row>,
    cp_rows: Vec<Row>,
    cp_error: String,
    page: u32,
    pages: u32,
    total: i64,
}

#[derive(Deserialize)]
pub(super) struct AuditQuery {
    page: Option<u32>,
}

/// `GET /admin/audit?page=N`
pub(super) async fn list(
    State(app): State<AppState>,
    Admin(a): Admin,
    Query(q): Query<AuditQuery>,
) -> Response {
    let ctx = &a.ctx;
    let tz = ctx.tz();
    let p = &app.portal;
    let pg = match p.list_audit(page_no(q.page)).await {
        Ok(pg) => pg,
        Err(e) => return portal_error_page(ctx, &e),
    };
    // Administrators by Telegram id (each looked up once).
    let mut admins: HashMap<i64, Option<UserRef>> = HashMap::new();
    let mut rows = Vec::with_capacity(pg.items.len());
    for e in &pg.items {
        let (actor, actor_link) = match e
            .actor
            .strip_prefix("admin:")
            .and_then(|t| t.parse::<i64>().ok())
        {
            Some(tg) => {
                let known = match admins.get(&tg) {
                    Some(u) => u.clone(),
                    None => {
                        let u = p.user_by_tg(tg).await.ok().map(|u| UserRef::new(&u));
                        admins.insert(tg, u.clone());
                        u
                    }
                };
                match known {
                    Some(u) => (u.name, format!("/admin/users/{}", u.id)),
                    None => (format!("админ {tg}"), String::new()),
                }
            }
            None => (
                match e.actor.as_str() {
                    "system" => "система".to_string(),
                    other => other.to_string(),
                },
                String::new(),
            ),
        };
        let target = e.target.clone().unwrap_or_default();
        rows.push(Row {
            date: views::datetime(e.created_at, tz),
            actor,
            actor_link,
            action: action_label(&e.action).to_string(),
            code: e.action.clone(),
            target_link: target_link(&e.action, &target),
            target,
            details: humanize_details(e.details.as_deref().unwrap_or(""), tz),
        });
    }
    let (cp_rows, cp_error) = match p.control_audit(20).await {
        Ok(v) => (
            v.into_iter()
                .map(|e| Row {
                    date: views::datetime(e.ts, tz),
                    actor: match e.actor.as_str() {
                        "portal" => "портал".to_string(),
                        "admin" => "администратор (nyqctl)".to_string(),
                        other => other.to_string(),
                    },
                    actor_link: String::new(),
                    action: action_label(&e.action).to_string(),
                    code: e.action,
                    target: e.target.unwrap_or_default(),
                    target_link: String::new(),
                    details: e.detail.unwrap_or_default(),
                })
                .collect(),
            String::new(),
        ),
        Err(e) => (Vec::new(), e.user_message()),
    };
    let tpl = AuditTpl {
        ctx,
        a: &a,
        rows,
        cp_rows,
        cp_error,
        page: pg.page,
        pages: pg.pages(),
        total: pg.total,
    };
    page(ctx, &tpl)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_links() {
        assert_eq!(action_label("balance.adjust"), "Изменение баланса");
        assert_eq!(action_label("unknown.x"), "");
        assert_eq!(target_link("user.block", "5"), "/admin/users/5");
        assert_eq!(target_link("user.block", "x"), "");
        assert_eq!(target_link("server.add", "ams-1"), "/admin/servers/ams-1");
        assert_eq!(target_link("server.remove", "ams-1"), "");
        assert_eq!(
            humanize_details("premium до 1796058437", 180),
            "premium до 30.11.2026 20:07"
        );
        assert_eq!(humanize_details("150 ₽: причина", 180), "150 ₽: причина");
    }
}
