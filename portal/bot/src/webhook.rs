//! Webhook mode (design §8 «Режимы»): `POST /tg/webhook` with the
//! `X-Telegram-Bot-Api-Secret-Token` header checked in constant time.
//! The update is handled before the answer, so Telegram redelivers it if
//! the portal stops halfway.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::Router;
use nyqorix_portal_core::telegram::Update;
use nyqorix_portal_core::AppState;

use crate::runtime::Bot;

pub const WEBHOOK_PATH: &str = "/tg/webhook";
pub const SECRET_HEADER: &str = "x-telegram-bot-api-secret-token";

/// `POST /tg/webhook`.
pub fn webhook_router(app: AppState) -> Router {
    let bot = Bot::for_app(&app);
    Router::new()
        .route(WEBHOOK_PATH, post(webhook))
        .with_state(bot)
}

async fn webhook(State(bot): State<Bot>, headers: HeaderMap, body: Bytes) -> StatusCode {
    let Some(secret) = headers.get(SECRET_HEADER) else {
        return StatusCode::UNAUTHORIZED;
    };
    let ok = secret
        .to_str()
        .map(|s| bot.app().verify_webhook_secret(s))
        .unwrap_or(false);
    if !ok {
        tracing::warn!("webhook: wrong secret token");
        return StatusCode::FORBIDDEN;
    }
    match serde_json::from_slice::<Update>(&body) {
        Ok(u) => bot.handle_update(u).await,
        // Answering an error would make Telegram resend it forever.
        Err(e) => tracing::warn!(error = %e, "webhook: update not understood; skipped"),
    }
    StatusCode::OK
}

impl Bot {
    /// Registers the webhook (`public_url + /tg/webhook`, secret token,
    /// allowed updates); retries until it succeeds or shutdown.
    pub async fn ensure_webhook(&self, mut stop: tokio::sync::watch::Receiver<bool>) {
        let app = self.app();
        let Some(secret) = app.webhook_secret.as_ref() else {
            tracing::error!(
                "webhook mode without a webhook secret; the bot cannot receive updates"
            );
            return;
        };
        let url = format!("{}{WEBHOOK_PATH}", app.public_url().trim_end_matches('/'));
        loop {
            match app.telegram.set_webhook(&url, secret.expose()).await {
                Ok(()) => {
                    tracing::info!(url = %url, "Telegram bot: webhook set");
                    return;
                }
                Err(e) => tracing::warn!(error = %e, "setWebhook failed; retrying in 30 s"),
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                r = stop.changed() => if r.is_err() || *stop.borrow() { return },
            }
        }
    }
}
