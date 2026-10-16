//! Nyqorix VPN Telegram bot (design: docs/PORTAL_DESIGN.md §8).
//!
//! * [`run`] — everything the bot does in the background for one app:
//!   long polling (mode `polling`) or webhook registration (mode
//!   `webhook`), the outbox sender (notifications), the broadcast sender
//!   (≤ 25 messages/s, resumes after a restart) and the deleter of
//!   messages with keys. Returns after `shutdown` turns `true`.
//! * [`webhook_router`] — `POST /tg/webhook` for the HTTP server.
//! * [`Bot`] — the bot of one app (both of the above share it): update
//!   handling ([`Bot::handle_update`]) and one-pass versions of the
//!   background work for tests and tools.
//!
//! The menu is one message edited in place; screens are pure functions in
//! [`screens`]; button data follows the grammar in [`callback`].

pub mod callback;
pub mod delivery;
pub mod handlers;
pub mod polling;
pub mod runtime;
pub mod screens;
pub mod texts;
pub mod webhook;
pub mod workers;

use nyqorix_portal_core::config::BotMode;
use nyqorix_portal_core::telegram::{BotCommand, TelegramError};
use nyqorix_portal_core::{AppState, PortalError};
use tokio::sync::watch;

pub use callback::{Callback, Section, TopupMethod};
pub use handlers::login_link;
pub use runtime::Bot;
pub use webhook::webhook_router;
pub use workers::{BroadcastReport, OutboxPass};

/// Errors inside update handling (logged, never shown raw).
#[derive(Debug)]
pub enum BotError {
    Telegram(TelegramError),
    Portal(PortalError),
}

impl BotError {
    pub fn code(&self) -> &'static str {
        match self {
            BotError::Telegram(TelegramError::BotBlocked) => "bot_blocked",
            BotError::Telegram(TelegramError::RetryAfter(_)) => "telegram_rate_limit",
            BotError::Telegram(_) => "telegram",
            BotError::Portal(e) => e.code(),
        }
    }
}

impl std::fmt::Display for BotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BotError::Telegram(e) => write!(f, "telegram: {e}"),
            BotError::Portal(e) => write!(f, "portal: {e}"),
        }
    }
}

impl std::error::Error for BotError {}

impl From<TelegramError> for BotError {
    fn from(e: TelegramError) -> Self {
        BotError::Telegram(e)
    }
}

impl From<PortalError> for BotError {
    fn from(e: PortalError) -> Self {
        BotError::Portal(e)
    }
}

/// The bot's command list (`setMyCommands`). `/cabinet` only when the site
/// is public; `/menu` and `/admin` work but are not advertised.
pub fn default_commands(has_public_site: bool) -> Vec<BotCommand> {
    let mut v = vec![
        BotCommand::new("start", "Главное меню"),
        BotCommand::new("balance", "Баланс и пополнение"),
        BotCommand::new("sub", "Подписка"),
        BotCommand::new("devices", "Мои устройства"),
        BotCommand::new("ref", "Пригласить друзей"),
        BotCommand::new("app", "Скачать приложение"),
    ];
    if has_public_site {
        v.push(BotCommand::new("cabinet", "Личный кабинет на сайте"));
    }
    v.extend([
        BotCommand::new("help", "Помощь"),
        BotCommand::new("terms", "Условия использования"),
        BotCommand::new("paysupport", "Вопросы по оплате"),
    ]);
    v
}

impl Bot {
    /// Sets the default commands unless some are set already (an
    /// administrator may have changed them in the admin panel).
    pub async fn ensure_commands(&self) {
        let tg = &self.app().telegram;
        match tg.get_my_commands().await {
            Ok(c) if c.is_empty() => {
                let cmds = default_commands(self.app().config.has_public_site());
                if let Err(e) = tg.set_my_commands(&cmds).await {
                    tracing::warn!(error = %e, "setMyCommands failed");
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "getMyCommands failed"),
        }
    }
}

/// Runs the bot of `app` until `shutdown` becomes `true`: polling or
/// webhook registration (by `telegram.mode`), outbox, broadcasts, deleter.
pub async fn run(app: AppState, shutdown: watch::Receiver<bool>) {
    let bot = Bot::for_app(&app);
    let updates = {
        let bot = bot.clone();
        let stop = shutdown.clone();
        async move {
            bot.ensure_commands().await;
            match bot.app().config.telegram.mode {
                BotMode::Polling => bot.run_polling(stop).await,
                BotMode::Webhook => bot.ensure_webhook(stop).await,
            }
        }
    };
    tokio::join!(
        updates,
        bot.run_outbox(shutdown.clone()),
        bot.run_broadcasts(shutdown.clone()),
        bot.run_deleter(shutdown.clone()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_valid() {
        for public in [false, true] {
            let c = default_commands(public);
            assert_eq!(c.iter().any(|c| c.command == "cabinet"), public);
            for cmd in c {
                assert!((1..=32).contains(&cmd.command.len()));
                assert!(cmd
                    .command
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_'));
                assert!((1..=256).contains(&cmd.description.chars().count()));
            }
        }
    }
}
