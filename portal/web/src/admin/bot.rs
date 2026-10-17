//! `/admin/bot`: the bot as Telegram sees it (`getMe`, mode,
//! `getWebhookInfo`), its command list (`setMyCommands`, audited here),
//! the texts from the settings, and broadcasts (compose with a
//! confirmation step, history, cancel). The bot crate sends broadcasts from
//! the queue (≤ 25 messages/s, resumes after a restart).

use std::future::Future;
use std::time::Duration;

use askama::Template;
use axum::extract::{Path, State};
use axum::response::Response;
use nyqorix_portal_core::config::BotMode;
use nyqorix_portal_core::domain::outbox::MAX_MESSAGE_CHARS;
use nyqorix_portal_core::domain::{admin_actor, BroadcastStatus};
use nyqorix_portal_core::telegram::{BotCommand, TelegramError};
use nyqorix_portal_core::AppState;
use serde::Deserialize;
use serde_json::{json, Map};

use super::{confirm_page, confirmed, parse_id, Admin, AdminCtx, AdminForm, Confirm};
use crate::ctx::{Ctx, FlashKind};
use crate::render::{page, redirect_error, redirect_flash};
use crate::views;

/// Telegram calls of this page never hold it up for long.
const TG_TIMEOUT: Duration = Duration::from_secs(6);

/// Commands suggested when the bot has none (the bot sets the same list on
/// its first start; `/menu` and `/admin` work but are not advertised).
pub(crate) fn default_commands(public_site: bool) -> Vec<BotCommand> {
    let mut v = vec![
        BotCommand::new("start", "Главное меню"),
        BotCommand::new("balance", "Баланс и пополнение"),
        BotCommand::new("sub", "Подписка"),
        BotCommand::new("devices", "Мои устройства"),
        BotCommand::new("ref", "Пригласить друзей"),
        BotCommand::new("app", "Скачать приложение"),
    ];
    if public_site {
        v.push(BotCommand::new("cabinet", "Личный кабинет на сайте"));
    }
    v.extend([
        BotCommand::new("help", "Помощь"),
        BotCommand::new("terms", "Условия использования"),
        BotCommand::new("paysupport", "Вопросы по оплате"),
    ]);
    v
}

async fn tg<T>(f: impl Future<Output = Result<T, TelegramError>>) -> Result<T, String> {
    match tokio::time::timeout(TG_TIMEOUT, f).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "admin bot page: Telegram call failed");
            Err(match e {
                TelegramError::Api { description, .. } => {
                    format!("Telegram ответил ошибкой: {description}")
                }
                _ => "Telegram недоступен. Попробуйте обновить страницу позже.".into(),
            })
        }
        Err(_) => Err("Telegram не ответил вовремя.".into()),
    }
}

/// `/start — Главное меню` per line.
pub(crate) fn commands_text(cmds: &[BotCommand]) -> String {
    cmds.iter()
        .map(|c| format!("/{} — {}", c.command, c.description))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses the command editor: one command per line, `/command — text`
/// (also `command - text` or `command: text`).
pub(crate) fn parse_commands(text: &str) -> Result<Vec<BotCommand>, String> {
    let mut out: Vec<BotCommand> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let body = line.strip_prefix('/').unwrap_or(line);
        let cmd: String = body
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let rest = body[cmd.len()..]
            .trim_start()
            .trim_start_matches(['—', '–', '-', ':'])
            .trim();
        let n = i + 1;
        if cmd.is_empty() || cmd.len() > 32 || cmd.chars().any(|c| c.is_ascii_uppercase()) {
            return Err(format!(
                "Строка {n}: команда — от 1 до 32 символов: строчные латинские буквы, цифры и «_»"
            ));
        }
        let len = rest.chars().count();
        if !(1..=256).contains(&len) || rest.chars().any(char::is_control) {
            return Err(format!(
                "Строка {n}: после команды нужно описание до 256 символов"
            ));
        }
        if out.iter().any(|c| c.command == cmd) {
            return Err(format!("Строка {n}: команда /{cmd} повторяется"));
        }
        out.push(BotCommand::new(&cmd, rest));
    }
    if out.is_empty() {
        return Err("Нужна хотя бы одна команда".into());
    }
    if out.len() > 100 {
        return Err("Telegram принимает не больше 100 команд".into());
    }
    Ok(out)
}

