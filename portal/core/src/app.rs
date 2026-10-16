//! Shared application state of the portal: what the bot, the website and
//! the server binary hold (`AppState = Arc<PortalApp>`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use nyqorix_common::Secret32;
use subtle::ConstantTimeEq;

use crate::config::{PortalConfig, Secrets};
use crate::control::{ControlPlane, HttpControlPlane};
use crate::db::Db;
use crate::domain::login::{verify_widget, WidgetError, WIDGET_ADMIN_MAX_AGE_S, WIDGET_MAX_AGE_S};
use crate::domain::{Clock, Portal, PortalDeps, TgUser};
use crate::httpc::HttpClient;
use crate::payments::cryptobot::CryptoBot;
use crate::telegram::BotApi;
use crate::util::{sha256, SecretString};

pub struct PortalApp {
    pub config: PortalConfig,
    pub portal: Portal,
    pub telegram: BotApi,
    pub cryptobot: Option<CryptoBot>,
    /// Bot username without `@` (from `getMe`, or `telegram.username`).
    pub bot_username: String,
    /// `secret_token` of the webhook (webhook mode).
    pub webhook_secret: Option<SecretString>,
    /// SHA-256 of the bot token: the Login Widget HMAC key.
    widget_key: Secret32,
}

/// What handlers and tasks share.
pub type AppState = Arc<PortalApp>;

impl std::fmt::Debug for PortalApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortalApp")
            .field("bot_username", &self.bot_username)
            .finish_non_exhaustive()
    }
}

impl PortalApp {
    /// Production start: secrets from their files, the database (created
    /// and migrated), the control plane client, the bot name from `getMe`
    /// (or `telegram.username` when Telegram is unreachable).
    pub async fn from_config(config: PortalConfig) -> Result<AppState> {
        let secrets = Secrets::load(&config)?;
        let db = Db::open(&config.database)?;
        let http = HttpClient::new();
        let control: Arc<dyn ControlPlane> = Arc::new(HttpControlPlane::new(
            &config.control.url,
            secrets.control_token.clone(),
            http.clone(),
        ));
        let telegram = BotApi::new(
            &config.telegram.api_base,
            secrets.bot_token.clone(),
            http.clone(),
        );
        let username = match tokio::time::timeout(Duration::from_secs(15), telegram.get_me()).await
        {
            Ok(Ok(me)) => me.username.unwrap_or_default(),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "getMe failed");
                String::new()
            }
            Err(_) => {
                tracing::warn!("getMe timed out");
                String::new()
            }
        };
        let username = if username.is_empty() {
            config.telegram.username.clone().context(
                "cannot get the bot name from Telegram (getMe); set telegram.username in portal.toml",
            )?
        } else {
            username
        };
        Ok(Self::build_with(
            config,
            secrets,
            db,
            control,
            http,
            Clock::System,
            username,
        ))
    }

    /// Assembles the state from ready parts (no network access).
    pub fn build(
        config: PortalConfig,
        secrets: Secrets,
        db: Db,
        control: Arc<dyn ControlPlane>,
        clock: Clock,
        bot_username: String,
    ) -> AppState {
        Self::build_with(
            config,
            secrets,
            db,
            control,
            HttpClient::new(),
            clock,
            bot_username,
        )
    }

    fn build_with(
        config: PortalConfig,
        secrets: Secrets,
        db: Db,
        control: Arc<dyn ControlPlane>,
        http: HttpClient,
        clock: Clock,
        bot_username: String,
    ) -> AppState {
        let telegram = BotApi::new(
            &config.telegram.api_base,
            secrets.bot_token.clone(),
            http.clone(),
        );
        let cryptobot = match (&secrets.cryptobot_token, config.payments.cryptobot.enabled) {
            (Some(t), true) => Some(CryptoBot::new(
                &config.payments.cryptobot.api_base,
                t.clone(),
                http.clone(),
            )),
            _ => None,
        };
        let widget_key = Secret32::new(sha256(secrets.bot_token.expose().as_bytes()));
        let portal = Portal::new(PortalDeps {
            db,
            config: config.clone(),
            control,
            telegram: telegram.clone(),
            cryptobot: cryptobot.clone(),
            clock,
        });
        Arc::new(PortalApp {
            config,
            portal,
            telegram,
            cryptobot,
            bot_username: bot_username.trim_start_matches('@').to_string(),
            webhook_secret: secrets.webhook_secret,
            widget_key,
        })
    }

    /// Telegram Login Widget check (24 h; 1 h for an admin session).
    pub fn verify_widget(
        &self,
        fields: &BTreeMap<String, String>,
        for_admin: bool,
    ) -> Result<TgUser, WidgetError> {
        let max_age = if for_admin {
            WIDGET_ADMIN_MAX_AGE_S
        } else {
            WIDGET_MAX_AGE_S
        };
        verify_widget(fields, self.widget_key.expose(), self.portal.now(), max_age)
    }

    /// `X-Telegram-Bot-Api-Secret-Token` check, constant time. `false`
    /// when no webhook secret is configured.
    pub fn verify_webhook_secret(&self, header: &str) -> bool {
        match &self.webhook_secret {
            Some(s) => {
                let a = sha256(s.expose().as_bytes());
                let b = sha256(header.as_bytes());
                bool::from(a.ct_eq(&b))
            }
            None => false,
        }
    }

    /// `https://t.me/<bot>?start=<param>`
    pub fn bot_link(&self, param: &str) -> String {
        crate::telegram::start_link(&self.bot_username, param)
    }

    /// `public_url` (empty: local-only site).
    pub fn public_url(&self) -> &str {
        &self.config.public_url
    }
}