struct BroadcastRow {
    id: i64,
    date: String,
    preview: String,
    author: String,
    status: &'static str,
    status_class: &'static str,
    progress: String,
    percent: i64,
    failed: i64,
    active: bool,
}

#[derive(Template)]
#[template(path = "admin/bot.html")]
struct BotTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    me_name: String,
    me_username: String,
    me_id: String,
    me_error: String,
    webhook_mode: bool,
    webhook_url: String,
    webhook_pending: String,
    webhook_error: String,
    webhook_last_error: String,
    commands: String,
    commands_note: String,
    commands_error: String,
    welcome_text: String,
    help_text: String,
    terms_text: String,
    paysupport_text: String,
    maintenance_text: String,
    maintenance: bool,
    broadcasts: Vec<BroadcastRow>,
    message_max: usize,
}

/// `GET /admin/bot`
pub(super) async fn show(State(app): State<AppState>, Admin(a): Admin) -> Response {
    let ctx = &a.ctx;
    let t = &app.telegram;
    let tz = ctx.tz();
    let (me, info, cmds) = tokio::join!(
        tg(t.get_me()),
        tg(t.get_webhook_info()),
        tg(t.get_my_commands())
    );
    let webhook_mode = app.config.telegram.mode == BotMode::Webhook;
    let (me_name, me_username, me_id, me_error) = match me {
        Ok(u) => (
            u.display_name(),
            u.username.map(|n| format!("@{n}")).unwrap_or_default(),
            u.id.to_string(),
            String::new(),
        ),
        Err(e) => (
            String::new(),
            format!("@{}", app.bot_username),
            String::new(),
            e,
        ),
    };
    let (webhook_url, webhook_pending, webhook_error, webhook_last_error) = match info {
        Ok(i) => (
            i.url.clone(),
            i.pending_update_count.to_string(),
            String::new(),
            match (i.last_error_date, i.last_error_message) {
                (Some(d), Some(m)) => format!("{} — {m}", views::datetime(d, tz)),
                (None, Some(m)) => m,
                _ => String::new(),
            },
        ),
        Err(e) => (String::new(), String::new(), e, String::new()),
    };
    let (commands, commands_note, commands_error) = match cmds {
        Ok(c) if c.is_empty() => (
            commands_text(&default_commands(app.config.has_public_site())),
            "У бота сейчас нет команд — ниже стандартный список, сохраните его.".to_string(),
            String::new(),
        ),
        Ok(c) => (commands_text(&c), String::new(), String::new()),
        Err(e) => (
            commands_text(&default_commands(app.config.has_public_site())),
            String::new(),
            e,
        ),
    };
    let s = &ctx.settings;
    let broadcasts = app
        .portal
        .list_broadcasts(20)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|b| {
            let (status, status_class) = match b.status {
                BroadcastStatus::Queued => ("В очереди", "info"),
                BroadcastStatus::Sending => ("Отправляется", "warn"),
                BroadcastStatus::Done => ("Завершена", "ok"),
                BroadcastStatus::Cancelled => ("Отменена", "muted"),
            };
            let done = b.sent + b.failed;
            let preview: String = b.text.chars().take(140).collect();
            BroadcastRow {
                id: b.id,
                date: views::datetime(b.created_at, tz),
                preview: if b.text.chars().count() > 140 {
                    format!("{preview}…")
                } else {
                    preview
                },
                author: b
                    .created_by
                    .strip_prefix("admin:")
                    .map(|t| format!("админ {t}"))
                    .unwrap_or(b.created_by.clone()),
                status,
                status_class,
                progress: format!("{} из {}", b.sent, b.total),
                percent: if b.total > 0 {
                    (done * 100 / b.total).clamp(0, 100)
                } else {
                    100
                },
                failed: b.failed,
                active: matches!(b.status, BroadcastStatus::Queued | BroadcastStatus::Sending),
            }
        })
        .collect();
    let tpl = BotTpl {
        ctx,
        a: &a,
        me_name,
        me_username,
        me_id,
        me_error,
        webhook_mode,
        webhook_url,
        webhook_pending,
        webhook_error,
        webhook_last_error,
        commands,
        commands_note,
        commands_error,
        welcome_text: s.welcome_text.clone(),
        help_text: s.help_text.clone(),
        terms_text: s.terms_text.clone(),
        paysupport_text: s.paysupport_text.clone(),
        maintenance_text: s.maintenance_text.clone(),
        maintenance: s.maintenance,
        broadcasts,
        message_max: MAX_MESSAGE_CHARS,
    };
    page(ctx, &tpl)
}

#[derive(Deserialize)]
pub(super) struct CommandsForm {
    #[serde(default)]
    commands: String,
    #[serde(default)]
    reset: String,
}

/// `POST /admin/bot/commands` — `setMyCommands` (audited).
pub(super) async fn commands(
    State(app): State<AppState>,
    AdminForm(a, f): AdminForm<CommandsForm>,
) -> Response {
    let ctx = &a.ctx;
    let back = "/admin/bot#commands";
    let cmds = if f.reset == "1" {
        default_commands(app.config.has_public_site())
    } else {
        match parse_commands(&f.commands) {
            Ok(c) => c,
            Err(msg) => return redirect_flash(ctx, back, FlashKind::Err, &msg),
        }
    };
    if let Err(msg) = tg(app.telegram.set_my_commands(&cmds)).await {
        return redirect_flash(ctx, back, FlashKind::Err, &msg);
    }
    let list = cmds
        .iter()
        .map(|c| format!("/{}", c.command))
        .collect::<Vec<_>>()
        .join(" ");
    if let Err(e) = app
        .portal
        .audit(&admin_actor(a.user()), "bot.commands", None, Some(&list))
        .await
    {
        tracing::warn!(code = e.code(), error = %e, "audit of bot.commands failed");
    }
    redirect_flash(
        ctx,
        back,
        FlashKind::Ok,
        &format!(
            "Команды бота обновлены ({}). Пользователи увидят их в меню Telegram.",
            cmds.len()
        ),
    )
}

#[derive(Deserialize)]
pub(super) struct TextsForm {
    #[serde(default)]
    welcome_text: String,
    #[serde(default)]
    help_text: String,
    #[serde(default)]
    terms_text: String,
    #[serde(default)]
    paysupport_text: String,
    #[serde(default)]
    maintenance_text: String,
}

fn text_value(s: &str) -> serde_json::Value {
    json!(s.replace("\r\n", "\n").trim())
}

/// `POST /admin/bot/texts` — the bot's texts (stored in the settings).
pub(super) async fn texts(
    State(app): State<AppState>,
    AdminForm(a, f): AdminForm<TextsForm>,
) -> Response {
    let mut patch = Map::new();
    for (k, v) in [
        ("welcome_text", &f.welcome_text),
        ("help_text", &f.help_text),
        ("terms_text", &f.terms_text),
        ("paysupport_text", &f.paysupport_text),
        ("maintenance_text", &f.maintenance_text),
    ] {
        if v.trim().is_empty() {
            return redirect_flash(
                &a.ctx,
                "/admin/bot#texts",
                FlashKind::Err,
                "Тексты не могут быть пустыми.",
            );
        }
        patch.insert(k.into(), text_value(v));
    }
    match app.portal.admin_update_settings(a.user(), &patch).await {
        Ok(_) => redirect_flash(
            &a.ctx,
            "/admin/bot#texts",
            FlashKind::Ok,
            "Тексты бота сохранены и уже действуют.",
        ),
        Err(e) => redirect_error(&a.ctx, "/admin/bot#texts", &e),
    }
}

#[derive(Deserialize)]
pub(super) struct BroadcastForm {
    #[serde(default)]
    text: String,
    #[serde(default)]
    confirm: String,
}

/// `POST /admin/bot/broadcast` (confirmation step with a preview first).
pub(super) async fn broadcast(
    State(app): State<AppState>,
    AdminForm(a, f): AdminForm<BroadcastForm>,
) -> Response {
    let ctx = &a.ctx;
    let back = "/admin/bot#broadcast";
    let text = f.text.replace("\r\n", "\n").trim().to_string();
    let len = text.chars().count();
    if len == 0 || len > MAX_MESSAGE_CHARS {
        return redirect_flash(
            ctx,
            back,
            FlashKind::Err,
            &format!("Текст рассылки: от 1 до {MAX_MESSAGE_CHARS} символов."),
        );
    }
    if !confirmed(&f.confirm) {
        return confirm_page(
            &a,
            Confirm {
                title: "Отправить рассылку?".into(),
                lead: "Сообщение получат все пользователи, которые не заблокированы и не остановили бота. Бот отправляет не быстрее 25 сообщений в секунду; пока рассылка идёт, её можно отменить.".into(),
                facts: vec![("Символов".into(), len.to_string())],
                preview: text.clone(),
                action: "/admin/bot/broadcast".into(),
                fields: vec![("text".into(), text)],
                button: "Отправить всем".into(),
                danger: true,
                back: back.into(),
            },
        );
    }
    match app.portal.create_broadcast(a.user(), &text).await {
        Ok(b) => redirect_flash(
            ctx,
            back,
            FlashKind::Ok,
            &format!(
                "Рассылка №{} поставлена в очередь: получателей — {}.",
                b.id, b.total
            ),
        ),
        Err(e) => redirect_error(ctx, back, &e),
    }
}

#[derive(Deserialize)]
pub(super) struct CancelForm {}

/// `POST /admin/bot/broadcast/{id}/cancel`
pub(super) async fn cancel(
    State(app): State<AppState>,
    Path(id): Path<String>,
    AdminForm(a, _f): AdminForm<CancelForm>,
) -> Response {
    let back = "/admin/bot#broadcast";
    let Some(id) = parse_id(&id) else {
        return redirect_error(&a.ctx, back, &nyqorix_portal_core::PortalError::NotFound);
    };
    match app.portal.cancel_broadcast(a.user(), id).await {
        Ok(()) => redirect_flash(
            &a.ctx,
            back,
            FlashKind::Ok,
            &format!("Рассылка №{id} отменена: оставшимся получателям она не придёт."),
        ),
        Err(e) => redirect_error(&a.ctx, back, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_editor() {
        let c = parse_commands("/start — Главное меню\n\nhelp - Помощь\nsub: Подписка\n").unwrap();
        assert_eq!(
            c,
            vec![
                BotCommand::new("start", "Главное меню"),
                BotCommand::new("help", "Помощь"),
                BotCommand::new("sub", "Подписка"),
            ]
        );
        assert_eq!(parse_commands(&commands_text(&c)).unwrap(), c);
        assert!(parse_commands("").is_err());
        assert!(parse_commands("/Start — x").is_err());
        assert!(parse_commands("/start").unwrap_err().contains("Строка 1"));
        assert!(parse_commands("/a — x\n/a — y")
            .unwrap_err()
            .contains("повторяется"));
        assert!(parse_commands("/ — x").is_err());
        let long = format!("/x — {}", "я".repeat(257));
        assert!(parse_commands(&long).is_err());
        assert!(default_commands(true)
            .iter()
            .any(|c| c.command == "cabinet"));
        assert!(!default_commands(false)
            .iter()
            .any(|c| c.command == "cabinet"));
    }
}
